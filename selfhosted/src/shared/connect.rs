//! The GitHub sign-in web flow every platform shares (cloud/src/discord/connect.ts, slack/connect.ts,
//! telegram/connect.ts, links.ts): a one-time link from a chat, a cookie binding this browser to it, GitHub sign-in
//! through the GitHub App's user authorisation, the repositories this person provably administers, a pick, saved
//! for the space. The token is used once and revoked. Only what each platform stores and says differs, and that
//! lives in each platform's `connect.rs` behind `LinkPlatform`. This module never names an integration.

use std::future::Future;
use std::sync::Arc;

use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use sqlx::SqlitePool;

use crate::config::Config;
use crate::core::store::StoreError;
use crate::github::{GitHub, GitHubOAuth, GitHubUser, ProvenRepo};
use crate::runtime::clock::Clock;
use crate::shared::link::{self, LINK_COOKIE, LinkSession, Platform, Purpose};
use crate::shared::page::{encode_uri_component, esc, page};
use crate::shared::picker::REPO_PICKER;
use crate::shared::self_revokes::note_self_revoke;

/// The body limit of the picker's form post.
pub const MAX_FORM: usize = 64 * 1024;

/// GitHub sign-in settings and client for the web flow.
#[derive(Clone)]
pub struct Links {
    pub github: Arc<GitHub>,
    /// `client_id` and `client_secret` are empty when unset, `redirect_uri` is `{PUBLIC_URL}/oauth/github`.
    pub oauth: Arc<GitHubOAuth>,
    /// `GITHUB_APP_CLIENT_ID` is set (connect.ts:44).
    pub configured: bool,
    /// `GITHUB_APP_SLUG`, empty when unset (connect.ts:132).
    pub app_slug: String,
}

impl Links {
    pub fn new(
        github: GitHub,
        client_id: Option<String>,
        client_secret: Option<String>,
        public_url: Option<String>,
        app_slug: Option<String>,
    ) -> Self {
        Self {
            github: Arc::new(github),
            configured: client_id.is_some(),
            oauth: Arc::new(GitHubOAuth {
                client_id: client_id.unwrap_or_default(),
                client_secret: client_secret.unwrap_or_default(),
                redirect_uri: format!("{}/oauth/github", public_url.unwrap_or_default()),
            }),
            app_slug: app_slug.unwrap_or_default(),
        }
    }

    pub fn from_config(config: &Config, github: GitHub) -> Self {
        Self::new(
            github,
            config.github_app_client_id.clone(),
            config.github_app_client_secret.clone(),
            config.public_url.clone(),
            config.github_app_slug.clone(),
        )
    }

    /// Nothing set: every start page answers 503.
    pub fn unconfigured() -> Self {
        Self::new(GitHub::default(), None, None, None, None)
    }
}

/// What the flow's handlers share.
#[derive(Clone)]
pub struct LinkContext {
    pub db: SqlitePool,
    pub clock: Clock,
    pub links: Links,
}

/// How each platform stores and words its links.
/// Implemented by each platform's `LinkPlatform` impl, outside this module.
pub trait LinkPlatform: Send + Sync + 'static {
    const PLATFORM: Platform;
    /// `Discord`, `Slack` or `Telegram`, in "Open the link from {NAME} again, in this browser."
    const NAME: &'static str;
    /// Discord notes and revokes before it records a `/link` person (connect.ts:79 to 98), Slack and Telegram
    /// record first (slack/connect.ts:69 to 104).
    const RECORD_BEFORE_REVOKE: bool;

    /// A live session of this platform the flow may use. Telegram also needs numeric ids.
    fn accepts(session: &LinkSession) -> bool;
    /// The 410 page's body. `purpose` is the nonce's stored purpose on this platform, if it has one.
    fn expired_body(purpose: Option<Purpose>) -> String;
    fn cancelled_body(purpose: Purpose) -> String;
    fn failed_body(purpose: Purpose) -> String;
    /// The `/link` page's body. `notify` is `dm`, `mention` or `off`.
    fn linked_body(login: &str, notify: &str) -> String;
    /// The text after the connected list (connect.ts:174).
    fn connected_footer() -> &'static str;
    /// One log line with this platform's message name and space field.
    fn log(purpose: Purpose, outcome: &'static str, session: &LinkSession, repos: Option<usize>);

    /// The repository ids already connected for the session's space.
    fn connected_repo_ids(
        db: &SqlitePool,
        session: &LinkSession,
    ) -> impl Future<Output = Result<Vec<i64>, StoreError>> + Send;
    /// Records `repos` for the session's space and audits each one.
    fn connect_repos(
        db: &SqlitePool,
        session: &LinkSession,
        repos: &[ProvenRepo],
        now: i64,
    ) -> impl Future<Output = Result<(), StoreError>> + Send;
    /// Links the session's person to `user`, keeping their notify choice (else `mention`), audits it, and returns
    /// the stored notify (`dm`, `mention` or `off`).
    fn link_person(
        db: &SqlitePool,
        session: &LinkSession,
        user: &GitHubUser,
        now: i64,
    ) -> impl Future<Output = Result<&'static str, StoreError>> + Send;
}

/// `GET {prefix}/connect/{nonce}` (connect.ts:40).
pub async fn start<T: LinkPlatform>(cx: &LinkContext, nonce: &str) -> Response {
    let now = cx.clock.now_ms();
    match session::<T>(cx, nonce, now, true).await {
        Err(_) => return error(),
        Ok(None) => return expired::<T>(cx, nonce).await,
        Ok(Some(_)) => {}
    }
    if !cx.links.configured {
        return page(
            "Not configured yet",
            "<p>GitHub sign-in isn't configured on this GitNotify yet.</p>",
            StatusCode::SERVICE_UNAVAILABLE,
        );
    }
    let mut response = redirect(&cx.links.github.authorize_url(&cx.links.oauth, nonce));
    response.headers_mut().insert(
        header::SET_COOKIE,
        format!("{LINK_COOKIE}={nonce}; Max-Age=600; Path=/; HttpOnly; Secure; SameSite=Lax")
            .parse()
            .expect("validated nonce"),
    );
    response
}

/// `/oauth/github` for a session of platform `T` (connect.ts:55, slack/connect.ts:44, telegram/connect.ts:44).
pub async fn callback<T: LinkPlatform>(
    cx: &LinkContext,
    query: Option<&str>,
    headers: &HeaderMap,
) -> Response {
    let now = cx.clock.now_ms();
    let state = query_value(query, "state");
    let code = query_value(query, "code");
    if state.is_empty() || link_cookie(headers).as_deref() != Some(state.as_str()) {
        return mismatch::<T>();
    }
    let session = match session::<T>(cx, &state, now, true).await {
        Err(_) => return error(),
        Ok(None) => return expired::<T>(cx, &state).await,
        Ok(Some(s)) => s,
    };
    if code.is_empty() {
        return page(
            "Sign-in cancelled",
            &T::cancelled_body(session.purpose),
            StatusCode::BAD_REQUEST,
        );
    }
    let token = match cx.links.github.exchange(&cx.links.oauth, &code).await {
        Err(_) => return error(),
        Ok(Some(t)) if !t.is_empty() => t,
        _ => {
            return page(
                "GitHub sign-in failed",
                &T::failed_body(session.purpose),
                StatusCode::BAD_GATEWAY,
            );
        }
    };
    let user = match cx.links.github.github_user(&token).await {
        Ok(user) => user,
        Err(_) => {
            cx.links.github.revoke(&cx.links.oauth, &token).await;
            return error();
        }
    };
    if session.purpose == Purpose::Link {
        if !T::RECORD_BEFORE_REVOKE {
            finish(cx, user.id as i64, &token, now).await;
        }
        let outcome = record_link::<T>(cx, &session, &user, now).await;
        if T::RECORD_BEFORE_REVOKE {
            finish(cx, user.id as i64, &token, now).await;
        }
        return match outcome {
            Err(_) => error(),
            Ok(None) => expired::<T>(cx, &state).await,
            Ok(Some(notify)) => page(
                "Linked",
                &T::linked_body(&user.login, notify),
                StatusCode::OK,
            ),
        };
    }
    let outcome: Result<(), ()> = async {
        let proven = cx.links.github.proven_repos(&token).await.map_err(|_| ())?;
        link::prove_link_session(&cx.db, &state, &user, &proven)
            .await
            .map_err(|_| ())?;
        T::log(Purpose::Connect, "proven", &session, Some(proven.len()));
        Ok(())
    }
    .await;
    finish(cx, user.id as i64, &token, now).await;
    if outcome.is_err() {
        return error();
    }
    redirect(&format!("{}/connect/{state}/select", T::PLATFORM.prefix()))
}

/// `GET {prefix}/connect/{nonce}/select` (connect.ts:125).
pub async fn select<T: LinkPlatform>(
    cx: &LinkContext,
    nonce: &str,
    headers: &HeaderMap,
) -> Response {
    let now = cx.clock.now_ms();
    if link_cookie(headers).as_deref() != Some(nonce) {
        return mismatch::<T>();
    }
    let session = match session::<T>(cx, nonce, now, T::PLATFORM == Platform::Discord).await {
        Err(_) => return error(),
        Ok(Some(s)) if s.proven.is_some() => s,
        _ => return expired::<T>(cx, nonce).await,
    };
    let proven = session.proven.as_ref().expect("proven session");
    let already = match T::connected_repo_ids(&cx.db, &session).await {
        Ok(ids) => ids,
        Err(_) => return error(),
    };
    let install = format!(
        "https://github.com/apps/{}/installations/new",
        encode_uri_component(&cx.links.app_slug)
    );
    let rows = proven.iter().map(|repo| {
        let connected = already.contains(&(repo.repo_id as i64));
        format!("<label class=\"repo\" data-name=\"{}\"><input type=\"checkbox\" name=\"repo\" value=\"{}\" {}>\n        <span>{}</span>{}{}</label>", esc(&repo.full_name.to_lowercase()), repo.repo_id, if connected { "checked" } else { "" }, esc(&repo.full_name), if repo.private { "<small>private</small>" } else { "" }, if connected { "<small>connected</small>" } else { "" })
    }).collect::<String>();
    let inner = if proven.is_empty() {
        "<p>None yet.</p>".to_string()
    } else {
        format!(
            "<form method=\"post\" action=\"{}/connect/{}\">\n     <div class=\"bar\" id=\"bar\" hidden><input type=\"search\" id=\"q\" placeholder=\"Search {} repositories\" autocomplete=\"off\" aria-label=\"Search repositories\"><span class=\"muted\" id=\"count\"></span></div>\n     <div id=\"list\">{rows}</div><p class=\"muted\" id=\"none\" hidden>No repository matches.</p>\n     <div class=\"submit\"><button type=\"submit\">Connect selected</button></div></form>{REPO_PICKER}",
            T::PLATFORM.prefix(),
            esc(nonce),
            proven.len()
        )
    };
    let body = format!(
        "<p>Signed in as <strong>{}</strong>. These are the repositories GitNotify is installed on <em>and</em> you administer.</p>\n     {inner}\n     <p class=\"muted\">Missing one? <a href=\"{}\">Install GitNotify on another account or repository</a>, then you'll come back here.</p>",
        esc(session.github_login.as_deref().unwrap_or("?")),
        esc(&install)
    );
    page("Choose repositories", &body, StatusCode::OK)
}

/// `POST {prefix}/connect/{nonce}` (connect.ts:157).
pub async fn save<T: LinkPlatform>(
    cx: &LinkContext,
    nonce: &str,
    headers: &HeaderMap,
    body: &Bytes,
) -> Response {
    let now = cx.clock.now_ms();
    if link_cookie(headers).as_deref() != Some(nonce) {
        return mismatch::<T>();
    }
    let session = match session::<T>(cx, nonce, now, T::PLATFORM == Platform::Discord).await {
        Err(_) => return error(),
        Ok(Some(s)) if s.proven.is_some() => s,
        _ => return expired::<T>(cx, nonce).await,
    };
    let form = headers
        .get(header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.split(';').next())
        .is_some_and(|s| {
            s.trim()
                .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        });
    let picked: Vec<f64> = if form {
        url::form_urlencoded::parse(body)
            .filter(|(k, _)| k == "repo")
            .map(|(_, value)| {
                let value = value.trim();
                if value.is_empty() {
                    0.0
                } else {
                    value.parse().unwrap_or(f64::NAN)
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    let chosen: Vec<ProvenRepo> = session
        .proven
        .as_ref()
        .expect("proven session")
        .iter()
        .filter(|repo| picked.contains(&(repo.repo_id as f64)))
        .cloned()
        .collect();
    match link::use_link_session(&cx.db, nonce, now).await {
        Err(_) => return error(),
        Ok(false) => return expired::<T>(cx, nonce).await,
        Ok(true) => {}
    }
    if T::connect_repos(&cx.db, &session, &chosen, now)
        .await
        .is_err()
    {
        return error();
    }
    T::log(Purpose::Connect, "connected", &session, Some(chosen.len()));
    let list = if chosen.is_empty() {
        String::new()
    } else {
        format!(
            "<ul>{}</ul>",
            chosen
                .iter()
                .map(|repo| format!("<li>{}</li>", esc(&repo.full_name)))
                .collect::<String>()
        )
    };
    page(
        if chosen.is_empty() {
            "Nothing connected"
        } else {
            "Connected"
        },
        &format!("{list}{}", T::connected_footer()),
        StatusCode::OK,
    )
}

/// `GET /connect/installed`: the GitHub App's one Setup URL (links.ts:11).
pub async fn installed(cx: &LinkContext, headers: &HeaderMap) -> Response {
    let now = cx.clock.now_ms();
    let nonce = link_cookie(headers);
    if let Some(nonce) = &nonce {
        match link::live_link_session(&cx.db, nonce, now).await {
            Err(_) => return error(),
            Ok(Some(s)) => return redirect(&s.platform.connect_path(nonce)),
            Ok(None) => {}
        }
    }
    let platform = if let Some(nonce) = &nonce {
        match link::link_platform(&cx.db, nonce).await {
            Ok(p) => p,
            Err(_) => return error(),
        }
    } else {
        None
    };
    let body = match platform {
        Some(Platform::Telegram) => {
            "<p>Return to Telegram and run <code>/connect</code> in your group to choose repositories.</p>"
        }
        Some(Platform::Slack) => {
            "<p>Return to Slack and run <code>/gitnotify connect</code> in your workspace to choose repositories.</p>"
        }
        _ => {
            "<p>Return to Discord and run <code>/github connect</code> in your server to choose repositories.</p>"
        }
    };
    page("GitNotify is installed", body, StatusCode::OK)
}

/// The `gn_link` cookie as Hono's `getCookie` reads it.
pub fn link_cookie(headers: &HeaderMap) -> Option<String> {
    cookie(headers, LINK_COOKIE)
}

/// The first valid cookie with this name, using the shared browser flow rules.
pub fn cookie(headers: &HeaderMap, cookie_name: &str) -> Option<String> {
    let cookies = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect::<Vec<_>>()
        .join("; ");
    if !cookies.contains(cookie_name) {
        return None;
    }
    for piece in cookies.split(';') {
        let Some((name, value)) = piece.split_once('=') else {
            continue;
        };
        if name.trim_matches([' ', '\t']) != cookie_name {
            continue;
        }
        let value = value.trim_matches([' ', '\t']);
        let value = if value.starts_with('"') && value.ends_with('"') {
            value.get(1..value.len().saturating_sub(1)).unwrap_or("")
        } else {
            value
        };
        if value
            .chars()
            .all(|c| matches!(c, ' ' | '!' | '#'..=':' | '<'..='[' | ']'..='~'))
        {
            return Some(value.to_string());
        }
    }
    None
}

/// One connected repository of a space, as `connectedRepos` returns it (discord/store.ts:317).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectedRepo {
    pub repo_id: i64,
    pub full_name: String,
    pub routed: bool,
}

fn redirect(location: &str) -> Response {
    (StatusCode::FOUND, [(header::LOCATION, location)], "").into_response()
}

fn error() -> Response {
    tracing::error!(msg = "oauth", outcome = "error");
    (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
}

fn mismatch<T: LinkPlatform>() -> Response {
    page(
        "Link mismatch",
        &format!(
            "<p>Open the link from {} again, in this browser.</p>",
            T::NAME
        ),
        StatusCode::BAD_REQUEST,
    )
}

async fn expired<T: LinkPlatform>(cx: &LinkContext, nonce: &str) -> Response {
    let purpose = if T::PLATFORM == Platform::Discord {
        None
    } else {
        match link::link_purpose(&cx.db, nonce, T::PLATFORM).await {
            Ok(p) => p,
            Err(_) => return error(),
        }
    };
    page(
        "This link has expired",
        &T::expired_body(purpose),
        StatusCode::GONE,
    )
}

async fn session<T: LinkPlatform>(
    cx: &LinkContext,
    nonce: &str,
    now: i64,
    allow_link: bool,
) -> Result<Option<LinkSession>, StoreError> {
    Ok(link::live_link_session(&cx.db, nonce, now)
        .await?
        .filter(|s| T::accepts(s) && (allow_link || s.purpose == Purpose::Connect)))
}

pub(crate) fn query_value(query: Option<&str>, key: &str) -> String {
    url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .find(|(k, _)| k == key)
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default()
}

async fn finish(cx: &LinkContext, user_id: i64, token: &str, now: i64) {
    note_self_revoke(&cx.db, user_id, now).await;
    cx.links.github.revoke(&cx.links.oauth, token).await;
}

async fn record_link<T: LinkPlatform>(
    cx: &LinkContext,
    session: &LinkSession,
    user: &GitHubUser,
    now: i64,
) -> Result<Option<&'static str>, StoreError> {
    if !link::use_link_session(&cx.db, &session.nonce, now).await? {
        return Ok(None);
    }
    let notify = T::link_person(&cx.db, session, user, now).await?;
    T::log(Purpose::Link, "linked", session, None);
    Ok(Some(notify))
}
