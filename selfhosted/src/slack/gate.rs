//! Who may run the workspace-wide commands (cloud/src/slack/gate.ts): the person who installed GitNotify, or a
//! workspace admin or owner as Slack's `users.info` says. Read only, never cached.

use super::client::{Slack, SlackError};

/// gate.ts:6 the four answers of mayManage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    Ok,
    NotInstalled,
    NotAllowed,
    Unknown,
}

/// gate.ts:4 mayManage. An error reading the workspace row is `Err` (the Worker throws there), every later failure
/// is `Gate::Unknown`.
pub async fn may_manage(slack: &Slack, team_id: &str, user_id: &str) -> Result<Gate, SlackError> {
    let Some(w) = super::store::workspace_by_team(&slack.db, team_id).await? else {
        return Ok(Gate::NotInstalled);
    };
    if !w.active {
        return Ok(Gate::NotInstalled);
    }
    if w.installed_by == user_id {
        return Ok(Gate::Ok);
    }
    let token =
        match super::store::workspace_token(&slack.db, team_id, slack.config.master_key.as_deref())
            .await
        {
            Ok(Some(t)) => t,
            _ => return Ok(Gate::Unknown),
        };
    let r = match super::api::slack_api(
        slack,
        &token,
        "users.info",
        &[("user", user_id.to_owned())],
        0.0,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return Ok(Gate::Unknown),
    };
    if !r.ok {
        return Ok(if r.error.as_deref() == Some("user_not_found") {
            Gate::NotAllowed
        } else {
            Gate::Unknown
        });
    }
    Ok(
        if ["is_admin", "is_owner", "is_primary_owner"]
            .iter()
            .any(|k| r.body["user"][k] == true)
        {
            Gate::Ok
        } else {
            Gate::NotAllowed
        },
    )
}
