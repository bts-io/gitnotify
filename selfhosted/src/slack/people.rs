//! The people linked in a Slack workspace, as the delivery reads and seeds them (cloud/src/slack/people.ts).
use sqlx::{Row, SqlitePool, sqlite::SqliteRow};

use crate::core::store::StoreError;
use crate::core::types::Person as GithubPerson;

/// people.ts:3 SlackNotify.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notify {
    Dm,
    Mention,
    Off,
}

impl Notify {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dm => "dm",
            Self::Mention => "mention",
            Self::Off => "off",
        }
    }
}

/// people.ts:4 SlackPerson.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub team_id: String,
    pub slack_user_id: String,
    pub github_login: String,
    pub github_user_id: Option<i64>,
    pub notify: Notify,
}

/// people.ts:11 `SLACK_USER_ID = /^[UW][A-Z0-9]{2,30}$/`.
pub fn is_slack_user_id(s: &str) -> bool {
    let bytes = s.as_bytes();
    (3..=31).contains(&bytes.len())
        && matches!(bytes[0], b'U' | b'W')
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// people.ts:28 saveSlackPerson.
pub async fn save_person(db: &SqlitePool, p: &Person, now: i64) -> Result<(), StoreError> {
    let mut tx = db.begin().await?;
    sqlx::query("DELETE FROM slack_people WHERE team_id = ? AND slack_user_id != ? AND (lower(github_login) = lower(?) OR (? IS NOT NULL AND github_user_id = ?))")
        .bind(&p.team_id).bind(&p.slack_user_id).bind(&p.github_login).bind(p.github_user_id).bind(p.github_user_id).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO slack_people (team_id, slack_user_id, github_login, github_user_id, notify, created_at) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (team_id, slack_user_id) DO UPDATE SET github_login = excluded.github_login, github_user_id = excluded.github_user_id, notify = excluded.notify")
        .bind(&p.team_id).bind(&p.slack_user_id).bind(&p.github_login).bind(p.github_user_id).bind(p.notify.as_str()).bind(now).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// people.ts:54 slackPersonFor: by GitHub id first, else by login (any case).
pub async fn person_for(
    db: &SqlitePool,
    team_id: &str,
    gh: &GithubPerson,
) -> Result<Option<Person>, StoreError> {
    let row = sqlx::query("SELECT team_id, slack_user_id, github_login, github_user_id, notify FROM slack_people WHERE team_id = ? AND ((? IS NOT NULL AND github_user_id = ?) OR lower(github_login) = lower(?)) ORDER BY github_user_id IS NULL LIMIT 1")
        .bind(team_id).bind(gh.id).bind(gh.id).bind(&gh.login).fetch_optional(db).await?;
    Ok(row.as_ref().map(person).transpose()?)
}

/// people.ts:68 slackPeopleIn.
pub async fn people_in(db: &SqlitePool, team_id: &str) -> Result<Vec<Person>, StoreError> {
    let rows = sqlx::query("SELECT * FROM slack_people WHERE team_id = ?")
        .bind(team_id)
        .fetch_all(db)
        .await?;
    Ok(rows.iter().map(person).collect::<Result<_, _>>()?)
}

fn notify(value: &str) -> Notify {
    match value {
        "dm" => Notify::Dm,
        "off" => Notify::Off,
        _ => Notify::Mention,
    }
}

fn person(row: &SqliteRow) -> Result<Person, sqlx::Error> {
    Ok(Person {
        team_id: row.try_get("team_id")?,
        slack_user_id: row.try_get("slack_user_id")?,
        github_login: row.try_get("github_login")?,
        github_user_id: row
            .try_get::<Option<i64>, _>("github_user_id")?
            .filter(|&id| id != 0),
        notify: notify(row.try_get("notify")?),
    })
}

// p4-link: linking and GitHub revocation.

/// people.ts:42 slackPersonByUser.
pub async fn person_by_user(
    db: &SqlitePool,
    team_id: &str,
    slack_user_id: &str,
) -> Result<Option<Person>, StoreError> {
    let row = sqlx::query("SELECT * FROM slack_people WHERE team_id = ? AND slack_user_id = ?")
        .bind(team_id)
        .bind(slack_user_id)
        .fetch_optional(db)
        .await?;
    Ok(row.as_ref().map(person).transpose()?)
}

/// people.ts:111 removeSlackGithubUser.
pub async fn remove_github_user(
    db: &SqlitePool,
    github_user_id: i64,
    login: &str,
) -> Result<i64, StoreError> {
    Ok(sqlx::query("DELETE FROM slack_people WHERE github_user_id = ? OR (github_user_id IS NULL AND lower(github_login) = lower(?))").bind(github_user_id).bind(login).execute(db).await?.rows_affected() as i64)
}

// p4-slack: the person's own commands.

/// people.ts:76 setSlackNotify: true when that person is linked here.
pub async fn set_notify(
    db: &SqlitePool,
    team_id: &str,
    slack_user_id: &str,
    notify: Notify,
) -> Result<bool, StoreError> {
    Ok(
        sqlx::query("UPDATE slack_people SET notify = ? WHERE team_id = ? AND slack_user_id = ?")
            .bind(notify.as_str())
            .bind(team_id)
            .bind(slack_user_id)
            .execute(db)
            .await?
            .rows_affected()
            == 1,
    )
}

/// people.ts:89 forgetSlackPerson: `(linked, records)`, records counting ledger rows and personal digests.
pub async fn forget_person(
    db: &SqlitePool,
    team_id: &str,
    slack_user_id: &str,
    now: i64,
) -> Result<(i64, i64), StoreError> {
    let mut tx = db.begin().await?;
    let linked = sqlx::query("DELETE FROM slack_people WHERE team_id = ? AND slack_user_id = ?")
        .bind(team_id)
        .bind(slack_user_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    let ledger = sqlx::query("DELETE FROM sends WHERE target IN (?, ?, ?)")
        .bind(format!("slack-dm:{team_id}:{slack_user_id}"))
        .bind(format!("slack-mention:{team_id}:{slack_user_id}"))
        .bind(format!("slack-email:{team_id}:{slack_user_id}"))
        .execute(&mut *tx)
        .await?
        .rows_affected();
    let digests = sqlx::query(
        "DELETE FROM slack_digests WHERE team_id = ? AND kind = 'person' AND slack_user_id = ?",
    )
    .bind(team_id)
    .bind(slack_user_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    crate::shared::audit::audit(
        db,
        &format!("slack:{slack_user_id}"),
        "person.forget",
        team_id,
        now,
    )
    .await?;
    Ok((linked as i64, (ledger + digests) as i64))
}
