//! The people linked in a Telegram group, as the delivery reads and seeds them (cloud/src/telegram/people.ts).

use sqlx::SqlitePool;

use crate::core::store::StoreError;
use crate::core::types::Person as GithubPerson;

/// people.ts:3 TelegramNotify.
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

/// people.ts:4 TelegramPerson.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub chat_id: i64,
    pub telegram_user_id: i64,
    pub github_login: String,
    pub github_user_id: Option<i64>,
    pub notify: Notify,
}

/// people.ts:12 isTelegramUserId: a positive safe integer (1 to 2^53 - 1).
pub fn is_telegram_user_id(id: i64) -> bool {
    (1..=9_007_199_254_740_991).contains(&id)
}

/// people.ts:31 saveTelegramPerson.
pub async fn save_person(db: &SqlitePool, p: &Person, now: i64) -> Result<(), StoreError> {
    let mut tx = db.begin().await?;
    sqlx::query("DELETE FROM telegram_people WHERE chat_id = ? AND telegram_user_id != ? AND (lower(github_login) = lower(?) OR (? IS NOT NULL AND github_user_id = ?))")
        .bind(p.chat_id).bind(p.telegram_user_id).bind(&p.github_login).bind(p.github_user_id).bind(p.github_user_id)
        .execute(&mut *tx).await?;
    sqlx::query("INSERT INTO telegram_people (chat_id, telegram_user_id, github_login, github_user_id, notify, created_at) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (chat_id, telegram_user_id) DO UPDATE SET github_login = excluded.github_login, github_user_id = excluded.github_user_id, notify = excluded.notify")
        .bind(p.chat_id).bind(p.telegram_user_id).bind(&p.github_login).bind(p.github_user_id).bind(p.notify.as_str()).bind(now)
        .execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// people.ts:57 telegramPersonFor: by GitHub id first, else by login (any case).
pub async fn person_for(
    db: &SqlitePool,
    chat_id: i64,
    gh: &GithubPerson,
) -> Result<Option<Person>, StoreError> {
    let row = sqlx::query("SELECT * FROM telegram_people WHERE chat_id = ? AND ((? IS NOT NULL AND github_user_id = ?) OR lower(github_login) = lower(?)) ORDER BY github_user_id IS NULL LIMIT 1")
        .bind(chat_id).bind(gh.id).bind(gh.id).bind(&gh.login).fetch_optional(db).await?;
    row.as_ref().map(person).transpose()
}

/// people.ts:71 telegramPeopleIn.
pub async fn people_in(db: &SqlitePool, chat_id: i64) -> Result<Vec<Person>, StoreError> {
    sqlx::query("SELECT * FROM telegram_people WHERE chat_id = ?")
        .bind(chat_id)
        .fetch_all(db)
        .await?
        .iter()
        .map(person)
        .collect()
}

fn notify(value: &str) -> Notify {
    match value {
        "dm" => Notify::Dm,
        "off" => Notify::Off,
        _ => Notify::Mention,
    }
}

fn person(row: &sqlx::sqlite::SqliteRow) -> Result<Person, StoreError> {
    use sqlx::Row;
    Ok(Person {
        chat_id: row.try_get("chat_id")?,
        telegram_user_id: row.try_get("telegram_user_id")?,
        github_login: row.try_get("github_login")?,
        github_user_id: row
            .try_get::<Option<i64>, _>("github_user_id")?
            .filter(|&id| id != 0),
        notify: notify(row.try_get("notify")?),
    })
}

// p4-link: linking and GitHub revocation.

/// people.ts:45 telegramPersonByUser.
pub async fn person_by_user(
    db: &SqlitePool,
    chat_id: i64,
    telegram_user_id: i64,
) -> Result<Option<Person>, StoreError> {
    let row =
        sqlx::query("SELECT * FROM telegram_people WHERE chat_id = ? AND telegram_user_id = ?")
            .bind(chat_id)
            .bind(telegram_user_id)
            .fetch_optional(db)
            .await?;
    row.as_ref().map(person).transpose()
}

/// people.ts:117 removeTelegramGithubUser.
pub async fn remove_github_user(
    db: &SqlitePool,
    github_user_id: i64,
    login: &str,
) -> Result<i64, StoreError> {
    let mut tx = db.begin().await?;
    sqlx::query("DELETE FROM telegram_digests WHERE kind = 'person' AND (chat_id, telegram_user_id) IN (SELECT chat_id, telegram_user_id FROM telegram_people WHERE github_user_id = ? OR (github_user_id IS NULL AND lower(github_login) = lower(?)))").bind(github_user_id).bind(login).execute(&mut *tx).await?;
    let count = sqlx::query("DELETE FROM telegram_people WHERE github_user_id = ? OR (github_user_id IS NULL AND lower(github_login) = lower(?))").bind(github_user_id).bind(login).execute(&mut *tx).await?.rows_affected();
    tx.commit().await?;
    Ok(count as i64)
}

// p4-telegram: `/notify` and `/forget_me`.

/// people.ts:79 setTelegramNotify: true when that person is linked in that group.
pub async fn set_notify(
    db: &SqlitePool,
    chat_id: i64,
    telegram_user_id: i64,
    notify: Notify,
) -> Result<bool, StoreError> {
    Ok(sqlx::query(
        "UPDATE telegram_people SET notify = ? WHERE chat_id = ? AND telegram_user_id = ?",
    )
    .bind(notify.as_str())
    .bind(chat_id)
    .bind(telegram_user_id)
    .execute(db)
    .await?
    .rows_affected()
        == 1)
}

/// people.ts:92 forgetTelegramPerson: (link rows removed, notification records removed), then the audit row.
pub async fn forget_person(
    db: &SqlitePool,
    chat_id: i64,
    telegram_user_id: i64,
    now: i64,
) -> Result<(i64, i64), StoreError> {
    let mut tx = db.begin().await?;
    let linked =
        sqlx::query("DELETE FROM telegram_people WHERE chat_id = ? AND telegram_user_id = ?")
            .bind(chat_id)
            .bind(telegram_user_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    let sends = sqlx::query("DELETE FROM sends WHERE target IN (?, ?, ?, ?)")
        .bind(format!("telegram-dm:{telegram_user_id}"))
        .bind(format!("telegram-mention:{chat_id}:{telegram_user_id}"))
        .bind(format!("telegram-dm:{chat_id}:{telegram_user_id}"))
        .bind(format!("telegram-email:{chat_id}:{telegram_user_id}"))
        .execute(&mut *tx)
        .await?
        .rows_affected();
    let digests=sqlx::query("DELETE FROM telegram_digests WHERE chat_id = ? AND kind = 'person' AND telegram_user_id = ?").bind(chat_id).bind(telegram_user_id).execute(&mut *tx).await?.rows_affected();
    tx.commit().await?;
    crate::shared::audit::audit(
        db,
        &format!("telegram:{telegram_user_id}"),
        "person.forget",
        &chat_id.to_string(),
        now,
    )
    .await?;
    Ok((linked as i64, (sends + digests) as i64))
}
