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

## Gameplay performance history

The Unix and management status responses include `fps_history` and `last_saved_at`. Checker v0.1.0 omits both, so consumers must accept either form. The router health listener does not include them. Reuse the periodic probe's FPS and online player count without additional RCON traffic. Include only occupied samples with finite nonnegative FPS, skipping missing values. Retain at most 3600 samples in memory for the last 3600 seconds, measured by a monotonic clock. Expose `window_seconds`, `sample_count`, `min_fps`, `average_fps` and up to 12 `recent` samples in observation order, each with a UTC RFC 3339 `timestamp`, `fps` and `online_players`. An empty window has zero samples, null aggregates and an empty list. Restarting the checker clears history.

When configured, `CHECKER_GAME_LOG` names a trusted local read-only regular file containing one event per line in the form `2026-12-25T12:03:04Z Game saved!`. Only complete exact save events with a valid RFC 3339 timestamp are eligible. Report the latest observed save time in UTC, or null when unavailable. The default deployment has no log source. Do not infer timestamps from RCON save names or dates. Bound reads to the last 64 KiB and keep log I/O independent of readiness and command processing.

## K3s health API

Set `CHECKER_HEALTH_LISTEN` to a TCP socket address to enable the separate HTTPS listener. The K3s Service uses TCP `8443`. When enabled, require `CHECKER_POD_UID` from the Downward API field `metadata.uid`, plus PEM files at `CHECKER_HEALTH_TLS_CERT_FILE`, `CHECKER_HEALTH_TLS_KEY_FILE`, and `CHECKER_HEALTH_CLIENT_CA_FILE`. The client CA issues certificates dedicated to router control health access. Require a valid client certificate during the TLS handshake. Reject startup if the enabled listener has incomplete configuration, invalid TLS material, or a bind failure.

The listener serves only `GET /status`, with `Cache-Control: no-store`. The initial response is available during game startup. It contains `server_id`, `pod_uid`, `world.name` when available, and `local.state`, `local.udp_bound`, `local.rcon_responded`, `local.reason`, `local.checked_at`, `local.probe_started_at`, and `local.sample_age_ms`. Timestamps use UTC RFC 3339. The probe start is captured before reading the game settings. Sample age measures monotonic milliseconds since that start, at response time. The timestamps and age are null before the first sample. The checker serves the latest observation with its age, and the router decides whether it qualifies for startup.

Run periodic health sampling independently of the serialized RCON action worker. A slow action must not prevent new samples from being published. The router requires a matching server ID and Pod UID, a probe started strictly after the current game container started, a sample age at most 30 seconds, `local.state=ready`, positive UDP and RCON results, and a nonblank world name.

Compose continues to use the Unix socket. The socket retains its response shapes and peer UID for administrative operations.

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

## Proposed K3s idle shutdown capability

Provider draft for [astro-checker#7](https://github.com/astroneer-cluster/astro-checker/issues/7) and [astro-router#11](https://github.com/astroneer-cluster/astro-router/issues/11). The checker, router, API, and cluster owners must agree on the capability, error mappings, relay admission barrier, and lifecycle recovery before implementation. Keep the capability disabled by default. Keep the existing health, management, and Unix request and response shapes. The Compose lifecycle adapter does not depend on this proposal.

### Dedicated access

Expose the following routes on an opt-in HTTPS listener with its own mTLS client CA and a checker certificate for the registered Service DNS name. Only the router control workload receives a client certificate from this CA. The cluster restricts access to that workload. The relay has no access. Neither a health client certificate nor a management client certificate grants this capability. The listener has no action submission or per-actor operation access. Confirm the port, configuration variables, and NetworkPolicy with the cluster owner and record the approved interface in a dedicated OpenAPI document.

Require one `X-Astro-Server-Id` header matching the configured server and bind each guard request to the current Pod UID from the Downward API. Take the target Service from trusted registration and reject requests for another server or instance. Bound request sizes, RCON query durations, and connection concurrency. Return `Cache-Control: no-store`. Never expose player identities, administrator identities, action IDs, command payloads, or raw RCON errors on this listener.

| Proposed route | Behavior |
| --- | --- |
| `GET /v1/idle/observation` | Return the latest verified connected-player observation with its freshness metadata. Return `503` when the sample is unavailable, failed, or too old. |
| `PUT /v1/idle/guards/{attempt_id}` | Close admission for new checker actions and take a new player observation. Return the guard and its fresh empty observation only after both checks succeed. Repeating an attempt ID with the same binding returns its recorded outcome or current checking state. |
| `GET /v1/idle/guards/{attempt_id}` | Retrieve the recorded guard state and the original observation if available. A replay does not refresh that observation. |
| `DELETE /v1/idle/guards/{attempt_id}` | Release the matching guard after the router establishes it is safe to abandon or has reconciled the scale result. Repeated release of the same attempt is harmless. |

Use an opaque, unique ID from the router's durable idle-stop attempt. Bind it to the server ID, Pod UID, and expected game container start time. Reject a mismatched binding, overlapping attempt, connected player, or active work with distinct stable `409` reasons. Return `503` if required observations or storage are unavailable. An unavailable guard response never authorizes scaling. Use only the controller's dedicated internal capability for guard access, independent of the public API actor headers.

### Verified player observation

An observation returns `server_id`, `pod_uid`, `sample_epoch`, `sample_sequence`, `probe_started_at`, `observed_at`, `sample_age_ms`, and `players_present`. Use UTC RFC 3339 timestamps and measure elapsed age from the probe start with a monotonic clock at response time. Generate a new sample epoch on each checker process start. Advance the sequence on every completed attempt to sample players, including occupied results and failures before or during the RCON query. Repeated reads of a cached result preserve its epoch and sequence. An empty observation requires a successful complete `DSListPlayers` response with no player marked `inGame`. A failed or malformed query replaces any prior result with unavailable status. Do not infer emptiness from `playersInGame`, `/readyz`, missing results, or player history. If fresh statistics and the player list conflict, treat the observation as unavailable.

The router accepts only consecutive sequence values within one sample epoch for the registered server and current Pod, with probe start strictly after the current game container started and sample age at most 30 seconds. The router verifies the current instance in Kubernetes before and after the check. A repeated sample adds no idle time. A skipped or out-of-order sequence, epoch change, gap beyond the freshness limit, unverified observation, observed player, instance change, or new lifecycle request resets the idle interval. Discard out-of-order responses and start any new interval with a current verified empty observation. Start the final check only after the relay confirms that new joins are blocked and prior join attempts have drained or been rejected. A relay pause acknowledgement alone does not establish what happened to a join already forwarded to the game. The integrated SPEC must define that boundary and live testing must prove it.

### Guard and graceful stop

1. The router persists the attempt and pauses game admission for that server before requesting a guard. The checker uses one SQLite transaction to reject queued, dispatching, or sent work across all Unix and HTTPS actors and to register a `checking` guard. The transaction shares the boundary used by new action submission, so either the new command is accepted first and blocks the guard, or the guard wins and blocks new action submissions. Existing operation lookups and matching action replays remain available. A new action blocked by the guard returns a stable retryable unavailable result and is never queued. Define the API projection and retry behavior before implementation. The checker rejects the guard when a dispatched action may still be executing after a disconnect or checker restart and its outcome cannot be accounted for. An older terminal record alone does not indicate work is currently active.
2. After recording the guard, take a new, bounded RCON player observation for the final check. Do not use a sample cached before the guard request. Any player, probe error, or timeout prevents the guard from authorizing a stop. Failure or expiration of a `checking` attempt releases the action pause. A conditional store update moves only a still-current, unexpired attempt to `held` before replying. Keep the terminal outcome for the controller's retry window so a late probe or request replay cannot reactivate a cancelled attempt. Recheck the scope, sample freshness, relay acknowledgement, controller leadership, and current workload and lifecycle intent before submitting the normal graceful scale-to-zero operation. The guard does not issue an RCON shutdown or a Kubernetes write.
3. Keep a `held` guard in the per-server operation store across checker restarts in the same Pod. A stale observation or a replay from an earlier checker epoch cannot authorize a new scale submission. Keep the attempt and both admission pauses until the router reconciles the accepted scale or fences it so no delayed or concurrent submission can still take effect. On instance change, including a same-Pod game container restart, invalidate the observation and retain the attempt for scale reconciliation or fencing. A timer alone cannot release a guard that may have authorized a scale. Use a new attempt after recovering an expired observation. Bind releases to the original attempt and instance so a delayed release cannot affect a later attempt. If a guard or release response is lost, recover it with lookup or repeat the same request and binding. If a scale might still take effect, consult durable router state and Kubernetes before releasing either pause. Missing checker state alone cannot resolve an uncertain scale.
4. Cancel the tentative stop and restore admission when the final check fails, a player or administrative operation is detected, or new lifecycle intent supersedes the attempt before it can scale. Retry recovery from durable state after controller loss and keep the other servers' routes and stores independent. Stop through the existing graceful lifecycle while retaining the world PVC. Eligibility depends on all join paths using the guarded relay and all administrative writes reaching the guarded action queue. A deployment with a bypass or with an unverified guard recovery path cannot enable this capability.

The router and cluster SPECs must define a workload resource-version precondition or equivalent fence that rejects an outstanding scale from the abandoned attempt, including after a game restart within the same Pod. After fencing a scale that did not take effect, verify the current running instance before resuming relay admission and retry release against the original attempt if the checker was unavailable. If the scale was applied, reconcile the workload stop before resuming admission for the expected running instance. Require scale or fence evidence even after the game or Pod changes. If bounded retries cannot establish an outcome, surface the recovery state for operator resolution and suspend further automatic stops for that server. The runbook must cover resolving the old scale and restoring admission when the checker or its state cannot be recovered. Never infer release from a timeout or clear the state for another attempt.

### Verification for the proposal

- Exercise concurrent Unix and HTTPS submissions against guard acquisition with controlled clocks and a mock RCON server. Cover queued, dispatching, sent, and ambiguous outcomes, existing idempotent replays, expired checks, restart before and after persistence, wrong instance or attempt, lost replies, and delayed release.
- Test stale, repeated, malformed, conflicting, and failed empty observations and a player joining during the final check. Verify that a skipped occupied or failed probe and a checker epoch change reset the idle interval. Verify mTLS rejection for the existing health and management identities, server and Pod scope, bounded timeouts, and the absence of player or command details in responses. Run the checker Rust checks, validate the dedicated OpenAPI, and smoke-test the image with all listeners enabled.
- In isolated K3s, exercise relay pause and recovery, a racing management action, controller and checker replacement, and isolation of a second game. Inject response loss during guard acquisition, release, and scale. Keep an old scale pending through a same-Pod game container restart and verify that replacing the instance does not release admission before fencing or reconciliation. Verify both recovery outcomes, including a delayed fenced scale that Kubernetes rejects and an applied scale that removed the original Pod. Before enabling per server, record an actual saved progress marker, graceful stop, same-world restart and restored progress with a real game client. A save timestamp or a closed RCON connection alone cannot verify restoration.

## Source boundaries and verification

`src/monitor.rs` samples health, `monitor/fps.rs` keeps the FPS history and `monitor/save_log.rs` reads save events. `actions.rs` and `operations.rs` execute and store operations. `rcon.rs` talks to the game. `web.rs` serves the Unix socket and the management routes, `health_api.rs` serves the router health route and `internal_https.rs` holds the mutual TLS listeners. In future changes, incrementally move health decisions and operation policies into the pure domain and let use cases reach the RCON, SQLite, and HTTP adapters through ports. Run the existing tests for RCON communication, readiness decisions, duplicate operations, and recovery.

See the [RCON reference](rcon-reference.md) for commands and limitations by server build.

## Image publication

Publish `ghcr.io/astroneer-cluster/astro-checker` through GitHub Actions from this repository. Pull requests to main and pushes to main run Rust checks and native Linux amd64 and arm64 image builds without publishing. Start the default server with isolated writable state and confirm the Unix socket answers a readiness request without a live game.

A version tag such as `v0.1.0` on reviewed main history publishes that tag after both smoke tests and Rust checks pass. A manual build on main may publish `sha-<full commit>` for an image-only request. Verify the index digest, both platforms and their source revisions. Preserve existing version tags on retry and fail on conflicts or indeterminate registry errors. Report anonymous pull access separately.

For a release, publish English GitHub Release notes after image verification. Include operator-facing changes, tagged and digest-pinned pulls, source and verification links, and remaining limitations. Resume partial releases without duplicating or overwriting published artifacts. Publication does not deploy workloads.
