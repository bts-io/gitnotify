//! Signed Slack buttons for forgetting a person and changing incident ownership.
//! Replies go only to Slack's response hooks. Nothing here writes to GitHub or reads Slack messages.

use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use super::{
    app::SlackApp,
    blocks::code,
    people::{forget_person, person_by_user},
    store::routes_for_repo,
    text::mrkdwn,
};
use crate::{
    core::{run::RunKind, store::StoreError, types::IncidentStatus},
    runtime::{
        ownership::{Ownership, change_incident_owner, incident_by_id, parse_ownership_id},
        queue::{FactJob, IntentJob, Job, Tag},
    },
    shared::{audit::audit, ownership::ownership_follow_ups},
    verify::slack::verify_slack_request,
};

macro_rules! interaction_log {
    ($level:ident, $log:expr, $outcome:expr) => {{
        let log = $log;
        if let Some(incident) = log.incident {
            tracing::$level!(
                msg = "slack-interaction",
                team = log.team,
                user = log.user,
                action = log.action,
                incident,
                outcome = $outcome
            );
        } else {
            tracing::$level!(
                msg = "slack-interaction",
                team = log.team,
                user = log.user,
                action = log.action,
                outcome = $outcome
            );
        }
    }};
}

/// interactions.ts:21 handleSlackInteraction, after the body limit.
pub async fn handle_interaction(app: &SlackApp, headers: &HeaderMap, body: &[u8]) -> Response {
    let now = app.slack.clock.now_ms();
    let Some(secret) = &app.signing_secret else {
        return json_error(StatusCode::SERVICE_UNAVAILABLE, "not configured");
    };
    let header = |key| headers.get(key).and_then(|value| value.to_str().ok());
    if verify_slack_request(
        secret,
        header("x-slack-signature"),
        header("x-slack-request-timestamp"),
        body,
        now,
    )
    .is_err()
    {
        tracing::warn!(msg = "slack-interaction", outcome = "bad-signature");
        return json_error(StatusCode::UNAUTHORIZED, "invalid request signature");
    }
    let form: Vec<(String, String)> = url::form_urlencoded::parse(body).into_owned().collect();
    let payload = form.iter().find(|(key, _)| key == "payload");
    let Ok(body) = serde_json::from_str::<Value>(payload.map_or("", |(_, value)| value)) else {
        return json_error(StatusCode::BAD_REQUEST, "invalid JSON");
    };
    if !body.is_object() {
        return json_error(StatusCode::BAD_REQUEST, "invalid JSON");
    }
    if body["type"] != "block_actions" {
        return StatusCode::OK.into_response();
    }
    let team = body["team"]["id"].as_str().unwrap_or("");
    let user = body["user"]["id"].as_str().unwrap_or("");
    let action_id = body["actions"][0]["action_id"].as_str().unwrap_or("");
    if action_id.is_empty()
        || action_id
            .strip_prefix("link-")
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return StatusCode::OK.into_response();
    }
    let parsed = parse_ownership_id(action_id);
    let trigger = body["trigger_id"].as_str().unwrap_or("");
    if parsed.is_some()
        && (!(1..=100).contains(&trigger.len())
            || !trigger
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.'))
    {
        return json_error(StatusCode::BAD_REQUEST, "invalid interaction");
    }
    let forget = action_id.strip_prefix("forget:").and_then(|rest| {
        let (answer, owner) = rest.split_once(':')?;
        (matches!(answer, "yes" | "no") && !owner.is_empty()).then_some((answer, owner))
    });
    let action = match &parsed {
        Some(Ownership::Take { .. }) => "take".to_owned(),
        Some(Ownership::Give { .. }) => "give".to_owned(),
        None => forget.map_or_else(
            || "unknown".into(),
            |(answer, _)| format!("forget:{answer}"),
        ),
    };
    let incident = parsed.as_ref().map(|parsed| match parsed {
        Ownership::Take { id } | Ownership::Give { id, .. } => *id,
    });
    let reply = Reply {
        app,
        response_url: body["response_url"].as_str(),
        log: InteractionLog {
            team: team.into(),
            user: user.into(),
            action,
            incident,
        },
    };
    if let Some((answer, owner)) = forget {
        if user.is_empty() || user != owner {
            return reply.send(
                "Only the person who ran `/gitnotify forget-me` can answer this.",
                false,
                "answered",
            );
        }
        if answer == "no" {
            return reply.send("Nothing removed.", true, "answered");
        }
        let (linked, records) = match forget_person(&app.slack.db, team, user, now).await {
            Ok(counts) => counts,
            Err(_) => return reply.error(),
        };
        let text = if linked + records > 0 {
            format!(
                "Done: your GitNotify link in this workspace{} and {records} notification record(s) are gone. GitNotify won't notify you here unless you link again.",
                if linked == 0 { " (none existed)" } else { "" }
            )
        } else {
            "Nothing to forget: GitNotify holds no link or notification records for you in this workspace.".into()
        };
        return reply.send(text, true, "answered");
    }
    let Some(parsed) = parsed else {
        return reply.send("This button isn't recognised.", false, "answered");
    };
    match ownership(app, team, user, trigger, parsed, now, &reply).await {
        Ok(response) => response,
        Err(_) => reply.error(),
    }
}

struct Reply<'a> {
    app: &'a SlackApp,
    response_url: Option<&'a str>,
    log: InteractionLog,
}

#[derive(Clone)]
struct InteractionLog {
    team: String,
    user: String,
    action: String,
    incident: Option<i64>,
}

impl Reply<'_> {
    fn send(
        &self,
        text: impl Into<String>,
        replace_original: bool,
        outcome: &'static str,
    ) -> Response {
        interaction_log!(info, &self.log, outcome);
        if let Some(url) = self
            .response_url
            .filter(|url| self.app.slack.is_response_url(url))
        {
            let http = self.app.slack.http.clone();
            let url = url.to_owned();
            let log = self.log.clone();
            let body = json!({"response_type": "ephemeral", "replace_original": replace_original, "text": text.into()});
            tokio::spawn(async move {
                if http.post(url).json(&body).send().await.is_err() {
                    interaction_log!(warn, &log, "reply-failed");
                }
            });
        } else {
            interaction_log!(warn, &self.log, "bad-response-url");
        }
        StatusCode::OK.into_response()
    }

    fn error(&self) -> Response {
        interaction_log!(error, &self.log, "error");
        (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
    }
}

async fn ownership(
    app: &SlackApp,
    team: &str,
    user: &str,
    trigger: &str,
    parsed: Ownership,
    now: i64,
    reply: &Reply<'_>,
) -> Result<Response, StoreError> {
    let id = match &parsed {
        Ownership::Take { id } | Ownership::Give { id, .. } => *id,
    };
    let db = &app.slack.db;
    let resolved = "This incident is already resolved, so there's nothing to own.";
    let Some(row) = incident_by_id(db, id)
        .await?
        .filter(|row| row.status == IncidentStatus::Open)
    else {
        return Ok(reply.send(resolved, false, "answered"));
    };
    let Some(clicker) = person_by_user(db, team, user).await? else {
        return Ok(reply.send(
            "Only people linked to GitNotify in this workspace can change who owns an incident.",
            false,
            "answered",
        ));
    };
    if !routes_for_repo(db, row.repo_id)
        .await?
        .iter()
        .any(|route| route.team_id == team)
    {
        return Ok(reply.send(
            "This workspace doesn't follow that repository.",
            false,
            "answered",
        ));
    }
    let mut new_owner = clicker.github_login.clone();
    if let Ownership::Give { to, .. } = parsed {
        let target: Option<String> = sqlx::query_scalar("SELECT github_login FROM slack_people WHERE team_id = ? AND lower(github_login) = lower(?)")
            .bind(team).bind(to).fetch_optional(db).await?;
        let Some(login) = target else {
            return Ok(reply.send(
                "That person isn't linked in this workspace.",
                false,
                "answered",
            ));
        };
        new_owner = login;
    }
    let Some(fresh) = change_incident_owner(db, &row, &new_owner, now).await? else {
        return Ok(reply.send(resolved, false, "answered"));
    };
    audit(
        db,
        &format!("slack:{user}"),
        "incident.owner",
        &format!("{}:{new_owner}", row.id),
        now,
    )
    .await?;
    let interaction = format!("slack:{trigger}");
    let out = ownership_follow_ups(&fresh, &interaction, &clicker.github_login, &new_owner, now);
    let tag = Tag {
        delivery_id: format!("own:{interaction}"),
        event: "interaction".into(),
        repo: fresh.repo,
    };
    let jobs: Vec<Job> = out
        .facts
        .into_iter()
        .map(|fact| {
            Job::Fact(FactJob {
                tag: tag.clone(),
                fact,
            })
        })
        .chain(out.intents.into_iter().map(|intent| {
            Job::Intent(IntentJob {
                tag: tag.clone(),
                intent,
            })
        }))
        .collect();
    if app.queue.send_batch(&jobs).await.is_err() {
        interaction_log!(error, &reply.log, "enqueue-failed");
    }
    let what = if row.kind == RunKind::Ci {
        format!("CI on {}", code(&row.scope, 100))
    } else {
        mrkdwn(
            &row.label
                .unwrap_or_else(|| format!("the {} deploy", row.scope)),
            200,
        )
    };
    let text = if new_owner == clicker.github_login {
        format!("🔧 You own {what} now. The cards will update in a moment.")
    } else {
        format!(
            "👉 Handed {what} to {}. They'll hear about it if they're linked here.",
            mrkdwn(&new_owner, 200)
        )
    };
    Ok(reply.send(text, false, "owner-changed"))
}

fn json_error(status: StatusCode, text: &str) -> Response {
    (status, Json(json!({"error": text}))).into_response()
}
