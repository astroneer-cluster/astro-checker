use std::{
    io,
    path::Path,
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use serde::Serialize;
use tokio::{sync::watch, time};

use crate::{
    actions,
    config::{GameSettings, Settings},
    operations::{Operation, ResultState, Store},
    rcon::{KnownPlayer, Player, Rcon, Saves, Statistics, online_players},
};

mod fps;
mod save_log;

use fps::{FpsHistory, FpsSummary};

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalState {
    Starting,
    Ready,
    Degraded,
}

#[derive(Clone, Serialize)]
pub struct Local {
    pub state: LocalState,
    pub checked_at: Option<DateTime<Utc>>,
    pub udp_bound: bool,
    pub rcon_responded: bool,
    pub reason: Option<&'static str>,
}

#[derive(Serialize)]
pub struct TimedLocal<'a> {
    #[serde(flatten)]
    local: &'a Local,
    probe_started_at: Option<DateTime<Utc>>,
    sample_age_ms: Option<u128>,
}

#[derive(Clone, Serialize)]
pub struct External {
    state: &'static str,
    checked_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Serialize)]
pub struct World {
    pub name: Option<String>,
    online_players: Option<usize>,
    max_players: Option<u32>,
    creative_mode: Option<bool>,
}

#[derive(Clone, Serialize)]
pub struct Access {
    has_password: Option<bool>,
    whitelist_only: Option<bool>,
}

#[derive(Clone, Serialize)]
pub struct Status {
    pub server_id: String,
    pub local: Local,
    pub external: External,
    pub server_name: Option<String>,
    pub build: Option<String>,
    pub average_fps: Option<f64>,
    fps_history: FpsSummary,
    pub last_saved_at: Option<DateTime<Utc>>,
    pub access: Option<Access>,
    pub world: Option<World>,
}

#[derive(Clone)]
pub struct Snapshot {
    pub status: Status,
    probe_start: Option<ProbeStart>,
    pub statistics: Option<Statistics>,
    pub known_players: Option<Vec<KnownPlayer>>,
    pub players: Option<Vec<Player>>,
    pub saves: Option<Saves>,
    pub operation: Option<Operation>,
}

#[derive(Clone, Copy)]
struct ProbeStart {
    utc: DateTime<Utc>,
    monotonic: Instant,
}

impl Snapshot {
    pub fn timed_local(&self) -> TimedLocal<'_> {
        TimedLocal {
            local: &self.status.local,
            probe_started_at: self.probe_start.map(|start| start.utc),
            sample_age_ms: self
                .probe_start
                .map(|start| start.monotonic.elapsed().as_millis()),
        }
    }

    pub fn starting(server_id: String) -> Self {
        Self {
            status: Status {
                server_id,
                local: Local {
                    state: LocalState::Starting,
                    checked_at: None,
                    udp_bound: false,
                    rcon_responded: false,
                    reason: Some("first_check_pending"),
                },
                external: External {
                    state: "unknown",
                    checked_at: None,
                },
                server_name: None,
                build: None,
                average_fps: None,
                fps_history: FpsSummary::default(),
                last_saved_at: None,
                access: None,
                world: None,
            },
            probe_start: None,
            statistics: None,
            known_players: None,
            players: None,
            saves: None,
            operation: None,
        }
    }
}

#[derive(Default)]
struct Probe {
    udp_bound: bool,
    statistics: Option<Statistics>,
    known_players: Option<Vec<KnownPlayer>>,
    saves: Option<Saves>,
    reason: Option<&'static str>,
}

#[derive(Default)]
struct Readiness {
    ever_ready: bool,
    failures: u32,
}

impl Readiness {
    fn update(&mut self, healthy: bool, elapsed: Duration, startup_grace: Duration) -> LocalState {
        if healthy {
            self.ever_ready = true;
            self.failures = 0;
            return LocalState::Ready;
        }
        self.failures = self.failures.saturating_add(1);
        if !self.ever_ready && elapsed < startup_grace {
            LocalState::Starting
        } else if self.ever_ready && self.failures < 3 {
            LocalState::Ready
        } else {
            LocalState::Degraded
        }
    }
}

pub async fn run(settings: Settings, tx: watch::Sender<Snapshot>, store: Store) {
    tokio::select! {
        _ = tx.closed() => {},
        _ = sample_periodically(&settings, &tx, &store) => {},
        _ = run_actions(&settings, &tx, &store) => {},
        _ = save_log::watch(&settings, &tx) => {},
    }
}

async fn sample_periodically(settings: &Settings, tx: &watch::Sender<Snapshot>, store: &Store) {
    let started = Instant::now();
    let mut readiness = Readiness::default();
    let mut history = FpsHistory::default();
    let mut ticks = time::interval(settings.poll_interval);
    ticks.set_missed_tick_behavior(time::MissedTickBehavior::Skip);

    loop {
        ticks.tick().await;
        update_snapshot(
            tx,
            settings,
            &mut readiness,
            &mut history,
            started.elapsed(),
        )
        .await;
        store.wake();
    }
}

async fn run_actions(settings: &Settings, tx: &watch::Sender<Snapshot>, store: &Store) {
    loop {
        store.notified().await;
        match store.claim(settings.server_id.clone()).await {
            Ok(Some(mut job)) => {
                let local = job.local;
                let publish = |operation| {
                    if local {
                        tx.send_modify(|snapshot| snapshot.operation = Some(operation));
                    }
                };
                publish(job.operation.clone());
                if !job.expired {
                    let (state, reason) =
                        match GameSettings::load(&settings.config_dir, settings.rcon_port_override)
                            .await
                        {
                            Ok(game) => actions::execute(store, &game, &mut job, publish).await,
                            Err(_) => (ResultState::Failed, Some("settings_unavailable")),
                        };
                    // Only retry the conditional write. Repeating the action could
                    // send a second command after an uncertain RCON delivery.
                    let mut delay = Duration::from_millis(100);
                    let recorded = loop {
                        match store.update(&job.operation, state, reason).await {
                            Ok(operation) => break operation,
                            Err(_) => {
                                eprintln!(
                                    "astro-checker: operation result could not be recorded, retrying in {delay:?}"
                                );
                                time::sleep(delay).await;
                                delay = (delay * 2).min(Duration::from_secs(5));
                            }
                        }
                    };
                    publish(recorded);
                }
                store.wake();
            }
            Ok(None) => {}
            Err(_) => eprintln!("astro-checker: pending operation could not be read"),
        }
    }
}

async fn update_snapshot(
    tx: &watch::Sender<Snapshot>,
    settings: &Settings,
    readiness: &mut Readiness,
    history: &mut FpsHistory,
    elapsed: Duration,
) {
    let probe_start = ProbeStart {
        utc: Utc::now(),
        monotonic: Instant::now(),
    };
    let probe = probe(&settings.config_dir, settings.rcon_port_override).await;
    let players = probe.known_players.as_deref().map(online_players);
    let state = readiness.update(
        probe.udp_bound && probe.statistics.is_some(),
        elapsed,
        settings.startup_grace,
    );
    let world = probe.statistics.as_ref().map(|stats| World {
        name: stats.save_game_name.clone(),
        online_players: players.as_ref().map(Vec::len).or(stats.players_in_game),
        max_players: stats.max_in_game_players,
        creative_mode: stats.creative_mode,
    });
    let rcon_responded = probe.statistics.is_some();
    let checked_at = Utc::now();
    let mut snapshot = Snapshot::starting(settings.server_id.clone());
    snapshot.probe_start = Some(probe_start);
    snapshot.status.local = Local {
        state,
        checked_at: Some(checked_at),
        udp_bound: probe.udp_bound,
        rcon_responded,
        reason: probe.reason,
    };
    if let Some(stats) = &probe.statistics {
        snapshot.status.build = Some(stats.build.clone());
        snapshot.status.server_name = Some(stats.server_name.clone());
        snapshot.status.average_fps = stats.average_fps;
        snapshot.status.access = Some(Access {
            has_password: stats.has_server_password,
            whitelist_only: stats.is_enforcing_whitelist,
        });
    }
    snapshot.status.fps_history = history.record(
        Instant::now(),
        checked_at,
        snapshot.status.average_fps,
        world.as_ref().and_then(|world| world.online_players),
    );
    snapshot.status.world = world;
    snapshot.statistics = probe.statistics;
    snapshot.known_players = probe.known_players;
    snapshot.players = players;
    snapshot.saves = probe.saves;
    tx.send_modify(|current| {
        snapshot.operation = current.operation.take();
        snapshot.status.last_saved_at = current.status.last_saved_at;
        *current = snapshot;
    });
}

async fn probe(config_dir: &Path, rcon_port_override: Option<u16>) -> Probe {
    let settings = match GameSettings::load(config_dir, rcon_port_override).await {
        Ok(settings) => settings,
        Err(error) => {
            let reason = match error.kind() {
                io::ErrorKind::NotFound => "settings_missing",
                io::ErrorKind::PermissionDenied => "settings_unreadable",
                _ => "settings_invalid",
            };
            return Probe {
                reason: Some(reason),
                ..Probe::default()
            };
        }
    };
    let udp = udp_bound(settings.udp_port).await;
    let udp_bound = matches!(udp, Ok(true));
    let mut result = Probe {
        udp_bound,
        reason: match udp {
            Ok(true) => None,
            Ok(false) => Some("udp_port_not_bound"),
            Err(_) => Some("udp_socket_table_unavailable"),
        },
        ..Probe::default()
    };

    let Ok(mut rcon) = Rcon::connect(&settings).await else {
        result.reason.get_or_insert("rcon_unavailable");
        return result;
    };
    let Ok(statistics) = rcon.statistics().await else {
        result.reason.get_or_insert("rcon_statistics_unavailable");
        return result;
    };
    result.statistics = Some(statistics);
    // Stop using the connection after a failed query. A late reply could
    // otherwise be mistaken for the response to the next command.
    if let Ok(players) = rcon.known_players().await {
        result.known_players = Some(players);
        result.saves = rcon.saves().await.ok();
    }
    result
}

async fn udp_bound(port: u16) -> io::Result<bool> {
    let ipv4 = tokio::fs::read_to_string("/proc/net/udp").await?;
    if has_bound_port(&ipv4, port) {
        return Ok(true);
    }
    match tokio::fs::read_to_string("/proc/net/udp6").await {
        Ok(ipv6) => Ok(has_bound_port(&ipv6, port)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn has_bound_port(table: &str, port: u16) -> bool {
    table.lines().skip(1).any(|line| {
        let mut columns = line.split_whitespace();
        let local_port = columns
            .nth(1)
            .and_then(|addr| addr.rsplit_once(':'))
            .and_then(|(_, port)| u16::from_str_radix(port, 16).ok());
        local_port == Some(port) && columns.nth(1) == Some("07")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::Action;
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::{TcpListener, UdpSocket},
        sync::Notify,
        task::JoinSet,
    };

    #[test]
    fn timing_is_explicitly_null_until_the_first_completed_probe() {
        let snapshot = Snapshot::starting("test-server".into());
        let local = serde_json::to_value(snapshot.timed_local()).unwrap();
        for key in ["probe_started_at", "checked_at", "sample_age_ms"] {
            assert_eq!(local.get(key), Some(&serde_json::Value::Null));
        }
    }

    #[tokio::test]
    async fn retries_a_failed_result_write_without_reclaiming_the_job() {
        let dir = std::env::temp_dir().join(format!("checker-store-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let server = "storage-test";
        let (store, lock) = Store::open(&dir, server).unwrap();
        let settings = Settings {
            server_id: server.into(),
            config_dir: dir.clone(),
            socket: dir.join("checker.sock"),
            state_dir: dir.clone(),
            poll_interval: Duration::from_secs(10),
            startup_grace: Duration::ZERO,
            rcon_port_override: None,
            game_log: None,
        };
        let db = rusqlite::Connection::open(dir.join("operations.sqlite3")).unwrap();
        db.execute_batch(
            "CREATE TRIGGER reject_result BEFORE UPDATE ON operations
            WHEN NEW.state = 'failed' BEGIN SELECT RAISE(FAIL, 'storage unavailable'); END;",
        )
        .unwrap();
        let (tx, mut rx) = watch::channel(Snapshot::starting(server.into()));
        let queue = store.clone();
        let worker = tokio::spawn(async move { run_actions(&settings, &tx, &queue).await });
        let submitted = store
            .submit(
                server.into(),
                crate::operations::Actor::Unix(1000),
                "first".into(),
                Action::ShutdownServer {},
                true,
            )
            .await
            .unwrap();
        time::timeout(
            Duration::from_secs(2),
            rx.wait_for(|snapshot| {
                snapshot
                    .operation
                    .as_ref()
                    .is_some_and(|op| op.state == "dispatching")
            }),
        )
        .await
        .unwrap()
        .unwrap();
        time::sleep(Duration::from_millis(150)).await;
        db.execute_batch("DROP TRIGGER reject_result").unwrap();
        time::timeout(
            Duration::from_secs(2),
            rx.wait_for(|snapshot| {
                snapshot
                    .operation
                    .as_ref()
                    .is_some_and(|op| op.state == "failed")
            }),
        )
        .await
        .unwrap()
        .unwrap();
        let result = store
            .get(server.into(), submitted.operation.operation_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.reason.as_deref(), Some("settings_unavailable"));
        worker.abort();
        let _ = worker.await;
        drop((store, db, lock));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn uncertain_delivery_is_recorded_once_after_storage_recovers() {
        for (timing, failed_state) in [
            ("BEFORE", "sent"),
            ("BEFORE", "failed"),
            ("AFTER", "sent"),
            ("AFTER", "failed"),
        ] {
            let dir = std::env::temp_dir().join(format!("checker-rcon-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("Engine.ini"), "[URL]\nPort=8777\n").unwrap();
            std::fs::write(
                dir.join("AstroServerSettings.ini"),
                "[/Script/Astro.AstroServerSettings]\nConsolePassword=test\n",
            )
            .unwrap();
            let rcon = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let settings = Settings {
                server_id: "test".into(),
                config_dir: dir.clone(),
                socket: dir.join("checker.sock"),
                state_dir: dir.clone(),
                poll_interval: Duration::from_secs(10),
                startup_grace: Duration::ZERO,
                rcon_port_override: Some(rcon.local_addr().unwrap().port()),
                game_log: None,
            };
            let (store, lock) = Store::open(&dir, "test").unwrap();
            let db = rusqlite::Connection::open(dir.join("operations.sqlite3")).unwrap();
            db.execute_batch(&format!("CREATE TRIGGER reject_write {timing} UPDATE ON operations
                WHEN NEW.state IN ('{failed_state}', 'unknown') BEGIN SELECT RAISE(FAIL, 'unavailable'); END;")).unwrap();
            let (tx, _rx) = watch::channel(Snapshot::starting(settings.server_id.clone()));
            let queue = store.clone();
            let worker = tokio::spawn(async move { run_actions(&settings, &tx, &queue).await });
            let submit = || {
                store.submit(
                    "test".into(),
                    crate::operations::Actor::Remote("actor".into()),
                    "key".into(),
                    Action::LoadWorld {
                        name: "next".into(),
                    },
                    true,
                )
            };
            let id = submit().await.unwrap().operation.operation_id;
            let (socket, _) = time::timeout(Duration::from_secs(2), rcon.accept())
                .await
                .unwrap()
                .unwrap();
            let mut socket = BufReader::new(socket);
            for (request, reply) in [
                ("test", ""),
                (
                    "DSServerStatistics",
                    r#"{"build":"test","serverName":"test"}"#,
                ),
                (
                    "DSListGames",
                    r#"{"activeSaveName":"current","gameList":[{"name":"next","date":"test"}]}"#,
                ),
                ("DSLoadGame \"next\"", r#"{"status":false}"#),
            ] {
                let mut line = String::new();
                socket.read_line(&mut line).await.unwrap();
                assert_eq!(line.trim_end(), request);
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
            time::sleep(Duration::from_millis(150)).await;
            assert!(!submit().await.unwrap().created);
            db.execute_batch("DROP TRIGGER reject_write").unwrap();
            let result = time::timeout(Duration::from_secs(2), async {
                loop {
                    let op = store
                        .get_remote("test".into(), id.clone(), "actor".into())
                        .await
                        .unwrap()
                        .unwrap();
                    if matches!(op.state.as_str(), "unknown" | "failed") {
                        break op;
                    }
                    time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(
                result.state,
                if failed_state == "sent" {
                    "unknown"
                } else {
                    "failed"
                }
            );
            assert_eq!(submit().await.unwrap().operation, result);
            assert!(
                time::timeout(Duration::from_millis(100), rcon.accept())
                    .await
                    .is_err()
            );
            worker.abort();
            let _ = worker.await;
            drop((store, lock, db));
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn publishes_a_new_sample_while_a_command_waits_for_its_reply() {
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let rcon = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config_dir =
            std::env::temp_dir().join(format!("checker-probe-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir(&config_dir).await.unwrap();
        tokio::fs::write(
            config_dir.join("Engine.ini"),
            format!("[URL]\nPort={}\n", udp.local_addr().unwrap().port()),
        )
        .await
        .unwrap();
        tokio::fs::write(
            config_dir.join("AstroServerSettings.ini"),
            "[/Script/Astro.AstroServerSettings]\nConsolePassword=test\n",
        )
        .await
        .unwrap();
        let settings = Settings {
            server_id: "sample-test".into(),
            config_dir: config_dir.clone(),
            socket: config_dir.join("checker.sock"),
            state_dir: config_dir.clone(),
            poll_interval: Duration::from_millis(100),
            startup_grace: Duration::ZERO,
            rcon_port_override: Some(rcon.local_addr().unwrap().port()),
            game_log: None,
        };
        let command_received = std::sync::Arc::new(Notify::new());
        let received = command_received.clone();
        let mut tasks = JoinSet::new();
        tasks.spawn(async move {
            let mut clients = JoinSet::new();
            loop {
                tokio::select! {
                    result = rcon.accept() => {
                        let (socket, _) = result.unwrap();
                        let received = received.clone();
                        clients.spawn(async move {
                            let mut socket = BufReader::new(socket);
                            let mut line = String::new();
                            assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                            assert_eq!(line, "test\n");
                            loop {
                                line.clear();
                                if socket.read_line(&mut line).await.unwrap() == 0 {
                                    break;
                                }
                                let reply = match line.trim_end() {
                                    "DSServerStatistics" => r#"{"build":"test","serverName":"test","saveGameName":"current","averageFPS":29.5}"#,
                                    "DSListPlayers" => r#"{"playerInfo":[{"playerGuid":"1","playerName":"test","inGame":true}]}"#,
                                    "DSListGames" => r#"{"activeSaveName":"current","gameList":[{"name":"next","date":"test"}]}"#,
                                    "DSLoadGame \"next\"" => {
                                        received.notify_one();
                                        std::future::pending().await
                                    }
                                    unexpected => panic!("unexpected RCON command {unexpected}"),
                                };
                                socket.write_all(reply.as_bytes()).await.unwrap();
                            }
                        });
                    }
                    Some(result) = clients.join_next() => result.unwrap(),
                }
            }
        });
        let (store, lock) = Store::open(&config_dir, &settings.server_id).unwrap();
        let (tx, mut rx) = watch::channel(Snapshot::starting(settings.server_id.clone()));
        tasks.spawn(run(settings, tx, store.clone()));
        time::timeout(
            Duration::from_secs(3),
            rx.wait_for(|snapshot| snapshot.status.local.state == LocalState::Ready),
        )
        .await
        .unwrap()
        .unwrap();
        let status = serde_json::to_value(&rx.borrow().status).unwrap();
        let local = serde_json::to_value(rx.borrow().timed_local()).unwrap();
        assert_eq!(local["state"], "ready");
        assert!(local["probe_started_at"].is_string());
        assert!(local["sample_age_ms"].is_u64());
        assert_eq!(status["fps_history"]["sample_count"], 1);
        assert_eq!(status["fps_history"]["min_fps"], 29.5);
        assert_eq!(status["fps_history"]["recent"][0]["online_players"], 1);
        store
            .submit(
                "sample-test".into(),
                crate::operations::Actor::Remote("fixture-operator".into()),
                "first".into(),
                Action::LoadWorld {
                    name: "next".into(),
                },
                true,
            )
            .await
            .unwrap();
        time::timeout(Duration::from_secs(3), command_received.notified())
            .await
            .unwrap();
        let last_checked = rx.borrow().status.local.checked_at;
        let result = time::timeout(
            Duration::from_secs(1),
            rx.wait_for(|snapshot| snapshot.status.local.checked_at > last_checked),
        )
        .await;
        tasks.shutdown().await;
        drop((store, lock));
        tokio::fs::remove_dir_all(config_dir).await.unwrap();
        assert!(
            result.is_ok_and(|sample| sample.is_ok()),
            "RCON action blocked periodic health sampling"
        );
    }

    #[test]
    fn save_log_uses_complete_timestamped_events_only() {
        let log = b"2026-12-25T21:03:04+09:00 Game saved!\r\n\
                    2026-12-25T12:03:05Z Player 'Game saved!' joined\n\
                    invalid Game saved!\n\
                    2026-12-25T12:03:06Z Game saved!";
        let time = save_log::latest(log, false).unwrap();
        assert_eq!(time.to_rfc3339(), "2026-12-25T12:03:04+00:00");
        assert!(save_log::latest(log, true).is_none());
    }

    #[test]
    fn fps_history_excludes_idle_and_invalid_samples_and_expires_old_values() {
        let mut history = FpsHistory::default();
        let now = Instant::now();
        let observe = |history: &mut FpsHistory, secs, fps, players| {
            history.record(now + Duration::from_secs(secs), Utc::now(), fps, players)
        };
        observe(&mut history, 0, Some(30.0), Some(1));
        observe(&mut history, 1, Some(3.0), Some(0));
        observe(&mut history, 2, Some(4.0), None);
        observe(&mut history, 3, Some(f64::NAN), Some(1));
        observe(&mut history, 4, Some(-1.0), Some(1));
        let summary = observe(&mut history, 5, Some(20.0), Some(2));
        assert_eq!(summary.sample_count, 2);
        assert_eq!(summary.min_fps, Some(20.0));
        assert_eq!(summary.average_fps, Some(25.0));
        assert_eq!(summary.recent[1].online_players, 2);
        let summary = observe(&mut history, 3600, None, None);
        assert_eq!(summary.sample_count, 1);
        let summary = observe(&mut history, 3605, None, None);
        assert_eq!(summary.sample_count, 0);
        assert_eq!(summary.min_fps, None);
        assert_eq!(summary.average_fps, None);
        assert!(summary.recent.is_empty());
    }

    #[test]
    fn fps_summary_limits_recent_samples_without_losing_earlier_minimum() {
        let mut history = FpsHistory::default();
        let now = Instant::now();
        for fps in 1..=15 {
            history.record(now, Utc::now(), Some(f64::from(fps)), Some(1));
        }
        let summary = history.record(now, Utc::now(), None, None);
        assert_eq!(summary.sample_count, 15);
        assert_eq!(summary.min_fps, Some(1.0));
        assert_eq!(summary.average_fps, Some(8.0));
        assert_eq!(summary.recent.len(), 12);
        assert_eq!(summary.recent[0].fps, 4.0);
        assert_eq!(summary.recent[11].fps, 15.0);
    }

    #[test]
    fn fps_history_is_bounded_even_at_high_poll_rates() {
        let mut history = FpsHistory::default();
        let now = Instant::now();
        history.record(now, Utc::now(), Some(1.0), Some(1));
        for _ in 0..3600 {
            history.record(now, Utc::now(), Some(30.08), Some(1));
        }
        let summary = history.record(now, Utc::now(), None, None);
        assert_eq!(summary.sample_count, 3600);
        assert_eq!(summary.min_fps, Some(30.08));
        assert_eq!(summary.average_fps, Some(30.08));
    }

    #[test]
    fn distinguishes_bound_and_connected_udp_sockets() {
        let table = "sl local_address rem_address st\n\
                     1: 00000000:2249 00000000:0000 07\n\
                     2: 0100007F:224A 0100007F:1234 01\n";
        assert!(has_bound_port(table, 8777));
        assert!(!has_bound_port(table, 8778));
        assert!(!has_bound_port(table, 8779));
    }

    #[test]
    fn applies_startup_grace_and_recovers_after_consecutive_failures() {
        let mut health = Readiness::default();
        let grace = Duration::from_secs(30);
        assert_eq!(
            health.update(false, Duration::ZERO, grace),
            LocalState::Starting
        );
        assert_eq!(health.update(false, grace, grace), LocalState::Degraded);
        assert_eq!(health.update(true, grace, grace), LocalState::Ready);
        for _ in 0..2 {
            assert_eq!(health.update(false, grace, grace), LocalState::Ready);
        }
        assert_eq!(health.update(false, grace, grace), LocalState::Degraded);
        assert_eq!(health.update(true, grace, grace), LocalState::Ready);
    }
}
