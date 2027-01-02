use std::{env, io, sync::Arc};

use axum::{
    Json, Router,
    extract::State,
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use serde::Serialize;
use tokio::sync::watch;

use crate::{
    internal_https,
    monitor::{Snapshot, TimedLocal},
};

#[derive(Clone)]
struct Health {
    pod_uid: Arc<str>,
    rx: watch::Receiver<Snapshot>,
}

pub async fn bind(rx: watch::Receiver<Snapshot>) -> io::Result<Option<internal_https::Server>> {
    let Some(address) = internal_https::Config::address("CHECKER_HEALTH_LISTEN")? else {
        return Ok(None);
    };
    let pod_uid = env::var("CHECKER_POD_UID")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "CHECKER_POD_UID is required for HTTPS health",
            )
        })?;
    let config = internal_https::Config::load(address, "health", "CHECKER_HEALTH")?;
    let router = Router::new()
        .route("/status", any(handle))
        .with_state(Health {
            pod_uid: pod_uid.into(),
            rx,
        });
    Ok(Some(internal_https::Server::bind(config, router).await?))
}

#[derive(Serialize)]
struct HealthStatus<'a> {
    server_id: &'a str,
    pod_uid: &'a str,
    local: TimedLocal<'a>,
    world: Option<HealthWorld<'a>>,
}

#[derive(Serialize)]
struct HealthWorld<'a> {
    name: Option<&'a str>,
}

async fn handle(State(state): State<Health>, method: Method) -> Response {
    if method != Method::GET {
        return (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]).into_response();
    }

    let snapshot = state.rx.borrow();
    let status = HealthStatus {
        server_id: &snapshot.status.server_id,
        pod_uid: &state.pod_uid,
        local: snapshot.timed_local(),
        world: snapshot.status.world.as_ref().map(|world| HealthWorld {
            name: world.name.as_deref(),
        }),
    };
    ([(header::CACHE_CONTROL, "no-store")], Json(status)).into_response()
}
