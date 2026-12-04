//! Browser-bound, single-use Slack installation with bot tokens sealed before storage.
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;

use super::{
    app::SlackApp,
    client::{AUTHORIZE_URL, Slack},
    store,
};
use crate::shared::{
    audit::audit,
    connect::{cookie, query_value},
    page::{esc, page},
};

pub const INSTALL_COOKIE: &str = "gn_slack";
pub const BOT_SCOPES: [&str; 6] = [
    "chat:write",
    "commands",
    "im:write",
    "groups:read",
    "groups:write",
    "users:read",
];
pub const INSTALL_TTL_MS: i64 = 10 * 60 * 1000;

pub async fn install(app: Option<&SlackApp>) -> Response {
    let Some(app) = app else {
        return not_configured();
    };
    let now = app.slack.clock.now_ms();
    let (Some(client_id), Some(public_url)) = (&app.client_id, &app.public_url) else {
        return not_configured();
    };
    let state = match store::new_install_session(&app.slack.db, now).await {
        Ok(s) => s,
        Err(_) => return error(),
    };
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("client_id", client_id)
        .append_pair("scope", &BOT_SCOPES.join(","))
        .append_pair("redirect_uri", &format!("{public_url}/slack/oauth"))
        .append_pair("state", &state)
        .finish();
    (
        StatusCode::FOUND,
        [
            (header::LOCATION, format!("{AUTHORIZE_URL}?{query}")),
            (
                header::SET_COOKIE,
                format!(
                    "gn_slack={state}; Max-Age=600; Path=/slack; HttpOnly; Secure; SameSite=Lax"
                ),
            ),
        ],
    )
        .into_response()
}

pub async fn oauth(app: Option<&SlackApp>, query: Option<&str>, headers: &HeaderMap) -> Response {
    let Some(app) = app else {
        return not_configured();
    };
    let now = app.slack.clock.now_ms();
    let (Some(client_id), Some(client_secret), Some(public_url), Some(_)) = (
        &app.client_id,
        &app.client_secret,
        &app.public_url,
        &app.slack.config.master_key,
    ) else {
        return not_configured();
    };
    let state = query_value(query, "state");
    if state.is_empty() || cookie(headers, INSTALL_COOKIE).as_deref() != Some(&state) {
        return page(
            "Link mismatch",
            "<p>Start the install again from the GitNotify link, in this browser.</p>",
            StatusCode::BAD_REQUEST,
        );
    }
    match store::live_install_session(&app.slack.db, &state, now).await {
        Ok(true) => {}
        Ok(false) => return expired(),
        Err(_) => return error(),
    }
    if !query_value(query, "error").is_empty() {
        if store::use_install_session(&app.slack.db, &state, now)
            .await
            .is_err()
        {
            return error();
        }
        return page(
            "Install cancelled",
            "<p>The install was cancelled. Nothing was added to your workspace.</p>",
            StatusCode::BAD_REQUEST,
        );
    }
    let code = query_value(query, "code");
    if code.is_empty() {
        return page(
            "Install failed",
            "<p>Slack didn't send a code. Start the install again.</p>",
            StatusCode::BAD_REQUEST,
        );
    }
    match store::use_install_session(&app.slack.db, &state, now).await {
        Ok(true) => {}
        Ok(false) => return expired(),
        Err(_) => return error(),
    }
    let form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("code", &code)
        .append_pair("redirect_uri", &format!("{public_url}/slack/oauth"))
        .finish();
    let response = app
        .slack
        .http
        .post(format!("{}/oauth.v2.access", app.slack.config.api_base))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(
            header::AUTHORIZATION,
            format!(
                "Basic {}",
                STANDARD.encode(format!("{client_id}:{client_secret}"))
            ),
        )
        .body(form)
        .send()
        .await;
    let granted: Value = match response {
        Ok(r) => match r.json().await {
            Ok(v) => v,
            Err(_) => return failed(),
        },
        Err(_) => return failed(),
    };
    let Some(token) = s(&granted, &["access_token"]).filter(|s| !s.is_empty()) else {
        return failed();
    };
    if granted["ok"] != true {
        return failed();
    }
    if granted["token_type"] != "bot" || !token.starts_with("xoxb-") {
        revoke(&app.slack, token).await;
        return failed();
    }
    let team_id = s(&granted, &["team", "id"]).filter(|s| !s.is_empty());
    if granted["is_enterprise_install"] == true || team_id.is_none() {
        revoke(&app.slack, token).await;
        return page(
            "One workspace at a time",
            "<p>GitNotify installs into one workspace at a time, not a whole Enterprise Grid organisation. Pick a single workspace and try again.</p>",
            StatusCode::BAD_REQUEST,
        );
    }
    let team_id = team_id.expect("checked workspace id");
    let w = store::NewWorkspace {
        team_id: team_id.into(),
        team_name: s(&granted, &["team", "name"]).map(str::to_owned),
        app_id: s(&granted, &["app_id"]).unwrap_or("").into(),
        bot_user_id: s(&granted, &["bot_user_id"]).unwrap_or("").into(),
        installed_by: s(&granted, &["authed_user", "id"]).unwrap_or("").into(),
        scopes: s(&granted, &["scope"]).unwrap_or("").into(),
        token: token.into(),
    };
    if store::save_workspace(
        &app.slack.db,
        app.slack.config.master_key.as_deref(),
        &w,
        now,
    )
    .await
    .is_err()
    {
        return error();
    }
    if audit(
        &app.slack.db,
        &format!(
            "slack:{}",
            s(&granted, &["authed_user", "id"]).unwrap_or("?")
        ),
        "workspace.installed",
        team_id,
        now,
    )
    .await
    .is_err()
    {
        return error();
    }
    tracing::info!(msg = "slack-install", team = team_id, outcome = "installed");
    page(
        "GitNotify is installed",
        &format!(
            "<p>GitNotify is now in <strong>{}</strong>. Run <code>/gitnotify help</code> in Slack to see what it can do.</p>",
            esc(s(&granted, &["team", "name"]).unwrap_or("your workspace"))
        ),
        StatusCode::OK,
    )
}

fn s<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut v = v;
    for k in path {
        v = v.get(k)?;
    }
    v.as_str()
}
async fn revoke(slack: &Slack, token: &str) {
    let _ = slack
        .http
        .post(format!("{}/auth.revoke", slack.config.api_base))
        .bearer_auth(token)
        .send()
        .await;
}
fn not_configured() -> Response {
    page(
        "Not configured yet",
        "<p>Slack isn't configured on this GitNotify yet.</p>",
        StatusCode::SERVICE_UNAVAILABLE,
    )
}
fn expired() -> Response {
    page(
        "This link has expired",
        "<p>Start the install again from the GitNotify link.</p>",
        StatusCode::GONE,
    )
}
fn failed() -> Response {
    page(
        "Install failed",
        "<p>Slack didn't complete the install. Nothing was added. Try again in a moment.</p>",
        StatusCode::BAD_GATEWAY,
    )
}
fn error() -> Response {
    tracing::error!(msg = "slack-install", outcome = "error");
    (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
}
