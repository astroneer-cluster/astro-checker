use std::{
    fs::{File, OpenOptions},
    io,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use tokio::sync::Notify;
use uuid::Uuid;

use crate::actions::Action;

const QUEUE_LIMIT: u32 = 16;
const QUEUE_TTL: i64 = 60;
const MAX_UNIX_UID: i64 = u32::MAX as i64;
const READ_OPERATION: &str =
    "SELECT id, state, action, reason, updated_at FROM operations WHERE id = ?1";

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Operation {
    pub operation_id: String,
    pub state: String,
    pub action: String,
    pub reason: Option<String>,
    pub updated_at: String,
}

pub enum Actor {
    Unix(u32),
    Remote(String),
}

impl Actor {
    fn id(&self, transaction: &Connection) -> StoreResult<i64> {
        match self {
            Self::Unix(uid) => Ok(i64::from(*uid)),
            Self::Remote(principal) => {
                transaction.execute(
                    "INSERT INTO remote_actors (principal) VALUES (?1)
                     ON CONFLICT (principal) DO NOTHING",
                    [principal],
                )?;
                let id: i64 = transaction.query_row(
                    "SELECT id FROM remote_actors WHERE principal = ?1",
                    [principal],
                    |row| row.get(0),
                )?;
                // Existing operations use all Linux u32 UIDs without translation.
                id.checked_add(MAX_UNIX_UID).ok_or(StoreError::Database)
            }
        }
    }
}

#[derive(Clone, Copy)]
pub enum ResultState {
    Sent,
    Succeeded,
    Failed,
    Unknown,
    Cancelled,
}

impl ResultState {
    fn name(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug)]
pub enum StoreError {
    Conflict,
    NotReady,
    QueueFull,
    Database,
}

impl From<rusqlite::Error> for StoreError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Database
    }
}

type StoreResult<T> = Result<T, StoreError>;

pub struct Submission {
    pub operation: Operation,
    pub created: bool,
}

pub struct Job {
    pub operation: Operation,
    pub action: Action,
    pub expired: bool,
    pub local: bool,
}

#[derive(Clone)]
pub struct Store {
    connection: Arc<Mutex<Connection>>,
    notify: Arc<Notify>,
}

impl Store {
    pub fn open(state_dir: &Path, server_id: &str) -> io::Result<(Self, File)> {
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(state_dir.join("operations.lock"))?;
        lock.try_lock()
            .map_err(|_| io::Error::other("operation store is already in use"))?;

        let path = state_dir.join("operations.sqlite3");
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        let connection = Connection::open(path).map_err(io::Error::other)?;
        connection
            .busy_timeout(Duration::from_secs(2))
            .map_err(io::Error::other)?;
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS operations (
                row_id INTEGER PRIMARY KEY,
                id TEXT NOT NULL UNIQUE,
                server_id TEXT NOT NULL,
                actor_uid INTEGER NOT NULL,
                request_key TEXT NOT NULL,
                request TEXT NOT NULL,
                action TEXT NOT NULL,
                state TEXT NOT NULL,
                reason TEXT,
                created_at INTEGER NOT NULL,
                updated_at TEXT NOT NULL,
                UNIQUE (server_id, actor_uid, request_key)
            );
            CREATE TABLE IF NOT EXISTS remote_actors (
                id INTEGER PRIMARY KEY,
                principal TEXT NOT NULL UNIQUE
            );",
            )
            .map_err(io::Error::other)?;
        connection
            .execute(
                "UPDATE operations SET
                state = CASE WHEN state = 'queued' THEN 'cancelled' ELSE 'unknown' END,
                reason = 'checker_restarted', updated_at = ?1
             WHERE server_id = ?2 AND state IN ('queued', 'dispatching', 'sent')",
                params![timestamp(), server_id],
            )
            .map_err(io::Error::other)?;
        Ok((
            Self {
                connection: Arc::new(Mutex::new(connection)),
                notify: Arc::new(Notify::new()),
            },
            lock,
        ))
    }

    pub async fn submit(
        &self,
        server: String,
        actor: Actor,
        key: String,
        action: Action,
        ready: bool,
    ) -> StoreResult<Submission> {
        let request = serde_json::to_string(&action).map_err(|_| StoreError::Database)?;
        let submission = self.db(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let actor_id = actor.id(&tx)?;
            let previous: Option<(String, String)> = tx.query_row(
                "SELECT id, request FROM operations
                 WHERE server_id = ?1 AND actor_uid = ?2 AND request_key = ?3",
                params![server, actor_id, key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional()?;
            if let Some((id, previous_request)) = previous {
                if request != previous_request {
                    return Err(StoreError::Conflict);
                }
                let operation = tx.query_row(READ_OPERATION, [&id], operation_from_row)?;
                return Ok(Submission { operation, created: false });
            }
            if !ready {
                return Err(StoreError::NotReady);
            }
            let pending: u32 = tx.query_row(
                "SELECT COUNT(*) FROM operations WHERE server_id = ?1 AND state = 'queued'",
                [&server],
                |row| row.get(0),
            )?;
            if pending >= QUEUE_LIMIT {
                return Err(StoreError::QueueFull);
            }
            let id = Uuid::new_v4().to_string();
            let operation = Operation {
                operation_id: id,
                action: action.name().to_owned(),
                state: "queued".to_owned(),
                reason: None,
                updated_at: timestamp(),
            };
            tx.execute(
                "INSERT INTO operations
                  (id, server_id, actor_uid, request_key, request, action, state, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'queued', ?7, ?8)",
                params![operation.operation_id, server, actor_id, key, request, operation.action,
                    Utc::now().timestamp(), operation.updated_at],
            )?;
            tx.commit()?;
            Ok(Submission { operation, created: true })
        }).await?;
        if submission.created {
            self.notify.notify_one();
        }
        Ok(submission)
    }

    pub async fn get(&self, server: String, id: String) -> StoreResult<Option<Operation>> {
        self.db(move |conn| {
            let sql = format!("{READ_OPERATION} AND server_id = ?2 AND actor_uid BETWEEN 0 AND ?3");
            Ok(conn
                .query_row(&sql, params![id, server, MAX_UNIX_UID], operation_from_row)
                .optional()?)
        })
        .await
    }

    pub async fn get_remote(
        &self,
        server: String,
        id: String,
        principal: String,
    ) -> StoreResult<Option<Operation>> {
        self.db(move |conn| {
            let sql = format!(
                "{READ_OPERATION} AND server_id = ?2 AND actor_uid > ?4
                 AND actor_uid - ?4 = (SELECT id FROM remote_actors WHERE principal = ?3)"
            );
            Ok(conn
                .query_row(
                    &sql,
                    params![id, server, principal, MAX_UNIX_UID],
                    operation_from_row,
                )
                .optional()?)
        })
        .await
    }

    pub async fn claim(&self, server: String) -> StoreResult<Option<Job>> {
        self.db(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let next = tx
                .query_row(
                    "SELECT id, state, action, reason, updated_at, request, created_at, actor_uid
                 FROM operations WHERE server_id = ?1 AND state = 'queued' ORDER BY row_id LIMIT 1",
                    [&server],
                    |row| {
                        Ok((
                            operation_from_row(row)?,
                            row.get::<_, String>(5)?,
                            row.get::<_, i64>(6)?,
                            row.get::<_, i64>(7)?,
                        ))
                    },
                )
                .optional()?;
            let Some((mut operation, request, created_at, actor_id)) = next else {
                return Ok(None);
            };
            let action = serde_json::from_str(&request).map_err(|_| StoreError::Database)?;
            let expired = Utc::now().timestamp() - created_at >= QUEUE_TTL;
            let (state, reason) = if expired {
                (
                    ResultState::Cancelled.name(),
                    Some("queue_deadline_expired"),
                )
            } else {
                ("dispatching", None)
            };
            operation.updated_at = timestamp();
            operation.state = state.to_owned();
            operation.reason = reason.map(str::to_owned);
            tx.execute(
                "UPDATE operations SET state = ?1, reason = ?2, updated_at = ?3 WHERE id = ?4",
                params![state, reason, operation.updated_at, operation.operation_id],
            )?;
            tx.commit()?;
            Ok(Some(Job {
                operation,
                action,
                expired,
                local: actor_id <= MAX_UNIX_UID,
            }))
        })
        .await
    }

    pub async fn update(
        &self,
        operation: &Operation,
        state: ResultState,
        reason: Option<&'static str>,
    ) -> StoreResult<Operation> {
        let mut operation = operation.clone();
        let prior_state = std::mem::replace(&mut operation.state, state.name().into());
        operation.reason = reason.map(str::to_owned);
        operation.updated_at = timestamp();
        self.db(move |conn| {
            // Even an error raised after the UPDATE must roll back the transition.
            // A retry may also follow a commit whose acknowledgement was lost.
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let changed = tx.execute(
                "UPDATE operations SET state = ?1, reason = ?2, updated_at = ?3
                 WHERE id = ?4 AND state = ?5",
                params![
                    operation.state,
                    operation.reason,
                    operation.updated_at,
                    operation.operation_id,
                    prior_state
                ],
            )?;
            if changed != 1 {
                let recorded = tx.query_row(
                    READ_OPERATION,
                    [&operation.operation_id],
                    operation_from_row,
                )?;
                if recorded.state == operation.state && recorded.reason == operation.reason {
                    return Ok(recorded);
                }
                return Err(StoreError::Database);
            }
            tx.commit()?;
            Ok(operation)
        })
        .await
    }

    pub async fn notified(&self) {
        self.notify.notified().await;
    }

    pub fn wake(&self) {
        self.notify.notify_one();
    }

    async fn db<T: Send + 'static>(
        &self,
        task: impl FnOnce(&mut Connection) -> StoreResult<T> + Send + 'static,
    ) -> StoreResult<T> {
        let connection = Arc::clone(&self.connection);
        tokio::task::spawn_blocking(move || {
            let mut connection = connection.lock().map_err(|_| StoreError::Database)?;
            task(&mut connection)
        })
        .await
        .map_err(|_| StoreError::Database)?
    }
}

fn operation_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Operation> {
    Ok(Operation {
        operation_id: row.get(0)?,
        state: row.get(1)?,
        action: row.get(2)?,
        reason: row.get(3)?,
        updated_at: row.get(4)?,
    })
}

fn timestamp() -> String {
    Utc::now().to_rfc3339()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn deduplicates_concurrent_submissions_and_recovers_without_resending() {
        let dir = std::env::temp_dir().join(format!("astroneer-ops-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let (store, lock) = Store::open(&dir, "test").unwrap();
        let action = Action::SetWhitelist { enabled: true };
        let first_submit = store.submit(
            "test".into(),
            Actor::Unix(1000),
            "first".into(),
            action.clone(),
            true,
        );
        let duplicate = store.submit(
            "test".into(),
            Actor::Unix(1000),
            "first".into(),
            action.clone(),
            true,
        );
        let (first, duplicate) = tokio::join!(first_submit, duplicate);
        let first = first.unwrap();
        let duplicate = duplicate.unwrap();
        assert_ne!(first.created, duplicate.created);
        assert_eq!(
            first.operation.operation_id,
            duplicate.operation.operation_id
        );
        assert!(matches!(
            store
                .submit(
                    "test".into(),
                    Actor::Unix(1000),
                    "first".into(),
                    Action::ShutdownServer {},
                    false
                )
                .await,
            Err(StoreError::Conflict)
        ));

        let job = store.claim("test".into()).await.unwrap().unwrap();
        store
            .update(&job.operation, ResultState::Sent, None)
            .await
            .unwrap();
        let queued = store
            .submit(
                "test".into(),
                Actor::Unix(1000),
                "second".into(),
                action.clone(),
                true,
            )
            .await
            .unwrap();
        drop(store);
        drop(lock);

        let (store, lock) = Store::open(&dir, "test").unwrap();
        let replay = store
            .submit(
                "test".into(),
                Actor::Unix(1000),
                "first".into(),
                action,
                false,
            )
            .await
            .unwrap();
        assert!(!replay.created);
        assert_eq!(replay.operation.operation_id, first.operation.operation_id);
        assert_eq!(replay.operation.state, "unknown");
        let queued = store
            .get("test".into(), queued.operation.operation_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(queued.state, "cancelled");
        assert!(store.claim("test".into()).await.unwrap().is_none());
        drop(store);
        drop(lock);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn scopes_persistent_idempotency_and_lookup_to_the_remote_actor() {
        let dir = std::env::temp_dir().join(format!("astroneer-ops-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let store_path = dir.join("operations.sqlite3");
        let legacy = Connection::open(&store_path).unwrap();
        legacy
            .execute_batch(
                "CREATE TABLE operations (
                    row_id INTEGER PRIMARY KEY,
                    id TEXT NOT NULL UNIQUE,
                    server_id TEXT NOT NULL,
                    actor_uid INTEGER NOT NULL,
                    request_key TEXT NOT NULL,
                    request TEXT NOT NULL,
                    action TEXT NOT NULL,
                    state TEXT NOT NULL,
                    reason TEXT,
                    created_at INTEGER NOT NULL,
                    updated_at TEXT NOT NULL,
                    UNIQUE (server_id, actor_uid, request_key)
                );",
            )
            .unwrap();
        let action = Action::SetWhitelist { enabled: true };
        legacy
            .execute(
                "INSERT INTO operations
                    (id, server_id, actor_uid, request_key, request, action, state, created_at, updated_at)
                 VALUES ('existing', 'test', ?1, 'shared-key', ?2, 'set_whitelist', 'succeeded', ?3, ?4)",
                params![
                    MAX_UNIX_UID,
                    serde_json::to_string(&action).unwrap(),
                    Utc::now().timestamp(),
                    timestamp()
                ],
            )
            .unwrap();
        drop(legacy);

        let (store, lock) = Store::open(&dir, "test").unwrap();
        let submit = |actor| {
            store.submit(
                "test".into(),
                actor,
                "shared-key".into(),
                action.clone(),
                true,
            )
        };
        let first = submit(Actor::Remote("user-a".into()));
        let retry = submit(Actor::Remote("user-a".into()));
        let other = submit(Actor::Remote("user-b".into()));
        let local = submit(Actor::Unix(u32::MAX));
        let (first, retry, other, local) = tokio::join!(first, retry, other, local);
        let first = first.unwrap();
        let retry = retry.unwrap();
        let id = first.operation.operation_id;
        let own = || store.get_remote("test".into(), id.clone(), "user-a".into());
        assert_ne!(first.created, retry.created);
        assert_eq!(retry.operation.operation_id, id);
        assert!(other.unwrap().created);
        assert_eq!(local.unwrap().operation.operation_id, "existing");
        assert_eq!(own().await.unwrap().unwrap().operation_id, id);
        assert!(
            store
                .get("test".into(), id.clone())
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .get_remote("test".into(), id.clone(), "user-b".into())
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .get_remote("other-server".into(), id.clone(), "user-a".into())
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .get_remote("test".into(), "existing".into(), "user-a".into())
                .await
                .unwrap()
                .is_none()
        );
        let claimed = store.claim("test".into()).await.unwrap().unwrap();
        assert!(!claimed.local);
        assert_eq!(claimed.operation.operation_id, id);
        drop((store, lock));

        let (store, lock) = Store::open(&dir, "test").unwrap();
        let replay = store
            .submit(
                "test".into(),
                Actor::Remote("user-a".into()),
                "shared-key".into(),
                action,
                false,
            )
            .await
            .unwrap();
        assert!(!replay.created);
        assert_eq!(replay.operation.operation_id, id);
        assert_eq!(replay.operation.state, "unknown");
        assert!(store.claim("test".into()).await.unwrap().is_none());
        drop((store, lock));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
