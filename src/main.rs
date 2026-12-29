mod config;
mod manager;
mod slack;

use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio_tungstenite::tungstenite::Message;
use tracing::{error, info, warn};

use config::Config;
use slack::Slack;

const REFUSE_TEXT: &str =
    ":bleh: sorry it doesnt appear you're an admin, the cm, or the creator";
const ERROR_TEXT: &str = "something broke on my end, try again in a bit";

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "publicize=info".into()),
        )
        .init();

    let cfg = Config::from_env()?;
    let slack = Slack::new(cfg);

    // `publicize check <channel_id> <user_id>`: dry run of the permission
    // checks against the real API, without converting anything.
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("check") {
        let (Some(channel), Some(user)) = (args.get(2), args.get(3)) else {
            anyhow::bail!("usage: publicize check <channel_id> <user_id>");
        };
        let (is_private, creator) = slack.channel_info(channel).await;
        let allowed = manager::is_channel_manager(&slack, user, channel, creator.as_deref()).await?;
        println!("private={is_private} creator={creator:?} allowed={allowed}");
        return Ok(());
    }

    // The admin user whose token we hold. Adding it to a private channel is
    // the other way to publicize (see `handle_join`).
    let self_id = slack.self_user_id().await?;
    info!("running as {self_id}");

    loop {
        if let Err(e) = run_once(&slack, &self_id).await {
            error!("socket session ended: {e:#}");
        }
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        info!("reconnecting");
    }
}

async fn run_once(slack: &Slack, self_id: &str) -> Result<()> {
    let ws_url = slack.open_socket().await?;
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await?;
    info!("socket mode connected");

    while let Some(msg) = ws.next().await {
        let msg = msg?;
        let Message::Text(txt) = msg else { continue };
        let env: Value = serde_json::from_str(&txt)?;

        match env["type"].as_str() {
            Some("hello") => info!("hello from slack"),
            Some("disconnect") => {
                warn!("slack asked us to disconnect");
                break;
            }
            Some("slash_commands") => {
                if let Some(envelope_id) = env["envelope_id"].as_str() {
                    let ack = serde_json::json!({ "envelope_id": envelope_id });
                    ws.send(Message::Text(ack.to_string())).await?;
                }
                let slack = slack.clone();
                let payload = env["payload"].clone();
                tokio::spawn(async move {
                    let response_url = payload["response_url"].as_str().unwrap_or_default().to_owned();
                    if let Err(e) = handle_slash(&slack, payload).await {
                        error!("slash handler error: {e:#}");
                        if !response_url.is_empty() {
                            let _ = slack.respond(&response_url, ERROR_TEXT).await;
                        }
                    }
                });
            }
            Some("events_api") => {
                if let Some(envelope_id) = env["envelope_id"].as_str() {
                    let ack = serde_json::json!({ "envelope_id": envelope_id });
                    ws.send(Message::Text(ack.to_string())).await?;
                }
                let event = &env["payload"]["event"];
                if event["type"].as_str() != Some("member_joined_channel")
                    || event["user"].as_str() != Some(self_id)
                {
                    continue;
                }
                let slack = slack.clone();
                let event = event.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle_join(&slack, event).await {
                        error!("join handler error: {e:#}");
                    }
                });
            }
            other => info!("ignoring envelope type {other:?}"),
        }
    }
    Ok(())
}

async fn handle_slash(slack: &Slack, payload: Value) -> Result<()> {
    let channel_id = payload["channel_id"].as_str().unwrap_or_default();
    let user_id = payload["user_id"].as_str().unwrap_or_default();
    let response_url = payload["response_url"].as_str().unwrap_or_default();

    if channel_id.is_empty() || response_url.is_empty() {
        warn!("slash payload missing channel_id/response_url");
        return Ok(());
    }

    let (is_private, creator) = slack.channel_info(channel_id).await;
    if !is_private {
        slack
            .respond(response_url, ":neocat: this channel already public")
            .await?;
        return Ok(());
    }

    if !manager::is_channel_manager(slack, user_id, channel_id, creator.as_deref()).await? {
        let text = match &slack.cfg().contact_user {
            Some(u) => format!("{REFUSE_TEXT}, if this seems wrong reach out to <@{u}>"),
            None => REFUSE_TEXT.to_owned(),
        };
        slack.respond(response_url, &text).await?;
        return Ok(());
    }

    match slack.convert_to_public(channel_id).await {
        Ok(()) => {
            slack
                .respond(response_url, ":kitty-wow: meoww ur channel public now :3")
                .await?;
        }
        Err(e) => {
            warn!("convert failed for {channel_id}: {e:#}");
            slack
                .respond(response_url, "Couldn't convert this channel. Try again, or ping an admin.")
                .await?;
        }
    }
    Ok(())
}

/// The admin user was added to a channel: publicize it if whoever added it is
/// allowed to, tell them how it went, then leave.
async fn handle_join(slack: &Slack, event: Value) -> Result<()> {
    let channel_id = event["channel"].as_str().unwrap_or_default();
    if channel_id.is_empty() {
        return Ok(());
    }
    // Blank when nobody invited us (joined by hand, default channel, ...).
    let inviter = event["inviter"].as_str().filter(|i| !i.is_empty());

    let result = publicize_for(slack, channel_id, inviter).await;
    if let (Some(inviter), Ok(text)) = (inviter, &result) {
        if let Err(e) = slack.post_ephemeral(channel_id, inviter, text).await {
            warn!("couldn't tell {inviter} in {channel_id}: {e:#}");
        }
    }
    if let Err(e) = slack.leave(channel_id).await {
        warn!("couldn't leave {channel_id}: {e:#}");
    }
    result.map(|_| ())
}

/// Returns the text to show the inviter.
async fn publicize_for(slack: &Slack, channel_id: &str, inviter: Option<&str>) -> Result<String> {
    let (is_private, creator) = slack.channel_info(channel_id).await;
    if !is_private {
        return Ok(":neocat: this channel already public".to_owned());
    }

    let Some(inviter) = inviter else {
        info!("added to {channel_id} with no inviter, leaving");
        return Ok(String::new());
    };

    // Admins/owners, channel managers, or the creator, same as /publicize.
    if !manager::is_channel_manager(slack, inviter, channel_id, creator.as_deref()).await? {
        return Ok(match &slack.cfg().contact_user {
            Some(u) => format!("{REFUSE_TEXT}, if this seems wrong reach out to <@{u}>"),
            None => REFUSE_TEXT.to_owned(),
        });
    }

    Ok(match slack.convert_to_public(channel_id).await {
        Ok(()) => ":kitty-wow: meoww ur channel public now :3".to_owned(),
        Err(e) => {
            warn!("convert failed for {channel_id}: {e:#}");
            "Couldn't convert this channel. Try again, or ping an admin.".to_owned()
        }
    })
}
