use std::{io::SeekFrom, path::Path};

use chrono::{DateTime, Utc};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt},
    sync::watch,
    time,
};

use super::{Settings, Snapshot};

const MAX_BYTES: u64 = 64 * 1024;

pub(super) async fn watch(settings: &Settings, tx: &watch::Sender<Snapshot>) {
    let Some(path) = &settings.game_log else {
        return std::future::pending().await;
    };
    let mut ticks = time::interval(settings.poll_interval);
    ticks.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        if let Some(saved_at) = read(path).await {
            tx.send_if_modified(|snapshot| {
                if snapshot.status.last_saved_at >= Some(saved_at) {
                    return false;
                }
                snapshot.status.last_saved_at = Some(saved_at);
                true
            });
        }
    }
}

async fn read(path: &Path) -> Option<DateTime<Utc>> {
    let metadata = tokio::fs::symlink_metadata(path).await.ok()?;
    if !metadata.is_file() {
        return None;
    }
    let mut file = File::open(path).await.ok()?;
    let offset = metadata.len().saturating_sub(MAX_BYTES);
    file.seek(SeekFrom::Start(offset)).await.ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES).read_to_end(&mut bytes).await.ok()?;
    latest(&bytes, offset > 0)
}

pub(super) fn latest(bytes: &[u8], truncated: bool) -> Option<DateTime<Utc>> {
    let end = bytes.iter().rposition(|byte| *byte == b'\n')?;
    bytes[..end]
        .split(|byte| *byte == b'\n')
        .skip(usize::from(truncated))
        .filter_map(|line| {
            let line = std::str::from_utf8(line).ok()?.trim_end_matches('\r');
            let timestamp = line.strip_suffix(" Game saved!")?;
            DateTime::parse_from_rfc3339(timestamp)
                .ok()
                .map(|time| time.to_utc())
        })
        .max()
}
