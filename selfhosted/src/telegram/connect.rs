//! Telegram's side of the shared GitHub sign-in flow (cloud/src/telegram/connect.ts): what it stores and what its pages say.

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

pub struct TelegramLink;

impl LinkPlatform for TelegramLink {
    const PLATFORM: Platform = Platform::Telegram;
    const NAME: &'static str = "Telegram";
    const RECORD_BEFORE_REVOKE: bool = true;

    fn accepts(session: &LinkSession) -> bool {
        session.platform == Platform::Telegram
            && session.space_id.parse::<i64>().is_ok()
            && session.user_id.parse::<i64>().is_ok()
    }

    fn expired_body(purpose: Option<Purpose>) -> String {
        format!(
            "<p>Links from <code>/{}</code> last 10 minutes and work once. Run it again in your Telegram group.</p>",
            command(purpose.unwrap_or(Purpose::Connect))
        )
    }

    fn cancelled_body(purpose: Purpose) -> String {
        format!(
            "<p>GitHub didn't sign you in. Run <code>/{}</code> again to retry.</p>",
            command(purpose)
        )
    }

    fn failed_body(purpose: Purpose) -> String {
        format!(
            "<p>GitHub didn't accept the sign-in. Run <code>/{}</code> again.</p>",
            command(purpose)
        )
    }

    fn linked_body(login: &str, notify: &str) -> String {
        let login = esc(login);
        let how = match notify {
            "dm" => "message you privately",
            "off" => "not notify you",
            _ => "mention you in the repository's topic",
        };
        format!(
            r#"<p>You're linked as <strong>{login}</strong> in this group. GitNotify will {how} about reviews you're asked for, reviews of your pull requests, and incidents you own.</p><p class="muted">Change it in Telegram with <code>/notify</code>. <code>/forget_me</code> removes the link.</p>"#
        )
    }

    fn connected_footer() -> &'static str {
        "\n     <p>Back in Telegram, <code>/status</code> lists connected repositories. <code>/setup</code> creates their topics.</p>"
    }

    fn log(purpose: Purpose, outcome: &'static str, session: &LinkSession, repos: Option<usize>) {
        let msg = match purpose {
            Purpose::Connect => "telegram-connect",
            Purpose::Link => "telegram-link",
        };
        match repos {
            Some(n) => tracing::info!(msg, chat = ids(session).0, outcome, repos = n),
            None => tracing::info!(msg, chat = ids(session).0, outcome),
        }
    }

    async fn connected_repo_ids(
        db: &SqlitePool,
        session: &LinkSession,
    ) -> Result<Vec<i64>, StoreError> {
        Ok(store::connected_repos(db, ids(session).0)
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
            ids(session).0,
            ids(session).1,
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
        let before = super::people::person_by_user(db, ids(session).0, ids(session).1).await?;
        let notify = before.map(|p| p.notify).unwrap_or(Notify::Mention);
        super::people::save_person(
            db,
            &Person {
                chat_id: ids(session).0,
                telegram_user_id: ids(session).1,
                github_login: user.login.clone(),
                github_user_id: Some(user.id as i64),
                notify,
            },
            now,
        )
        .await?;
        crate::shared::audit::audit(
            db,
            &format!("telegram:{}", session.user_id),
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

fn ids(session: &LinkSession) -> (i64, i64) {
    (
        session.space_id.parse().unwrap_or(0),
        session.user_id.parse().unwrap_or(0),
    )
}
