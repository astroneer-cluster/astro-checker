# astro-checker SPEC

## Runtime contract

`astro-checker serve` queries RCON over the loopback interface it shares with the game. It uses `CHECKER_SERVER_ID` to identify the server and reads the UDP port and RCON settings from the INI files in `CHECKER_CONFIG_DIR`. Set `CHECKER_SOCKET` to choose the API socket and `CHECKER_STATE_DIR` to choose the operation database directory. The existing Compose setup uses `run/checker.sock` on the host.

## API and health decisions

| Interface | Contract |
| --- | --- |
| `GET /status` · `GET /readyz` | `/status` reports the check timestamp, UDP binding, RCON response, world, and readiness. `/readyz` returns `200` when local state is `ready` and may temporarily continue to do so while consecutive failures are counted. |
| `GET /players` · `GET /saves` | Return the players in the current session and the list of saves. Return `503` when a verified response is unavailable. |
| `GET /rcon/statistics` · `GET /rcon/players` · `GET /rcon/saves` · `GET /rcon/commands` | Return full statistics, player history, saves, and the list of supported commands. |
| `POST /actions` · `GET /operations/{id}` · `GET /events` | Record operator requests as SQLite operations and provide operation results and SSE events. Action submissions require `Idempotency-Key`. |

See the [Unix socket OpenAPI reference](openapi.yaml) for request and response schemas.

## K3s health API

Set `CHECKER_HEALTH_LISTEN` to a TCP socket address to enable the separate HTTPS listener. The K3s Service uses TCP `8443`. When enabled, require `CHECKER_POD_UID` from the Downward API field `metadata.uid`, plus PEM files at `CHECKER_HEALTH_TLS_CERT_FILE`, `CHECKER_HEALTH_TLS_KEY_FILE`, and `CHECKER_HEALTH_CLIENT_CA_FILE`. The client CA issues certificates dedicated to router control health access. Require a valid client certificate during the TLS handshake. Reject startup if the enabled listener has incomplete configuration, invalid TLS material, or a bind failure.

The listener serves only `GET /status`, with `Cache-Control: no-store`. The initial response is available during game startup. It contains `server_id`, `pod_uid`, `world.name` when available, and `local.state`, `local.udp_bound`, `local.rcon_responded`, `local.reason`, `local.checked_at`, `local.probe_started_at`, and `local.sample_age_ms`. Timestamps use UTC RFC 3339. The probe start is captured before reading the game settings. Sample age measures monotonic milliseconds since that start, at response time. The timestamps and age are null before the first sample. The checker serves the latest observation with its age, and the router decides whether it qualifies for startup.

Run periodic health sampling independently of the serialized RCON action worker. A slow action must not prevent new samples from being published. The router requires a matching server ID and Pod UID, a probe started strictly after the current game container started, a sample age at most 30 seconds, `local.state=ready`, positive UDP and RCON results, and a nonblank world name.

Compose continues to use the Unix socket. The socket retains its response shapes and peer UID for administrative operations. Remote management access for `astro-api` is a subsequent increment.

See the [K3s health OpenAPI reference](openapi-k3s-health.yaml) for the HTTPS response schema.

## Source boundaries and verification

Currently, `src/monitor.rs` collects health data, `actions.rs` and `operations.rs` execute and store operations, and `rcon.rs` and `web.rs` handle external interfaces. In future changes, incrementally move health decisions and operation policies into the pure domain and let use cases reach the RCON, SQLite, and HTTP adapters through ports. Run the existing tests for RCON communication, readiness decisions, duplicate operations, and recovery.

See the [RCON reference](../../astroneeer-cluster/docs/rcon-reference.md) for commands and limitations by server build.
