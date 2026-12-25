use std::{
    env, io,
    path::{Path, PathBuf},
    time::Duration,
};

pub struct Settings {
    pub server_id: String,
    pub config_dir: PathBuf,
    pub socket: PathBuf,
    pub state_dir: PathBuf,
    pub poll_interval: Duration,
    pub startup_grace: Duration,
    pub rcon_port_override: Option<u16>,
    pub game_log: Option<PathBuf>,
}

pub fn socket_path() -> PathBuf {
    env::var_os("CHECKER_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/run/astroneer-checker/checker.sock".into())
}

impl Settings {
    pub fn load() -> io::Result<Self> {
        let server_id =
            env::var("CHECKER_SERVER_ID").map_err(|_| invalid("CHECKER_SERVER_ID is required"))?;
        if server_id.is_empty() {
            return Err(invalid("CHECKER_SERVER_ID is required"));
        }
        let rcon_port_override = match env::var("CHECKER_RCON_PORT") {
            Ok(value) if value.is_empty() => None,
            Ok(value) => Some(port(Some(&value), "CHECKER_RCON_PORT is invalid")?),
            Err(env::VarError::NotPresent) => None,
            Err(_) => return Err(invalid("CHECKER_RCON_PORT is invalid")),
        };
        let socket = socket_path();
        let state_dir = env::var_os("CHECKER_STATE_DIR")
            .map(PathBuf::from)
            .or_else(|| socket.parent().map(Path::to_path_buf))
            .ok_or_else(|| invalid("operation state directory is required"))?;
        Ok(Self {
            server_id,
            config_dir: env::var_os("CHECKER_CONFIG_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| "/config".into()),
            socket,
            state_dir,
            poll_interval: duration("CHECKER_POLL_SECS", 10, 1, 300)?,
            startup_grace: duration("CHECKER_STARTUP_GRACE_SECS", 300, 0, 3600)?,
            rcon_port_override,
            game_log: env::var_os("CHECKER_GAME_LOG")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from),
        })
    }
}

pub struct GameSettings {
    pub udp_port: u16,
    pub rcon_port: u16,
    pub rcon_password: String,
}

impl GameSettings {
    pub async fn load(dir: &Path, rcon_port_override: Option<u16>) -> io::Result<Self> {
        let engine = read_ini(&dir.join("Engine.ini")).await?;
        let server = read_ini(&dir.join("AstroServerSettings.ini")).await?;
        Self::from_ini(&engine, &server, rcon_port_override)
    }

    fn from_ini(engine: &str, server: &str, rcon_port_override: Option<u16>) -> io::Result<Self> {
        let section = "/Script/Astro.AstroServerSettings";
        let password = setting(server, section, "ConsolePassword")
            .filter(|value| !value.is_empty() && !value.chars().any(char::is_control))
            .ok_or_else(|| invalid("ConsolePassword is missing or invalid"))?;
        // The game can remove ConsolePort when it rewrites the INI on startup.
        let rcon_port = match (rcon_port_override, setting(server, section, "ConsolePort")) {
            (Some(port), _) => port,
            (None, Some(value)) => port(Some(value), "ConsolePort is invalid")?,
            (None, None) => 1234,
        };

        Ok(Self {
            udp_port: port(setting(engine, "URL", "Port"), "Port is missing or invalid")?,
            rcon_port,
            rcon_password: password.to_owned(),
        })
    }
}

async fn read_ini(path: &Path) -> io::Result<String> {
    decode_ini(&tokio::fs::read(path).await?)
}

fn decode_ini(bytes: &[u8]) -> io::Result<String> {
    let endian = if bytes.starts_with(&[0xff, 0xfe]) {
        u16::from_le_bytes
    } else if bytes.starts_with(&[0xfe, 0xff]) {
        u16::from_be_bytes
    } else {
        let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
        return String::from_utf8(bytes.to_vec()).map_err(|_| invalid("invalid INI encoding"));
    };
    let chunks = bytes[2..].chunks_exact(2);
    if !chunks.remainder().is_empty() {
        return Err(invalid("incomplete UTF-16 INI file"));
    }
    let units: Vec<_> = chunks.map(|chunk| endian([chunk[0], chunk[1]])).collect();
    String::from_utf16(&units).map_err(|_| invalid("invalid INI encoding"))
}

fn setting<'a>(text: &'a str, section: &str, key: &str) -> Option<&'a str> {
    let mut in_section = false;
    let mut found = None;
    for line in text.lines().map(str::trim) {
        if let Some(header) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            in_section = header.trim().eq_ignore_ascii_case(section);
        } else if in_section
            && !line.starts_with([';', '#'])
            && let Some((name, value)) = line.split_once('=')
            && name.trim().eq_ignore_ascii_case(key)
        {
            let value = value.trim();
            found = Some(
                value
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .unwrap_or(value),
            );
        }
    }
    found
}

fn port(value: Option<&str>, error: &'static str) -> io::Result<u16> {
    value
        .and_then(|value| value.parse().ok())
        .filter(|&port| port != 0)
        .ok_or_else(|| invalid(error))
}

fn duration(name: &'static str, default: u64, min: u64, max: u64) -> io::Result<Duration> {
    let seconds = match env::var(name) {
        Ok(value) => value.parse().ok().filter(|n| (min..=max).contains(n)),
        Err(env::VarError::NotPresent) => Some(default),
        Err(_) => None,
    };
    seconds
        .map(Duration::from_secs)
        .ok_or_else(|| invalid(format!("{name} must be between {min} and {max} seconds")))
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreal_ini_accepts_utf16_and_ignores_other_sections() {
        let text = "[Other]\r\nPort=80\r\n[URL]\r\n;Port=88\r\nPort=8777\r\n";
        let mut bytes = vec![0xff, 0xfe];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(
            setting(&decode_ini(&bytes).unwrap(), "url", "Port"),
            Some("8777")
        );
        assert_eq!(setting("[s]\nKey=\"a=b;!\"", "s", "Key"), Some("a=b;!"));
    }

    #[test]
    fn rewritten_server_ini_uses_default_console_port_unless_overridden() {
        let engine = "[URL]\nPort=8777\n";
        let settings = "[/Script/Astro.AstroServerSettings]\nConsolePassword=test\n";
        assert_eq!(
            GameSettings::from_ini(engine, settings, None)
                .unwrap()
                .rcon_port,
            1234
        );
        assert_eq!(
            GameSettings::from_ini(engine, settings, Some(3210))
                .unwrap()
                .rcon_port,
            3210
        );
    }
}
