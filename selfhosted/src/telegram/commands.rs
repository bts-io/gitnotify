//! The bot's command replies (cloud/src/telegram/commands.ts): help, the fixed answers, the private sign-in
//! messages and `/status`. Every text from outside GitNotify goes through `html()`.

use super::people::Person;
use super::store::{ChatRoute, Group};
use crate::shared::connect::ConnectedRepo;

/// commands.ts:31.
pub const WELCOME: &str = "<b>GitNotify is here.</b> It posts live cards for pull requests, CI and deploys, and never reads this group's messages. Next, a group admin makes GitNotify an admin with Manage Topics. /help lists the commands.";
/// commands.ts:33.
pub const REFUSAL: &str = "GitNotify only works in private groups. This group has a public link, so anyone could read its cards. Remove the public link, then add GitNotify again.";
/// commands.ts:35.
pub const PRIVATE_CHAT: &str =
    "GitNotify works in groups. Add it to a private group, then run /status there.";
/// commands.ts:119.
pub const ANONYMOUS: &str = "GitNotify can't tell which admin sent this, because it was sent anonymously. Turn off Remain anonymous for a moment, or ask another admin.";
/// commands.ts:121.
pub const UNKNOWN_ROLE: &str = "GitNotify couldn't check your role in this group just now. Make GitNotify an admin here, then try again.";
/// commands.ts:123.
pub const DM_SENT: &str =
    "GitNotify sent you a private message with a one-time GitHub sign-in link.";
/// commands.ts:124.
pub const DM_BLOCKED: &str = "GitNotify can only send you the sign-in link privately. Open a chat with GitNotify and press Start, then run /connect here again.";
/// commands.ts:126.
pub const DM_FAILED: &str =
    "GitNotify couldn't send you a private message just now. Try again in a minute.";
/// commands.ts:127.
pub const START_CONNECT: &str = "You're all set. Go back to your group and run /connect again.";
/// commands.ts:144.
pub const LINK_BLOCKED: &str = "GitNotify can only send you the sign-in link privately. Open a chat with GitNotify and press Start, then run /link here again.";
/// commands.ts:146.
pub const START_LINK: &str = "You're all set. Go back to your group and run /link again.";
/// commands.ts:147.
pub const START_NOTIFY: &str = "You're all set. Go back to your group and run /notify dm again.";
/// webhook.ts:204.
pub const START_DIGEST: &str = "You're all set. Go back to your group and run /digest again.";
/// commands.ts:148.
pub const NOTIFY_ASK: &str =
    "Pick how GitNotify reaches you in this group: /notify mention, /notify dm or /notify off.";
/// commands.ts:150.
pub const NOT_LINKED: &str = "You aren't linked in this group yet. Run /link first.";
/// commands.ts:154.
pub const DONE_DM: &str = "Done: GitNotify will <b>message you privately</b> about your reviews and incidents in this group.";
/// commands.ts:156.
pub const DONE_MENTION: &str = "Done: GitNotify will <b>mention you</b> in the repository's topic about your reviews and incidents.";
/// commands.ts:158.
pub const DONE_OFF: &str =
    "Done: GitNotify <b>won't notify you</b> in this group. The cards still update.";
/// commands.ts:159.
pub const NOTIFY_DM_BLOCKED: &str = "GitNotify can't message you privately yet. Open a chat with GitNotify and press Start, then run /notify dm here again.";
/// commands.ts:161.
pub const FORGET_ASK: &str = "<b>Forget you in this group?</b>\nThis removes your GitNotify link here and your notification records. GitNotify won't notify you here until you /link again.";
/// webhook.ts:231 and 298.
pub const SLOW_DOWN: &str = "Slow down a little. Try again in a minute.";
/// webhook.ts:233 and 334.
pub const NOT_CONFIGURED: &str = "GitHub sign-in isn't configured on this GitNotify yet.";
/// The team digest row `/status` reads (webhook.ts:309).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamDigest {
    pub thread_id: Option<i64>,
    pub tz: String,
    pub times: Vec<String>,
}

/// commands.ts:44 the digest summary of `/status`. `email` is the relay's stored status, or `off`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Digests {
    pub team: Option<TeamDigest>,
    pub personal: i64,
    pub email: String,
}

/// commands.ts:18 help: every command with what it does, none marked coming soon.
pub fn help() -> String {
    let descriptions = [
        "sign in to GitHub and connect repositories you administer",
        "a topic per repository, or this group",
        "what GitNotify follows in this group",
        "recreate topics that were deleted",
        "link your GitHub account",
        "choose how you are notified: mention, DM or off",
        "a team digest here, or yours by DM",
        "remove your link and notification records here",
        "this list",
    ];
    let mut lines=vec!["<b>GitNotify</b>".to_owned(),"Live cards for pull requests, CI and deploys, edited in place instead of a stream of messages. GitNotify never reads this group's messages.".into(),String::new()];
    lines.extend(
        super::text::COMMANDS
            .iter()
            .zip(descriptions)
            .map(|(c, d)| format!("/{c}: {d}")),
    );
    lines.join("\n")
}

/// commands.ts:27.
pub fn unknown() -> String {
    format!("That isn't a GitNotify command.\n\n{}", help())
}

/// commands.ts:129 connectDm.
pub fn connect_dm(title: Option<&str>) -> String {
    [format!("<b>Connect GitHub to {}</b>",super::text::html(title.unwrap_or(""),200)),"Sign in to GitHub and choose repositories. Only repositories you administer and GitNotify is installed on are offered.".into(),"The link works once, for 10 minutes, only for you, only for that group.".into()].join("\n")
}

/// commands.ts:137 linkDm.
pub fn link_dm(title: Option<&str>) -> String {
    [format!("<b>Link your GitHub account in {}</b>",super::text::html(title.unwrap_or(""),200)),"Sign in with GitHub so GitNotify knows which pull requests, reviews and incidents are yours in this group.".into(),"The link works once, for 10 minutes, only for you. GitNotify reads your GitHub id and login, nothing else, and revokes the token straight away.".into()].join("\n")
}

/// commands.ts:151 notifyDmConfirm.
pub fn notify_dm_confirm(title: Option<&str>) -> String {
    format!(
        "GitNotify will send you your reviews and incidents from {} here. Run /notify mention in that group to switch back.",
        super::text::html(title.unwrap_or(""), 200)
    )
}

/// commands.ts:37 status: within `MAX_TEXT`, only repositories are left out (`<i>and N more</i>`).
pub fn status(
    group: &Group,
    repos: &[ConnectedRepo],
    routes: &[ChatRoute],
    people: &[Person],
    sender: i64,
    digests: &Digests,
) -> String {
    use super::{names::RouteKind, text::html};
    use crate::core::text::utf16_len;
    let role = if !group.is_forum {
        "Topics are off in this group, so cards will go to the group itself."
    } else if group.bot_status == "administrator" {
        if group.can_manage_topics {
            "GitNotify is an admin here and can manage topics, so /setup can make a topic per repository."
        } else {
            "GitNotify is an admin here but can't manage topics yet. Give it Manage Topics so /setup can make a topic per repository."
        }
    } else if group.bot_status == "unknown" {
        "GitNotify hasn't reported its role here yet. Make it an admin with Manage Topics so /setup can make a topic per repository."
    } else {
        "GitNotify isn't an admin here. Make it an admin with Manage Topics so /setup can make a topic per repository."
    };
    let email = match digests.email.as_str() {
        "active" => "on",
        "pending" => "set up, not tested yet (/digest email &lt;address&gt;)",
        "paused" => "⏸️ paused after failures (test it again with /digest email &lt;address&gt;)",
        "off" => "off (/digest email)",
        other => other,
    };
    let mut head = vec![format!(
        "<b>GitNotify status</b> for {}",
        html(group.title.as_deref().unwrap_or(""), 200)
    )];
    if let Some(at) = group
        .added_at
        .and_then(|at| jiff::Timestamp::from_millisecond(at).ok())
    {
        head.push(format!("Added on {}.", at.strftime("%Y-%m-%d")));
    }
    head.push(role.into());
    let routed: Vec<_> = repos
        .iter()
        .filter(|r| r.routed)
        .map(|r| {
            let pair: Vec<_> = routes
                .iter()
                .filter(|route| route.repo_id == r.repo_id)
                .collect();
            let where_kind = |k| {
                if pair
                    .iter()
                    .find(|route| route.kind == k)
                    .and_then(|route| route.thread_id)
                    .is_some()
                {
                    "in a topic"
                } else {
                    "in this group"
                }
            };
            let mark = if pair.iter().any(|r| r.needs_repair) {
                " ⚠️ needs /repair"
            } else if pair.iter().any(|r| r.paused) {
                " ⏸️ paused (GitHub access suspended)"
            } else {
                ""
            };
            format!(
                "• {}: activity {} · deploys {}{mark}",
                html(&r.full_name, 200),
                where_kind(RouteKind::Activity),
                where_kind(RouteKind::Deploys)
            )
        })
        .collect();
    let connected: Vec<_> = repos
        .iter()
        .filter(|r| !r.routed)
        .map(|r| format!("• {}", html(&r.full_name, 200)))
        .collect();
    if routed.is_empty() {
        head.push("<b>Follows nothing yet.</b> Run /connect, then /setup.".into());
    }
    let me = people.iter().find(|p| p.telegram_user_id == sender);
    let tail = [
        String::new(),
        format!(
            "<b>People linked:</b> {} {}",
            people.len(),
            me.map(|p| format!(
                "(including you, as {}, notified by {})",
                html(&p.github_login, 200),
                if p.notify == super::people::Notify::Dm {
                    "DM"
                } else {
                    p.notify.as_str()
                }
            ))
            .unwrap_or_else(|| "(you aren't linked: /link)".into())
        ),
        format!(
            "<b>Digests:</b> {} · {} personal · email {email}",
            digests
                .team
                .as_ref()
                .map(|t| format!(
                    "team digest in {} at {} ({})",
                    if t.thread_id.is_some() {
                        "a topic"
                    } else {
                        "this group"
                    },
                    t.times.join(", "),
                    html(&t.tz, 200)
                ))
                .unwrap_or_else(|| "no team digest (/digest team)".into()),
            digests.personal
        ),
    ];
    let total = routed.len() + connected.len();
    let mut shown = total;
    loop {
        let mut lines = head.clone();
        lines.extend(routed.iter().take(shown).cloned());
        if shown > routed.len() {
            lines.push(String::new());
            lines.push("<b>Connected, not set up yet</b> (run /setup)".into());
            lines.extend(connected.iter().take(shown - routed.len()).cloned());
        }
        if shown < total {
            lines.push(format!("<i>and {} more</i>", total - shown));
        }
        lines.extend(tail.iter().cloned());
        let text = lines.join("\n");
        if utf16_len(&text) <= super::cards::MAX_TEXT || shown == 0 {
            return text;
        }
        shown -= 1;
    }
}
