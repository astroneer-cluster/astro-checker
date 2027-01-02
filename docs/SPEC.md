# astro-checker SPEC

## Runtime contract

`astro-checker serve` queries RCON over the loopback interface it shares with the game. It reads the UDP port and RCON settings from the game's INI files. The Compose setup uses `run/checker.sock` on the host.

| Variable | Meaning and default |
| --- | --- |
| `CHECKER_SERVER_ID` | Server ID. Required. |
| `CHECKER_CONFIG_DIR` | Directory of the INI files. `/config` |
| `CHECKER_SOCKET` | API socket. `/run/astroneer-checker/checker.sock` |
| `CHECKER_STATE_DIR` | Directory of the operation database. The directory of the socket |
| `CHECKER_POLL_SECS` | Probe interval from 1 to 300 seconds. `10` |
| `CHECKER_STARTUP_GRACE_SECS` | Time for the first start, from 0 to 3600 seconds. `300` |
| `CHECKER_RCON_PORT` | Overrides `ConsolePort` of the INI file. Without either, the checker uses 1234. |
| `CHECKER_GAME_LOG` | Optional [event file for save times](#gameplay-performance-history) |

## API and health decisions

| Interface | Contract |
| --- | --- |
| `GET /status` · `GET /readyz` | `/status` reports the check timestamp, UDP binding, RCON response, world, and readiness. `/readyz` returns `200` when local state is `ready` and may temporarily continue to do so while consecutive failures are counted. |
| `GET /players` · `GET /saves` | Return the players in the current session and the list of saves. Return `503` when a verified response is unavailable. |
| `GET /rcon/statistics` · `GET /rcon/players` · `GET /rcon/saves` · `GET /rcon/commands` | Return full statistics, player history, saves, and the list of supported commands. |
| `POST /actions` · `GET /operations/{id}` · `GET /events` | Record operator requests as SQLite operations and provide operation results and SSE events. Action submissions require `Idempotency-Key`. |

See the [Unix socket OpenAPI reference](openapi.yaml) for request and response schemas and the [RCON reference](rcon-reference.md) for the actions. `ready` covers the local game only. [External reachability](external-checks.md) needs its own check.

The checker reports `starting` until the INI files exist and the game answers, for at most the startup grace time. After that, three consecutive failures change `ready` to `degraded`.

### Unix status timing

Unix `GET /status` reports `local.probe_started_at` and `local.sample_age_ms` alongside `local.checked_at`. The start and completion times use UTC RFC 3339. Capture the start before reading game settings and the completion after the probe. At response time, measure whole milliseconds since the start with a monotonic clock. All three values describe the same completed probe, including failures. Before the first completion, return null for all three. Older checkers omit the start and age fields. Management HTTPS and SSE retain their existing status shape.

For [Compose readiness](https://github.com/astroneer-cluster/astro-router/issues/9), the router checks the game and checker instances before and after the request. It requires the current game to have started strictly before the probe, the probe to have started at or before completion, and the age to be at most 30000 ms. Missing or invalid timing leaves readiness unconfirmed. The router also checks the registered server ID, ready state, UDP binding, RCON response and a nonblank world name.

### Operations

Each server accepts up to 16 queued operations. An operation that waits longer than 60 seconds ends as `cancelled` with the reason `queue_deadline_expired`. One task runs the status queries and the commands in order.

```mermaid
stateDiagram-v2
    [*] --> queued
    queued --> dispatching: Worker takes the operation
    queued --> cancelled: Queue deadline or checker restart
    dispatching --> sent: Command sent over RCON
    dispatching --> failed: Connection or target check fails
    dispatching --> succeeded: Requested state already applies
    dispatching --> unknown: Checker restart or unclear result
    sent --> succeeded: Follow-up read confirms the result
    sent --> failed: Server rejects the command
    sent --> unknown: Deadline or checker restart
```

The checker never repeats a command whose result is unclear. `DSSaveGame` returns before the save is complete, so `sent` confirms only the transmission. When the save list cannot distinguish the command from an automatic save, the result is `unknown`. A slow event stream may receive only the latest value. Read the operation again after a reconnect.

If SQLite cannot persist an operation result, keep the worker on that operation and retry only the state write with a delay. Health checks continue independently. Report the storage failure to the operator without logging request content. Once the store recovers, publish the recorded terminal result, using `unknown` when delivery or execution is uncertain. Do not send the command again. On restart use the existing recovery rules for unfinished operations.

## Gameplay performance history

The Unix and management status responses include `fps_history` and `last_saved_at`. Checker v0.1.0 omits both, so consumers must accept either form. The router health listener does not include them. Reuse the periodic probe's FPS and online player count without additional RCON traffic. Include only occupied samples with finite nonnegative FPS, skipping missing values. Retain at most 3600 samples in memory for the last 3600 seconds, measured by a monotonic clock. Expose `window_seconds`, `sample_count`, `min_fps`, `average_fps` and up to 12 `recent` samples in observation order, each with a UTC RFC 3339 `timestamp`, `fps` and `online_players`. An empty window has zero samples, null aggregates and an empty list. Restarting the checker clears history.

When configured, `CHECKER_GAME_LOG` names a trusted local read-only regular file containing one event per line in the form `2026-12-25T12:03:04Z Game saved!`. Only complete exact save events with a valid RFC 3339 timestamp are eligible. Report the latest observed save time in UTC, or null when unavailable. The default deployment has no log source. Do not infer timestamps from RCON save names or dates. Bound reads to the last 64 KiB and keep log I/O independent of readiness and command processing.

## K3s health API

Set `CHECKER_HEALTH_LISTEN` to a TCP socket address to enable the separate HTTPS listener. The K3s Service uses TCP `8443`. When enabled, require `CHECKER_POD_UID` from the Downward API field `metadata.uid`, plus PEM files at `CHECKER_HEALTH_TLS_CERT_FILE`, `CHECKER_HEALTH_TLS_KEY_FILE`, and `CHECKER_HEALTH_CLIENT_CA_FILE`. The client CA issues certificates dedicated to router control health access. Require a valid client certificate during the TLS handshake. Reject startup if the enabled listener has incomplete configuration, invalid TLS material, or a bind failure.

The listener serves only `GET /status`, with `Cache-Control: no-store`. The initial response is available during game startup. It contains `server_id`, `pod_uid`, `world.name` when available, and `local.state`, `local.udp_bound`, `local.rcon_responded`, `local.reason`, `local.checked_at`, `local.probe_started_at`, and `local.sample_age_ms`. Timestamps use UTC RFC 3339. The probe start is captured before reading the game settings. Sample age measures monotonic milliseconds since that start, at response time. The timestamps and age are null before the first sample. The checker serves the latest observation with its age, and the router decides whether it qualifies for startup.

Run periodic health sampling independently of the serialized RCON action worker. A slow action must not prevent new samples from being published. The router requires a matching server ID and Pod UID, a probe started strictly after the current game container started, a sample age at most 30 seconds, `local.state=ready`, positive UDP and RCON results, and a nonblank world name.

Compose uses the [Unix status timing](#unix-status-timing) contract and the socket peer UID for administrative operations.

See the [K3s health OpenAPI reference](openapi-k3s-health.yaml) for the HTTPS response schema.

## K3s management API

Set `CHECKER_MANAGEMENT_LISTEN` to a TCP socket address to enable a separate HTTPS listener on Service port `8444`. Require `CHECKER_MANAGEMENT_TLS_CERT_FILE`, `CHECKER_MANAGEMENT_TLS_KEY_FILE`, and `CHECKER_MANAGEMENT_CLIENT_CA_FILE` as PEM file paths. The checker certificate covers the checker Service DNS name. Use a dedicated client CA that issues only `astro-api` management credentials, separate from the router health client CA. Missing or untrusted client certificates fail during the TLS handshake. Reject startup for invalid enabled listener configuration or a bind failure.

Each request carries one of each delegated header from the authenticated API workload:

| Header | Value |
| --- | --- |
| `X-Astro-Actor` | A stable verified principal identifier, 1–128 ASCII letters, digits, or characters from `._:@-`. |
| `X-Astro-Permission` | The current permission for the chosen server, `view` or `operate`. The operate permission includes view. |
| `X-Astro-Server-Id` | The immutable registered server ID, matching `CHECKER_SERVER_ID`. |

The API derives the fields from authenticated identity, permissions, and the server registry. It discards any user-supplied values for these headers. Return `403` for invalid or ambiguous delegated values and insufficient permission, and `404` for a different server ID. Reject the request before submitting any commands.

| Request | Permission and behavior |
| --- | --- |
| `GET /status` | View the current status snapshot, including during startup. |
| `GET /players` · `GET /saves` | View the current verified snapshot, with `503` when unavailable. |
| `POST /actions` | Operate permission required. Accept the existing validated actions with a JSON body up to 4096 bytes. |
| `GET /operations/{id}` | View permission and matching issuing actor on this server required. Missing operations, Unix-socket operations, and another actor's operations return `404`. |

Use the existing Unix JSON shapes and action codes over HTTPS. `POST /actions` requires one `Idempotency-Key` of 1–128 visible ASCII characters. Queue new work with `202`, an internal operation UUID, and a relative `Location`. A matching action with the same key returns the same operation with `200`, even after restart or while the game is unready. Return `409` if the same actor reuses a key with a different action. Scope keys to the server and the stable remote actor, separately from the Unix UID namespace. Use the same persistent queue, keep existing records compatible, and never automatically resend an action after its outcome becomes unknown. The API translates internal operation references to public references.

Keep the router health listener restricted to `GET /status`. Keep Unix socket authorization and response behavior for local actions. Unix socket operation lookup and SSE report Unix socket operations. See the [K3s management OpenAPI reference](openapi-k3s-management.yaml).

## Source boundaries and verification

`src/monitor.rs` samples health, `monitor/fps.rs` keeps the FPS history and `monitor/save_log.rs` reads save events. `actions.rs` and `operations.rs` execute and store operations. `rcon.rs` talks to the game. `web.rs` serves the Unix socket and the management routes, `health_api.rs` serves the router health route and `internal_https.rs` holds the mutual TLS listeners. In future changes, incrementally move health decisions and operation policies into the pure domain and let use cases reach the RCON, SQLite, and HTTP adapters through ports. Run the existing tests for RCON communication, readiness decisions, duplicate operations, and recovery.

See the [RCON reference](rcon-reference.md) for commands and limitations by server build.

## Image publication

Publish `ghcr.io/astroneer-cluster/astro-checker` through GitHub Actions from this repository. Pull requests to main and pushes to main run Rust checks and native Linux amd64 and arm64 image builds without publishing. Start the default server with isolated writable state and confirm the Unix socket answers a readiness request without a live game.

A version tag such as `v0.1.0` on reviewed main history publishes that tag after both smoke tests and Rust checks pass. A manual build on main may publish `sha-<full commit>` for an image-only request. Verify the index digest, both platforms and their source revisions. Preserve existing version tags on retry and fail on conflicts or indeterminate registry errors. Report anonymous pull access separately.

For a release, publish English GitHub Release notes after image verification. Include operator-facing changes, tagged and digest-pinned pulls, source and verification links, and remaining limitations. Resume partial releases without duplicating or overwriting published artifacts. Publication does not deploy workloads.
