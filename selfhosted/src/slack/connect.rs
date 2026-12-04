//! Slack's side of the shared GitHub sign-in flow (cloud/src/slack/connect.ts): what it stores and what its pages say.

use super::{
    people::{Notify, Person},
    store,
};
use crate::shared::page::esc;
use sqlx::SqlitePool;

use crate::core::store::StoreError;
use crate::github::{GitHubUser, ProvenRepo};
use crate::shared::connect::LinkPlatform;
use crate::shared::link::{LinkSession, Platform, Purpose};

pub struct SlackLink;

impl LinkPlatform for SlackLink {
    const PLATFORM: Platform = Platform::Slack;
    const NAME: &'static str = "Slack";
    const RECORD_BEFORE_REVOKE: bool = true;

    fn accepts(session: &LinkSession) -> bool {
        session.platform == Platform::Slack
    }

    fn expired_body(purpose: Option<Purpose>) -> String {
        format!(
            "<p>Links from <code>/gitnotify {}</code> last 10 minutes and work once. Run it again in Slack.</p>",
            command(purpose.unwrap_or(Purpose::Connect))
        )
    }

    fn cancelled_body(purpose: Purpose) -> String {
        format!(
            "<p>GitHub didn't sign you in. Run <code>/gitnotify {}</code> again to retry.</p>",
            command(purpose)
        )
    }

    fn failed_body(purpose: Purpose) -> String {
        format!(
            "<p>GitHub didn't accept the sign-in. Run <code>/gitnotify {}</code> again.</p>",
            command(purpose)
        )
    }

    fn linked_body(login: &str, notify: &str) -> String {
        let login = esc(login);
        let how = match notify {
            "dm" => "DM you",
            "off" => "not notify you",
            _ => "mention you in the repository's channel",
        };
        format!(
            r#"<p>You're linked as <strong>{login}</strong> in this workspace. GitNotify will {how} about reviews you're asked for, reviews of your pull requests, and incidents you own.</p>
        <p class="muted">Change it in Slack with <code>/gitnotify notify</code>. <code>/gitnotify forget-me</code> removes the link.</p>"#
        )
    }

    fn connected_footer() -> &'static str {
        "\n     <p>Back in Slack, <code>/gitnotify status</code> lists connected repositories. Creating their channels comes with <code>/gitnotify setup</code>.</p>"
    }

    fn log(purpose: Purpose, outcome: &'static str, session: &LinkSession, repos: Option<usize>) {
        let msg = match purpose {
            Purpose::Connect => "slack-connect",
            Purpose::Link => "slack-link",
        };
        match repos {
            Some(n) => tracing::info!(msg, team = session.space_id.as_str(), outcome, repos = n),
            None => tracing::info!(msg, team = session.space_id.as_str(), outcome),
        }
    }

    async fn connected_repo_ids(
        db: &SqlitePool,
        session: &LinkSession,
    ) -> Result<Vec<i64>, StoreError> {
        Ok(store::connected_repos(db, &session.space_id)
            .await?
            .into_iter()
            .map(|repo| repo.repo_id)
            .collect())
    }

    async fn connect_repos(
        db: &SqlitePool,
        session: &LinkSession,
        repos: &[ProvenRepo],
        now: i64,
    ) -> Result<(), StoreError> {
        store::connect_repos(
            db,
            &session.space_id,
            &session.user_id,
            session.github_user_id,
            repos,
            now,
        )
        .await
    }

    async fn link_person(
        db: &SqlitePool,
        session: &LinkSession,
        user: &GitHubUser,
        now: i64,
    ) -> Result<&'static str, StoreError> {
        let before = super::people::person_by_user(db, &session.space_id, &session.user_id).await?;
        let notify = before.map(|p| p.notify).unwrap_or(Notify::Mention);
        super::people::save_person(
            db,
            &Person {
                team_id: session.space_id.clone(),
                slack_user_id: session.user_id.clone(),
                github_login: user.login.clone(),
                github_user_id: Some(user.id as i64),
                notify,
            },
            now,
        )
        .await?;
        crate::shared::audit::audit(
            db,
            &format!("slack:{}", session.user_id),
            "person.link",
            &format!("{}:{}", session.space_id, user.id),
            now,
        )
        .await?;
        Ok(notify.as_str())
    }
}

fn command(purpose: Purpose) -> &'static str {
    purpose.as_str()
}
