use std::process::ExitCode;

use gitnotify::discord::client::{Discord, DiscordConfig};
use gitnotify::runtime::clock::Clock;
use gitnotify::slack::client::{Slack, SlackConfig};
use gitnotify::telegram::client::{Telegram, TelegramConfig};
use gitnotify::{config::Config, db, server};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> ExitCode {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--version")
    {
        println!("gitnotify {}", gitnotify::VERSION);
        return ExitCode::SUCCESS;
    }
    let config = match Config::from_env() {
        Ok(config) => config,
        Err(_) => {
            eprintln!("invalid BIND address");
            return ExitCode::FAILURE;
        }
    };
    tracing_subscriber::fmt()
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()))
        .with_env_filter(
            EnvFilter::try_from_env("RUST_LOG").unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    let pool = match db::init(&config.database_url).await {
        Ok(pool) => pool,
        Err(error) => {
            tracing::error!(%error, "database setup failed");
            return ExitCode::FAILURE;
        }
    };
    let email = gitnotify::shared::email::Email::new(
        pool.clone(),
        Clock::System,
        gitnotify::shared::email::EmailConfig::from_config(&config),
    );
    let discord = Discord::new(
        pool.clone(),
        Clock::System,
        DiscordConfig::from_config(&config),
    );
    let slack = Slack::new(
        pool.clone(),
        Clock::System,
        SlackConfig::from_config(&config),
    );
    let telegram = Telegram::new(
        pool.clone(),
        Clock::System,
        TelegramConfig::from_config(&config),
    );
    let services = match server::start_with(
        pool.clone(),
        Clock::System,
        gitnotify::telegram::digest::with_digests(
            server::with_telegram(
                gitnotify::slack::digest::with_digests(
                    server::with_slack(
                        gitnotify::discord::digest::with_digests(
                            server::integrations(discord.clone()),
                            discord.clone(),
                            email.clone(),
                        ),
                        slack.clone(),
                    ),
                    slack.clone(),
                    email.clone(),
                ),
                telegram.clone(),
            ),
            telegram.clone(),
            email.clone(),
        ),
    )
    .await
    {
        Ok(services) => services,
        Err(_) => {
            tracing::error!(outcome = "start-failed", "runtime setup failed");
            pool.close().await;
            return ExitCode::FAILURE;
        }
    };
    let state = server::AppState::new(
        pool.clone(),
        Clock::System,
        services.queue.clone(),
        config.github_webhook_secret.clone(),
    )
    .with_access(server::access_hooks(pool.clone(), Clock::System))
    .with_links(gitnotify::shared::connect::Links::from_config(
        &config,
        gitnotify::github::GitHub::default(),
    ))
    .with_discord(
        gitnotify::discord::app::DiscordApp::from_config(&config, discord, services.queue.clone())
            .with_email(email.clone()),
    )
    .with_slack_app(
        gitnotify::slack::app::SlackApp::from_config(&config, slack, services.queue.clone())
            .with_email(email.clone()),
    );
    let state = match gitnotify::telegram::app::TelegramApp::from_config(
        &config,
        telegram,
        services.queue.clone(),
    ) {
        Some(app) => state.with_telegram_app(app.with_email(email.clone())),
        None => state,
    };
    let listener = match tokio::net::TcpListener::bind(config.bind).await {
        Ok(listener) => listener,
        Err(error) => {
            tracing::error!(%error, "cannot listen");
            services.shutdown().await;
            pool.close().await;
            return ExitCode::FAILURE;
        }
    };
    tracing::info!(bind = %config.bind, "listening");
    let result = axum::serve(listener, server::router(state))
        .with_graceful_shutdown(server::shutdown())
        .await;
    services.shutdown().await;
    pool.close().await;
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "server error");
            ExitCode::FAILURE
        }
    }
}
