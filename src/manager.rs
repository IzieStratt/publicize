use anyhow::Result;

use crate::slack::Slack;

pub async fn is_channel_manager(
    slack: &Slack,
    user_id: &str,
    channel_id: &str,
    creator: Option<&str>,
) -> Result<bool> {
    if slack.is_admin(user_id).await? {
        return Ok(true);
    }

    if slack.nemo_is_manager(channel_id, user_id).await == Some(true) {
        return Ok(true);
    }

    let managers = slack.channel_managers(channel_id).await?;
    if !managers.is_empty() {
        return Ok(managers.iter().any(|m| m == user_id));
    }

    Ok(creator == Some(user_id))
}

/// Fire Department members can publicize any channel (join path only).
pub async fn is_fire_dept(slack: &Slack, user_id: &str) -> bool {
    let Some(group) = slack.cfg().fire_dept_group.as_deref() else {
        return false;
    };
    match slack.usergroup_members(group).await {
        Ok(members) => members.iter().any(|m| m == user_id),
        Err(e) => {
            tracing::warn!("fire dept lookup failed: {e:#}");
            false
        }
    }
}
