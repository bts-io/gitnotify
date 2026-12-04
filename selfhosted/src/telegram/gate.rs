//! Who may run the group-wide commands (cloud/src/telegram/gate.ts): a group admin or its creator, as Telegram's
//! `getChatMember` says. Read only, never cached.

use super::client::Telegram;

/// gate.ts:7 the three answers of mayManageGroup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    Ok,
    NotAllowed,
    Unknown,
}

/// gate.ts:3 mayManageGroup. No bot token or a refused call is `Unknown`.
pub async fn may_manage_group(telegram: &Telegram, chat_id: i64, user_id: i64) -> Gate {
    if telegram.config.bot_token.is_none() {
        return Gate::Unknown;
    }
    let r = super::api::bot_api(
        telegram,
        "getChatMember",
        &serde_json::json!({"chat_id":chat_id,"user_id":user_id}),
    )
    .await;
    if !r.ok {
        return Gate::Unknown;
    }
    match r.result.as_ref().and_then(|v| v["status"].as_str()) {
        Some("creator" | "administrator") => Gate::Ok,
        _ => Gate::NotAllowed,
    }
}
