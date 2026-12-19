use std::{io, net::Ipv4Addr, time::Duration};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

use crate::config::GameSettings;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_RESPONSE: usize = 256 * 1024;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub struct Statistics {
    pub build: String,
    pub server_name: String,
    pub owner_name: Option<String>,
    #[serde(rename(deserialize = "serverURL"))]
    pub server_url: Option<String>,
    pub save_game_name: Option<String>,
    pub max_in_game_players: Option<u32>,
    pub players_in_game: Option<usize>,
    pub players_known_to_game: Option<usize>,
    pub player_activity_timeout: Option<u32>,
    pub seconds_in_game: Option<u64>,
    #[serde(rename(deserialize = "averageFPS"))]
    pub average_fps: Option<f64>,
    pub has_server_password: Option<bool>,
    pub is_enforcing_whitelist: Option<bool>,
    pub creative_mode: Option<bool>,
    pub is_achievement_progression_disabled: Option<bool>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all(deserialize = "camelCase"))]
pub struct KnownPlayer {
    pub player_guid: String,
    pub player_name: String,
    pub player_category: Option<String>,
    pub in_game: bool,
    pub index: Option<i32>,
}

#[derive(Clone, Serialize, PartialEq)]
pub struct Player {
    pub id: String,
    pub name: String,
    pub category: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
pub struct Save {
    pub name: String,
    pub date: String,
    #[serde(rename(deserialize = "bHasBeenFlaggedAsCreativeModeSave"))]
    pub creative_mode: Option<bool>,
    #[serde(rename(deserialize = "bHasBeenFlaggedAsGlitchwalkersSave"))]
    pub glitchwalkers_save: Option<bool>,
    #[serde(rename(deserialize = "bHasBeenFlaggedAsMegatechSave"))]
    pub megatech_save: Option<bool>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all(deserialize = "camelCase"))]
pub struct Saves {
    pub active_save_name: Option<String>,
    pub game_list: Vec<Save>,
}

pub struct Rcon {
    stream: TcpStream,
    pending: Vec<u8>,
}

impl Rcon {
    pub async fn connect(settings: &GameSettings) -> io::Result<Self> {
        timeout(REQUEST_TIMEOUT, async {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, settings.rcon_port)).await?;
            stream
                .write_all(format!("{}\n", settings.rcon_password).as_bytes())
                .await?;
            Ok(Self {
                stream,
                pending: Vec::new(),
            })
        })
        .await?
    }

    pub async fn statistics(&mut self) -> io::Result<Statistics> {
        let stats: Statistics = self.query(b"DSServerStatistics\n").await?;
        if stats.build.trim().is_empty() || stats.server_name.trim().is_empty() {
            return Err(invalid_response());
        }
        Ok(stats)
    }

    pub async fn known_players(&mut self) -> io::Result<Vec<KnownPlayer>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct PlayerList {
            player_info: Vec<KnownPlayer>,
        }

        let reply: PlayerList = self.query(b"DSListPlayers\n").await?;
        Ok(reply.player_info)
    }

    pub async fn saves(&mut self) -> io::Result<Saves> {
        self.query(b"DSListGames\n").await
    }

    pub async fn write_command(&mut self, command: &str) -> io::Result<()> {
        timeout(
            REQUEST_TIMEOUT,
            self.stream.write_all(format!("{command}\n").as_bytes()),
        )
        .await?
    }

    pub async fn action_reply(&mut self) -> io::Result<bool> {
        #[derive(Deserialize)]
        struct Reply {
            status: bool,
        }
        let reply: Reply = timeout(REQUEST_TIMEOUT, self.read_json()).await??;
        Ok(reply.status)
    }

    async fn query<T: DeserializeOwned>(&mut self, command: &[u8]) -> io::Result<T> {
        timeout(REQUEST_TIMEOUT, async {
            self.stream.write_all(command).await?;
            self.read_json().await
        })
        .await?
    }

    async fn read_json<T: DeserializeOwned>(&mut self) -> io::Result<T> {
        let mut chunk = [0; 4096];
        loop {
            if let Some(value) = take_json(&mut self.pending)? {
                return Ok(value);
            }
            let count = self.stream.read(&mut chunk).await?;
            if count == 0 || self.pending.len() + count > MAX_RESPONSE {
                return Err(invalid_response());
            }
            self.pending.extend_from_slice(&chunk[..count]);
        }
    }
}

pub fn online_players(known: &[KnownPlayer]) -> Vec<Player> {
    let mut players: Vec<_> = known
        .iter()
        .filter(|player| player.in_game)
        .map(|player| Player {
            id: player.player_guid.clone(),
            name: player.player_name.clone(),
            category: player.player_category.clone(),
        })
        .collect();
    players.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    players
}

fn take_json<T: DeserializeOwned>(pending: &mut Vec<u8>) -> io::Result<Option<T>> {
    // Astro RCON returns JSON on a byte stream. A short TCP read does not end a reply.
    let mut values = serde_json::Deserializer::from_slice(pending).into_iter();
    match values.next() {
        None => Ok(None),
        Some(Err(error)) if error.is_eof() => Ok(None),
        Some(Err(_)) => Err(invalid_response()),
        Some(Ok(value)) => {
            let consumed = values.byte_offset();
            pending.drain(..consumed);
            Ok(Some(value))
        }
    }
}

fn invalid_response() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid RCON response")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fragmented_and_consecutive_json_replies() {
        let mut pending = br#" {"name":"a}"#.to_vec();
        assert!(
            take_json::<serde_json::Value>(&mut pending)
                .unwrap()
                .is_none()
        );
        pending.extend_from_slice(b"\"}\n{\"next\":true}");
        assert_eq!(
            take_json::<serde_json::Value>(&mut pending)
                .unwrap()
                .unwrap()["name"],
            "a}"
        );
        assert_eq!(
            take_json::<serde_json::Value>(&mut pending)
                .unwrap()
                .unwrap()["next"],
            true
        );
    }

    #[test]
    fn rejects_non_json_without_echoing_the_response() {
        let mut pending = b"invalid password".to_vec();
        assert_eq!(
            take_json::<Statistics>(&mut pending)
                .err()
                .unwrap()
                .to_string(),
            "invalid RCON response"
        );
    }

    #[test]
    fn maps_save_flags_from_the_dedicated_server_response() {
        let reply: Saves = serde_json::from_str(
            r#"{"activeSaveName":"SAVE_1","gameList":[
                {"name":"SAVE_1","date":"2026.12.19-06.12.18",
                 "bHasBeenFlaggedAsCreativeModeSave":false,
                 "bHasBeenFlaggedAsGlitchwalkersSave":true,
                 "bHasBeenFlaggedAsMegatechSave":false},
                {"name":"older","date":"2026.12.18-06.12.18"}
            ]}"#,
        )
        .unwrap();
        let public = serde_json::to_value(reply).unwrap();
        assert_eq!(public["game_list"][0]["creative_mode"], false);
        assert_eq!(public["game_list"][0]["glitchwalkers_save"], true);
        assert_eq!(public["game_list"][0]["megatech_save"], false);
        assert_eq!(
            public["game_list"][1]["megatech_save"],
            serde_json::Value::Null
        );
    }
}
