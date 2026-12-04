//! Cards and notifications delivered to the linked people in each following server.
use std::collections::HashSet;
use std::sync::Arc;

use super::client::{Discord, DiscordError};
use super::message::{AllowedMentions, Component, DiscordMessage, TextDisplay};
use super::render::{RenderOptions, render_intent, render_pr, render_run};
use super::store::{Notify, RouteKind, SavedMessage};
use super::{send, store};
use crate::core::store::{EntityState, load_entity};
use crate::core::types::{Intent, Person, RepoRef};
use crate::runtime::SendResult;
use crate::runtime::actor::{CardTarget, DeliverCard, DeliverError};
use crate::runtime::queue::combine;

pub fn render_options(discord: &Discord, people: Vec<String>) -> RenderOptions {
    RenderOptions {
        interactive: discord.config.interactive,
        people,
    }
}

pub async fn deliver_to_guild(
    discord: &Discord,
    guild_id: &str,
    entity: &str,
    repo_id: i64,
) -> Result<SendResult, DiscordError> {
    let Some(loaded) = load_entity(&discord.db, entity).await? else {
        return Ok(SendResult::Sent { status: 0 });
    };
    let kind = match &loaded.state {
        EntityState::Pr(_) => RouteKind::Activity,
        EntityState::Run(_) => RouteKind::Deploys,
    };
    let routes = store::routes_for_repo(&discord.db, repo_id).await?;
    let mut results = Vec::new();
    for route in routes
        .into_iter()
        .filter(|r| r.guild_id == guild_id && r.kind == kind)
    {
        let people = store::people_in(&discord.db, guild_id)
            .await?
            .into_iter()
            .map(|p| p.github_login)
            .collect();
        let body = match &loaded.state {
            EntityState::Pr(state) => Some(render_pr(state)),
            EntityState::Run(state) => render_run(state, &render_options(discord, people)),
        };
        let key = discord.config.master_key.as_deref();
        let Some(body) = body else {
            let shown = store::message_for(&discord.db, entity, &route.channel_id).await?;
            if let Some(id) = &shown
                && let Some(url) =
                    store::webhook_url(&discord.db, key, guild_id, &route.channel_id).await?
            {
                send::delete_webhook_message(&discord.http, &url, id).await?;
                store::forget_message(&discord.db, entity, &route.channel_id).await?;
            }
            tracing::info!(
                msg = "card",
                entity,
                guild = guild_id,
                outcome = if shown.is_some() {
                    "hidden-removed"
                } else {
                    "hidden"
                }
            );
            continue;
        };
        let Some(url) = store::webhook_url(&discord.db, key, guild_id, &route.channel_id).await?
        else {
            tracing::warn!(
                msg = "card",
                entity,
                guild = guild_id,
                outcome = "dropped",
                reason = "no-webhook"
            );
            results.push(SendResult::Drop {
                status: 0,
                reason: "no-webhook".into(),
            });
            continue;
        };
        let existing = store::message_for(&discord.db, entity, &route.channel_id).await?;
        let mut result = None;
        let mut action = "post";
        if let Some(id) = existing {
            action = "edit";
            let edited = send::edit_webhook_message(&discord.http, &url, &id, &body).await?;
            if matches!(edited, SendResult::Sent { .. }) {
                store::save_message(
                    &discord.db,
                    &SavedMessage {
                        entity: entity.into(),
                        channel_id: route.channel_id.clone(),
                        guild_id: guild_id.into(),
                        message_id: id,
                    },
                    discord.clock.now_ms(),
                )
                .await?;
            }
            if matches!(&edited, SendResult::Drop { reason, .. } if reason == "unknown-message") {
                store::forget_message(&discord.db, entity, &route.channel_id).await?;
                action = "post";
            } else {
                result = Some(edited);
            }
        }
        let result = match result {
            Some(result) => result,
            None => {
                let posted = send::post_webhook(&discord.http, &url, &body).await?;
                if let Some(id) = posted.message_id {
                    store::save_message(
                        &discord.db,
                        &SavedMessage {
                            entity: entity.into(),
                            channel_id: route.channel_id.clone(),
                            guild_id: guild_id.into(),
                            message_id: id,
                        },
                        discord.clock.now_ms(),
                    )
                    .await?;
                }
                posted.result
            }
        };
        if matches!(&result, SendResult::Drop { reason, .. } if reason == "unknown-webhook") {
            store::pause_for_repair(&discord.db, guild_id, &route.channel_id).await?;
        }
        let (outcome, status) = outcome(&result);
        tracing::info!(
            msg = "card",
            entity,
            guild = guild_id,
            action,
            outcome,
            status
        );
        results.push(result);
    }
    Ok(combine(&results))
}

pub fn deliverer(discord: Discord) -> DeliverCard {
    Arc::new(move |target: CardTarget| {
        let discord = discord.clone();
        Box::pin(async move {
            deliver_to_guild(&discord, &target.space, &target.entity, target.repo_id)
                .await
                .map_err(|_| DeliverError)
        })
    })
}

pub async fn deliver_intent(
    discord: &Discord,
    intent: &Intent,
) -> Result<SendResult, DiscordError> {
    let routes = store::routes_for_repo(&discord.db, intent_repo(intent).id).await?;
    let mut seen = HashSet::new();
    let guilds: Vec<_> = routes
        .iter()
        .map(|r| &r.guild_id)
        .filter(|g| seen.insert(*g))
        .collect();
    let mut dmd = HashSet::new();
    let mut results = Vec::new();
    let kind = intent_kind(intent);
    for guild in guilds {
        let Some(person) = store::person_in_guild(&discord.db, guild, intent_to(intent)).await?
        else {
            continue;
        };
        if person.notify == Notify::Off {
            continue;
        }
        let user = &person.discord_user_id;
        let target = match person.notify {
            Notify::Dm => {
                if !dmd.insert(user.clone()) {
                    continue;
                }
                format!("dm:{user}")
            }
            _ => format!("mention:{guild}:{user}"),
        };
        let how = person.notify.as_str();
        if store::already_sent(&discord.db, intent_key(intent), &target).await? {
            tracing::info!(
                msg = "intent",
                intent = kind,
                guild,
                how,
                outcome = "already-sent"
            );
            continue;
        }
        let people = store::people_in(&discord.db, guild)
            .await?
            .into_iter()
            .map(|p| p.github_login)
            .collect();
        let body = render_intent(intent, &render_options(discord, people));
        let result = if person.notify == Notify::Dm {
            send::send_dm(
                &discord.http,
                &discord.config.api_base,
                discord.config.bot_token.as_deref(),
                user,
                &body,
            )
            .await?
        } else {
            let route_kind = if kind.starts_with("review") {
                RouteKind::Activity
            } else {
                RouteKind::Deploys
            };
            let route = routes
                .iter()
                .find(|r| &r.guild_id == guild && r.kind == route_kind)
                .or_else(|| routes.iter().find(|r| &r.guild_id == guild));
            let url = match route {
                Some(route) => {
                    store::webhook_url(
                        &discord.db,
                        discord.config.master_key.as_deref(),
                        guild,
                        &route.channel_id,
                    )
                    .await?
                }
                None => None,
            };
            match url {
                Some(url) => {
                    send::post_webhook(&discord.http, &url, &mention(&body, user))
                        .await?
                        .result
                }
                None => SendResult::Drop {
                    status: 0,
                    reason: "no-webhook".into(),
                },
            }
        };
        if matches!(result, SendResult::Sent { .. }) {
            store::record_send(
                &discord.db,
                intent_key(intent),
                &target,
                discord.clock.now_ms(),
            )
            .await?;
        }
        let (outcome, status) = outcome(&result);
        tracing::info!(msg = "intent", intent = kind, guild, how, outcome, status);
        results.push(result);
    }
    Ok(combine(&results))
}

pub fn mention(body: &DiscordMessage, discord_user_id: &str) -> DiscordMessage {
    let mut body = body.clone();
    body.allowed_mentions = AllowedMentions {
        parse: vec![],
        users: Some(vec![discord_user_id.into()]),
    };
    body.components[0].components.insert(
        0,
        Component::Text(TextDisplay {
            kind: 10,
            content: format!("<@{discord_user_id}>"),
        }),
    );
    body
}

fn intent_key(intent: &Intent) -> &str {
    match intent {
        Intent::ReviewRequested { key, .. }
        | Intent::ReviewResult { key, .. }
        | Intent::IncidentOpened { key, .. }
        | Intent::IncidentHanded { key, .. }
        | Intent::IncidentResolved { key, .. } => key,
    }
}

fn intent_to(intent: &Intent) -> &Person {
    match intent {
        Intent::ReviewRequested { to, .. }
        | Intent::ReviewResult { to, .. }
        | Intent::IncidentOpened { to, .. }
        | Intent::IncidentHanded { to, .. }
        | Intent::IncidentResolved { to, .. } => to,
    }
}

fn intent_repo(intent: &Intent) -> &RepoRef {
    match intent {
        Intent::ReviewRequested { repo, .. }
        | Intent::ReviewResult { repo, .. }
        | Intent::IncidentOpened { repo, .. }
        | Intent::IncidentHanded { repo, .. }
        | Intent::IncidentResolved { repo, .. } => repo,
    }
}

fn intent_kind(intent: &Intent) -> &'static str {
    match intent {
        Intent::ReviewRequested { .. } => "review_requested",
        Intent::ReviewResult { .. } => "review_result",
        Intent::IncidentOpened { .. } => "incident_opened",
        Intent::IncidentHanded { .. } => "incident_handed",
        Intent::IncidentResolved { .. } => "incident_resolved",
    }
}

fn outcome(result: &SendResult) -> (&'static str, u16) {
    match result {
        SendResult::Sent { status } => ("sent", *status),
        SendResult::Retry { status, .. } => ("retry", *status),
        SendResult::Drop { status, .. } => ("drop", *status),
    }
}
