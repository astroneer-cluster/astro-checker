use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::time;

use crate::{
    config::GameSettings,
    operations::{Job, Operation, ResultState, Store},
    rcon::Rcon,
};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    SaveWorld {
        name: Option<String>,
    },
    CreateWorld {
        name: String,
        #[serde(default)]
        mode: WorldMode,
    },
    LoadWorld {
        name: String,
    },
    KickPlayer {
        player_id: String,
    },
    SetPlayerCategory {
        player_name: String,
        category: Category,
    },
    SetWhitelist {
        enabled: bool,
    },
    ShutdownServer {},
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorldMode {
    #[default]
    Standard,
    Glitchwalkers,
    Megatech,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Unlisted,
    Whitelisted,
    Blacklisted,
    Admin,
    Pending,
    Owner,
}

impl Category {
    fn wire(self) -> &'static str {
        match self {
            Self::Unlisted => "Unlisted",
            Self::Whitelisted => "Whitelisted",
            Self::Blacklisted => "Blacklisted",
            Self::Admin => "Admin",
            Self::Pending => "Pending",
            Self::Owner => "Owner",
        }
    }
}

impl Action {
    pub fn name(&self) -> &'static str {
        match self {
            Self::SaveWorld { .. } => "save_world",
            Self::CreateWorld { .. } => "create_world",
            Self::LoadWorld { .. } => "load_world",
            Self::KickPlayer { .. } => "kick_player",
            Self::SetPlayerCategory { .. } => "set_player_category",
            Self::SetWhitelist { .. } => "set_whitelist",
            Self::ShutdownServer {} => "shutdown_server",
        }
    }

    pub fn command(&self) -> Option<String> {
        let command = match self {
            Self::SaveWorld { name: None } => "DSSaveGame".to_owned(),
            Self::SaveWorld { name: Some(name) } => format!("DSSaveGame {}", argument(name)?),
            Self::CreateWorld { name, mode } => format!(
                "DSNewGame {} {} {}",
                argument(name)?,
                matches!(mode, WorldMode::Glitchwalkers),
                matches!(mode, WorldMode::Megatech)
            ),
            Self::LoadWorld { name } => format!("DSLoadGame {}", argument(name)?),
            Self::KickPlayer { player_id } => {
                if player_id.is_empty()
                    || player_id.len() > 128
                    || !player_id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-')
                {
                    return None;
                }
                format!("DSKickPlayerGuid {player_id}")
            }
            Self::SetPlayerCategory {
                player_name,
                category,
            } => {
                format!(
                    "DSSetPlayerCategoryForPlayerName {} {}",
                    argument(player_name)?,
                    category.wire()
                )
            }
            Self::SetWhitelist { enabled } => format!("DSSetDenyUnlisted {enabled}"),
            Self::ShutdownServer {} => "DSServerShutdown".to_owned(),
        };
        Some(command)
    }

    fn expects_json(&self) -> bool {
        matches!(
            self,
            Self::LoadWorld { .. } | Self::SetPlayerCategory { .. }
        )
    }
}

fn argument(value: &str) -> Option<String> {
    if value.is_empty()
        || value.len() > 128
        || value.trim() != value
        || !value
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.'))
    {
        return None;
    }
    Some(format!("\"{value}\""))
}

pub async fn execute(
    store: &Store,
    settings: &GameSettings,
    job: &mut Job,
    publish: impl Fn(Operation),
) -> (ResultState, Option<&'static str>) {
    let Some(command) = job.action.command() else {
        return (ResultState::Failed, Some("invalid_arguments"));
    };
    let Ok(mut rcon) = Rcon::connect(settings).await else {
        return (ResultState::Failed, Some("rcon_unavailable"));
    };
    // Verify that the console accepts the current password before a write.
    let Ok(stats) = rcon.statistics().await else {
        return (ResultState::Failed, Some("rcon_auth_or_statistics_failed"));
    };

    let mut previous_save = None;
    let mut save_target = None;
    match &job.action {
        Action::SaveWorld { name } => {
            let Ok(saves) = rcon.saves().await else {
                return (ResultState::Failed, Some("save_list_unavailable"));
            };
            save_target = name
                .clone()
                .or(saves.active_save_name.filter(|name| !name.is_empty()))
                .or(stats.save_game_name.filter(|name| !name.is_empty()));
            let Some(target) = save_target.as_ref() else {
                return (ResultState::Failed, Some("no_active_world"));
            };
            previous_save = saves
                .game_list
                .into_iter()
                .find(|save| save.name == *target);
        }
        Action::CreateWorld { name, .. } | Action::LoadWorld { name } => {
            let Ok(saves) = rcon.saves().await else {
                return (ResultState::Failed, Some("save_list_unavailable"));
            };
            let exists = saves.game_list.iter().any(|save| save.name == *name);
            if matches!(job.action, Action::CreateWorld { .. })
                && (exists || saves.active_save_name.as_ref() == Some(name))
            {
                return (ResultState::Failed, Some("save_already_exists"));
            }
            if matches!(job.action, Action::LoadWorld { .. }) {
                if saves.active_save_name.as_ref() == Some(name) {
                    return (ResultState::Succeeded, Some("already_active"));
                }
                if !exists {
                    return (ResultState::Failed, Some("save_not_found"));
                }
            }
        }
        Action::KickPlayer { player_id } => {
            let Ok(players) = rcon.known_players().await else {
                return (ResultState::Failed, Some("player_list_unavailable"));
            };
            if !players
                .iter()
                .any(|player| player.in_game && player.player_guid == *player_id)
            {
                return (ResultState::Failed, Some("player_not_online"));
            }
        }
        Action::SetWhitelist { enabled } if stats.is_enforcing_whitelist == Some(*enabled) => {
            return (ResultState::Succeeded, Some("already_configured"));
        }
        _ => {}
    }

    if rcon.write_command(&command).await.is_err() {
        return (ResultState::Unknown, Some("command_delivery_uncertain"));
    }
    let Ok(sent) = store.update(&job.operation, ResultState::Sent, None).await else {
        return (ResultState::Unknown, Some("operation_store_unavailable"));
    };
    job.operation = sent;
    publish(job.operation.clone());

    if job.action.expects_json() && matches!(rcon.action_reply().await, Ok(false)) {
        return (ResultState::Failed, Some("rcon_rejected"));
    }
    // Keep the command connection open while the server consumes it, and use
    // separate connections to avoid reading a late command reply as a query reply.
    for _ in 0..8 {
        time::sleep(Duration::from_millis(500)).await;
        let mut rcon = match Rcon::connect(settings).await {
            Ok(rcon) => rcon,
            Err(error)
                if matches!(job.action, Action::ShutdownServer {})
                    && error.kind() == std::io::ErrorKind::ConnectionRefused =>
            {
                return (ResultState::Succeeded, Some("rcon_stopped"));
            }
            Err(_) => continue,
        };
        let confirmed = match &job.action {
            Action::SaveWorld { .. } => rcon.saves().await.is_ok_and(|saves| {
                saves.game_list.iter().any(|save| {
                    Some(&save.name) == save_target.as_ref()
                        && previous_save
                            .as_ref()
                            .is_none_or(|before| save.date != before.date)
                })
            }),
            Action::CreateWorld { name, .. } | Action::LoadWorld { name } => rcon
                .saves()
                .await
                .is_ok_and(|saves| saves.active_save_name.as_ref() == Some(name)),
            Action::KickPlayer { player_id } => rcon.known_players().await.is_ok_and(|players| {
                !players
                    .iter()
                    .any(|player| player.in_game && player.player_guid == *player_id)
            }),
            Action::SetPlayerCategory {
                player_name,
                category,
            } => rcon.known_players().await.is_ok_and(|players| {
                players.iter().any(|player| {
                    player.player_name.eq_ignore_ascii_case(player_name)
                        && player.player_category.as_deref() == Some(category.wire())
                })
            }),
            Action::SetWhitelist { enabled } => rcon
                .statistics()
                .await
                .is_ok_and(|stats| stats.is_enforcing_whitelist == Some(*enabled)),
            Action::ShutdownServer {} => false,
        };
        if confirmed && previous_save.is_some() && matches!(job.action, Action::SaveWorld { .. }) {
            return (ResultState::Unknown, Some("save_could_be_automatic"));
        }
        if confirmed {
            return (ResultState::Succeeded, Some("state_observed"));
        }
    }
    (ResultState::Unknown, Some("result_not_confirmed"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_wire_arguments_and_encodes_world_mode() {
        assert!(serde_json::from_str::<Action>(r#"{"type":"shutdown_server"}"#).is_ok());
        assert!(
            serde_json::from_str::<Action>(r#"{"type":"shutdown_server","command":"unknown"}"#)
                .is_err()
        );
        let unsafe_name = Action::LoadWorld {
            name: "World\nDSServerShutdown".into(),
        };
        assert!(unsafe_name.command().is_none());
        let world = Action::CreateWorld {
            name: "새 기지".into(),
            mode: WorldMode::Megatech,
        };
        assert_eq!(
            world.command().as_deref(),
            Some("DSNewGame \"새 기지\" false true")
        );
        let category = Action::SetPlayerCategory {
            player_name: "Player A".into(),
            category: Category::Whitelisted,
        };
        assert_eq!(
            category.command().as_deref(),
            Some("DSSetPlayerCategoryForPlayerName \"Player A\" Whitelisted")
        );
    }
}
