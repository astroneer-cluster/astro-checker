use std::time::Duration;

use axum::{
    Extension, Json, Router,
    extract::{
        ConnectInfo, DefaultBodyLimit, Path, Request, State, connect_info::Connected,
        rejection::JsonRejection,
    },
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
    routing::{get, post},
    serve::IncomingStream,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::{net::UnixListener, sync::watch};
use tokio_stream::{Stream, wrappers::WatchStream};

use crate::{
    actions::Action,
    monitor::{LocalState, Snapshot, Status},
    operations::{Actor, Operation, Store, StoreError},
    rcon::{KnownPlayer, Player, Saves, Statistics},
};

#[derive(Clone)]
struct App {
    rx: watch::Receiver<Snapshot>,
    store: Store,
}

#[derive(Clone)]
struct SocketOwner(u32);

#[derive(Clone)]
struct DelegatedActor {
    principal: String,
    may_operate: bool,
}

#[derive(Clone)]
pub struct Peer(Option<u32>);

impl Connected<IncomingStream<'_, UnixListener>> for Peer {
    fn connect_info(stream: IncomingStream<'_, UnixListener>) -> Self {
        Self(
            stream
                .io()
                .peer_cred()
                .ok()
                .map(|credentials| credentials.uid()),
        )
    }
}

type ApiError = (StatusCode, Json<Value>);

pub fn router(rx: watch::Receiver<Snapshot>, store: Store, owner_uid: u32) -> Router {
    Router::new()
        .route("/readyz", get(ready))
        .route("/status", get(unix_status))
        .route("/players", get(players))
        .route("/saves", get(saves))
        .route("/rcon/statistics", get(statistics))
        .route("/rcon/players", get(known_players))
        .route("/rcon/saves", get(saves))
        .route("/rcon/commands", get(commands))
        .route("/actions", post(submit))
        .route("/operations/{id}", get(operation))
        .route("/events", get(events))
        .layer(DefaultBodyLimit::max(4096))
        .layer(Extension(SocketOwner(owner_uid)))
        .with_state(App { rx, store })
}

pub fn management_router(rx: watch::Receiver<Snapshot>, store: Store) -> Router {
    let app = App { rx, store };
    Router::new()
        .route("/status", get(status))
        .route("/players", get(players))
        .route("/saves", get(saves))
        .route("/actions", post(submit_remote))
        .route("/operations/{id}", get(remote_operation))
        .layer(DefaultBodyLimit::max(4096))
        .route_layer(middleware::from_fn_with_state(
            app.clone(),
            authorize_management,
        ))
        .with_state(app)
}

async fn authorize_management(
    State(app): State<App>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    // This router is reachable only after the workload mTLS handshake.
    let headers = request.headers();
    let deny = || api_error(StatusCode::FORBIDDEN, "invalid_delegation");
    let principal = single_header(headers, "x-astro-actor")
        .filter(|value| {
            value.len() <= 128
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._:@-".contains(&byte))
        })
        .ok_or_else(deny)?;
    let may_operate = match single_header(headers, "x-astro-permission") {
        Some("view") => false,
        Some("operate") => true,
        _ => return Err(deny()),
    };
    let server = single_header(headers, "x-astro-server-id").ok_or_else(deny)?;
    if server != app.rx.borrow().status.server_id {
        return Err(api_error(StatusCode::NOT_FOUND, "server_not_found"));
    }
    let actor = DelegatedActor {
        principal: principal.to_owned(),
        may_operate,
    };
    request.extensions_mut().insert(actor);
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

fn single_header<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    let mut values = headers.get_all(key).iter();
    let value = values.next()?.to_str().ok()?;
    (values.next().is_none() && !value.is_empty()).then_some(value)
}

async fn ready(State(app): State<App>) -> StatusCode {
    if app.rx.borrow().status.local.state == LocalState::Ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    }
}

async fn unix_status(State(app): State<App>) -> Json<Value> {
    let snapshot = app.rx.borrow();
    let mut status = json!(snapshot.status);
    status["local"] = json!(snapshot.timed_local());
    Json(status)
}

async fn status(State(app): State<App>) -> Json<Status> {
    Json(app.rx.borrow().status.clone())
}

async fn players(State(app): State<App>) -> Result<Json<Vec<Player>>, ApiError> {
    app.rx
        .borrow()
        .players
        .clone()
        .map(Json)
        .ok_or_else(|| api_error(StatusCode::SERVICE_UNAVAILABLE, "players_unavailable"))
}

async fn saves(State(app): State<App>) -> Result<Json<Saves>, ApiError> {
    app.rx
        .borrow()
        .saves
        .clone()
        .map(Json)
        .ok_or_else(|| api_error(StatusCode::SERVICE_UNAVAILABLE, "saves_unavailable"))
}

async fn statistics(State(app): State<App>) -> Result<Json<Statistics>, ApiError> {
    app.rx
        .borrow()
        .statistics
        .clone()
        .map(Json)
        .ok_or_else(|| api_error(StatusCode::SERVICE_UNAVAILABLE, "statistics_unavailable"))
}

async fn known_players(State(app): State<App>) -> Result<Json<Vec<KnownPlayer>>, ApiError> {
    app.rx
        .borrow()
        .known_players
        .clone()
        .map(Json)
        .ok_or_else(|| api_error(StatusCode::SERVICE_UNAVAILABLE, "players_unavailable"))
}

async fn commands() -> Json<Value> {
    Json(json!({
        "queries": {
            "DSServerStatistics": "/rcon/statistics",
            "DSListPlayers": "/rcon/players",
            "DSListGames": "/rcon/saves"
        },
        "actions": {
            "DSSaveGame": "save_world",
            "DSNewGame": "create_world",
            "DSLoadGame": "load_world",
            "DSKickPlayerGuid": "kick_player",
            "DSSetPlayerCategoryForPlayerName": "set_player_category",
            "DSSetDenyUnlisted": "set_whitelist",
            "DSServerShutdown": "shutdown_server"
        }
    }))
}

async fn submit(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    Extension(owner): Extension<SocketOwner>,
    headers: HeaderMap,
    body: Result<Json<Action>, JsonRejection>,
) -> Result<Response, ApiError> {
    let uid = peer
        .0
        .filter(|&uid| uid == owner.0 || uid == 0)
        .ok_or_else(|| api_error(StatusCode::FORBIDDEN, "operator_required"))?;
    let key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok());
    submit_action(app, Actor::Unix(uid), key, body).await
}

async fn submit_remote(
    State(app): State<App>,
    Extension(actor): Extension<DelegatedActor>,
    headers: HeaderMap,
    body: Result<Json<Action>, JsonRejection>,
) -> Result<Response, ApiError> {
    if !actor.may_operate {
        return Err(api_error(StatusCode::FORBIDDEN, "operator_required"));
    }
    let key = single_header(&headers, "idempotency-key");
    submit_action(app, Actor::Remote(actor.principal), key, body).await
}

async fn submit_action(
    app: App,
    actor: Actor,
    key: Option<&str>,
    body: Result<Json<Action>, JsonRejection>,
) -> Result<Response, ApiError> {
    let key = key
        .filter(|key| {
            !key.is_empty() && key.len() <= 128 && key.bytes().all(|b| b.is_ascii_graphic())
        })
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "idempotency_key_required"))?;
    let Json(action) = body.map_err(|err| {
        let code = if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
            StatusCode::PAYLOAD_TOO_LARGE
        } else {
            StatusCode::BAD_REQUEST
        };
        api_error(code, "invalid_action")
    })?;
    if action.command().is_none() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid_action_arguments",
        ));
    }
    let (server, ready) = {
        let snapshot = app.rx.borrow();
        (
            snapshot.status.server_id.clone(),
            snapshot.status.local.state == LocalState::Ready
                && snapshot.status.local.rcon_responded,
        )
    };
    let result = app
        .store
        .submit(server, actor, key.to_owned(), action, ready)
        .await
        .map_err(store_error)?;
    let code = if result.created {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    let location = format!("operations/{}", result.operation.operation_id);
    Ok((
        code,
        [(header::LOCATION, location.as_str())],
        Json(json!({
            "operation_id": result.operation.operation_id,
            "state": result.operation.state,
            "status_url": location,
        })),
    )
        .into_response())
}

async fn operation(
    State(app): State<App>,
    Path(id): Path<String>,
) -> Result<Json<Operation>, ApiError> {
    let server = app.rx.borrow().status.server_id.clone();
    app.store
        .get(server, id)
        .await
        .map_err(store_error)?
        .map(Json)
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "operation_not_found"))
}

async fn remote_operation(
    State(app): State<App>,
    Extension(actor): Extension<DelegatedActor>,
    Path(id): Path<String>,
) -> Result<Json<Operation>, ApiError> {
    let server = app.rx.borrow().status.server_id.clone();
    app.store
        .get_remote(server, id, actor.principal)
        .await
        .map_err(store_error)?
        .map(Json)
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "operation_not_found"))
}

fn store_error(err: StoreError) -> ApiError {
    match err {
        StoreError::Conflict => api_error(StatusCode::CONFLICT, "idempotency_conflict"),
        StoreError::NotReady => api_error(StatusCode::SERVICE_UNAVAILABLE, "server_not_ready"),
        StoreError::QueueFull => api_error(StatusCode::SERVICE_UNAVAILABLE, "operation_queue_full"),
        StoreError::Database => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "operation_store_unavailable",
        ),
    }
}

fn api_error(status: StatusCode, code: &'static str) -> ApiError {
    (status, Json(json!({ "code": code })))
}

async fn events(State(app): State<App>) -> Sse<impl Stream<Item = Result<Event, axum::Error>>> {
    let mut previous: Option<Snapshot> = None;
    let updates = WatchStream::new(app.rx).flat_map(move |snapshot| {
        let events = match previous.as_ref() {
            None => vec![
                Event::default()
                    .event("snapshot")
                    .json_data(&snapshot.status),
            ],
            Some(last) => {
                let mut events = Vec::new();
                if last.status.local.checked_at != snapshot.status.local.checked_at
                    || last.status.last_saved_at != snapshot.status.last_saved_at
                {
                    events.push(
                        Event::default()
                            .event("status.updated")
                            .json_data(&snapshot.status),
                    );
                }
                let changed = json!({
                    "server_id": snapshot.status.server_id,
                    "checked_at": snapshot.status.local.checked_at,
                });
                if last.known_players != snapshot.known_players {
                    events.push(
                        Event::default()
                            .event("players.changed")
                            .json_data(&changed),
                    );
                }
                if last.saves != snapshot.saves {
                    events.push(Event::default().event("saves.changed").json_data(&changed));
                }
                if last.operation != snapshot.operation
                    && let Some(operation) = &snapshot.operation
                {
                    events.push(
                        Event::default()
                            .event("operation.updated")
                            .json_data(json!({
                                "server_id": snapshot.status.server_id,
                                "operation_id": operation.operation_id,
                                "state": operation.state,
                                "updated_at": operation.updated_at,
                            })),
                    );
                }
                events
            }
        };
        previous = Some(snapshot);
        tokio_stream::iter(events)
    });
    Sse::new(updates).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keepalive"),
    )
}
