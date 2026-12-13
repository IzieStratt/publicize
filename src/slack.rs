use anyhow::{anyhow, Result};
use serde_json::Value;
use tracing::{info, warn};

use crate::config::Config;

#[derive(Clone)]
pub struct Slack {
    http: reqwest::Client,
    cfg: Config,
}

impl Slack {
    pub fn new(cfg: Config) -> Self {
        Self {
            http: reqwest::Client::new(),
            cfg,
        }
    }

    pub fn cfg(&self) -> &Config {
        &self.cfg
    }

    pub async fn open_socket(&self) -> Result<String> {
        let resp: Value = self
            .http
            .post("https://slack.com/api/apps.connections.open")
            .bearer_auth(&self.cfg.app_token)
            .send()
            .await?
            .json()
            .await?;
        if resp["ok"].as_bool() != Some(true) {
            return Err(anyhow!("apps.connections.open failed: {resp}"));
        }
        resp["url"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("no url in apps.connections.open response"))
    }

    /// Calls a Web API method as the admin user, with their OAuth user token (xoxp).
    async fn admin_post(&self, method: &str, params: &[(&str, &str)]) -> Result<Value> {
        let resp: Value = self
            .http
            .post(format!("https://slack.com/api/{method}"))
            .bearer_auth(&self.cfg.admin_token)
            .form(params)
            .send()
            .await?
            .json()
            .await?;
        if resp["ok"].as_bool() != Some(true) {
            let err = resp["error"].as_str().unwrap_or("unknown");
            return Err(anyhow!("{method} failed: {err}"));
        }
        Ok(resp)
    }

    pub async fn convert_to_public(&self, channel_id: &str) -> Result<()> {
        self.admin_post(
            "admin.conversations.convertToPublic",
            &[("channel_id", channel_id)],
        )
        .await?;
        Ok(())
    }

    pub async fn channel_managers(&self, channel_id: &str) -> Result<Vec<String>> {
        // Built-in "Channel Manager" role ID, as returned by
        // admin.roles.entity.listAssignments (not in Slack's public docs).
        const CHANNEL_MANAGER_ROLE: &str = "Rl0A";
        let resp = self
            .admin_post(
                "admin.roles.entity.listAssignments",
                &[("entity_id", channel_id), ("role_id", CHANNEL_MANAGER_ROLE)],
            )
            .await?;
        let users = resp["role_assignments"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|a| a["role_id"].as_str() == Some(CHANNEL_MANAGER_ROLE))
            .filter_map(|a| a["users"].as_array())
            .flatten()
            .filter_map(|u| u.as_str().map(str::to_owned))
            .collect();
        Ok(users)
    }

    /// Asks nemo's `/api/v1/channels/{channel}/managers/{user}`. `None` when nemo isn't
    /// configured, the member hasn't opted in, or the call fails.
    pub async fn nemo_is_manager(&self, channel_id: &str, user_id: &str) -> Option<bool> {
        let (url, key) = (self.cfg.nemo_url.as_ref()?, self.cfg.nemo_key.as_ref()?);
        let resp = self
            .http
            .get(format!("{url}/api/v1/channels/{channel_id}/managers/{user_id}"))
            .bearer_auth(key)
            .send()
            .await
            .and_then(|r| r.error_for_status());
        let body: Value = match resp {
            Ok(r) => r.json().await.ok()?,
            Err(e) => {
                warn!("nemo manager check failed for {channel_id}: {e}");
                return None;
            }
        };
        body["is_manager"].as_bool()
    }

    pub async fn is_admin(&self, user_id: &str) -> Result<bool> {
        let resp = self.admin_post("users.info", &[("user", user_id)]).await?;
        let u = &resp["user"];
        Ok(u["is_admin"].as_bool().unwrap_or(false)
            || u["is_owner"].as_bool().unwrap_or(false)
            || u["is_primary_owner"].as_bool().unwrap_or(false))
    }

    /// Returns `(is_private, creator)`. With a user token, `conversations.info`
    /// only sees private channels the admin is in, so for other channels we
    /// ask admin search, and if that fails too we assume private.
    pub async fn channel_info(&self, channel_id: &str) -> (bool, Option<String>) {
        match self
            .admin_post("conversations.info", &[("channel", channel_id)])
            .await
        {
            Ok(resp) => {
                let c = &resp["channel"];
                (
                    c["is_private"].as_bool() != Some(false),
                    c["creator"].as_str().map(str::to_owned),
                )
            }
            Err(e) => {
                warn!("{e:#}; falling back to admin.conversations.search");
                self.search_channel(channel_id).await.unwrap_or_else(|e| {
                    warn!("{e:#}; assuming {channel_id} is private");
                    (true, None)
                })
            }
        }
    }

    /// Admin search sees every channel in the org, member or not.
    async fn search_channel(&self, channel_id: &str) -> Result<(bool, Option<String>)> {
        let resp = self
            .admin_post(
                "admin.conversations.search",
                &[("query", channel_id), ("limit", "10")],
            )
            .await?;
        let c = resp["conversations"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|c| c["id"].as_str() == Some(channel_id))
            .ok_or_else(|| anyhow!("{channel_id} not in admin.conversations.search"))?;
        Ok((
            c["is_private"].as_bool() != Some(false),
            c["creator_id"].as_str().map(str::to_owned),
        ))
    }

    /// User ID of the admin whose token we hold.
    pub async fn self_user_id(&self) -> Result<String> {
        let resp = self.admin_post("auth.test", &[]).await?;
        resp["user_id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("no user_id in auth.test response"))
    }

    pub async fn usergroup_members(&self, group_id: &str) -> Result<Vec<String>> {
        let resp = self
            .admin_post("usergroups.users.list", &[("usergroup", group_id)])
            .await?;
        Ok(resp["users"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|u| u.as_str().map(str::to_owned))
            .collect())
    }

    /// Ephemeral message from the admin user, seen only by `user_id`.
    pub async fn post_ephemeral(&self, channel_id: &str, user_id: &str, text: &str) -> Result<()> {
        self.admin_post(
            "chat.postEphemeral",
            &[("channel", channel_id), ("user", user_id), ("text", text)],
        )
        .await?;
        Ok(())
    }

    pub async fn leave(&self, channel_id: &str) -> Result<()> {
        self.admin_post("conversations.leave", &[("channel", channel_id)])
            .await?;
        Ok(())
    }

    pub async fn respond(&self, response_url: &str, text: &str) -> Result<()> {
        let resp = self
            .http
            .post(response_url)
            .json(&serde_json::json!({
                "response_type": "ephemeral",
                "text": text,
            }))
            .send()
            .await?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(anyhow!("response_url reply failed: {status} {body}"));
        }
        info!("ephemeral reply -> {status} {body}");
        Ok(())
    }
}
