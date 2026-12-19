# astro-checker SPEC

## Runtime contract

`astro-checker serve` queries RCON over the loopback interface it shares with the game. It uses `CHECKER_SERVER_ID` to identify the server and reads the UDP port and RCON settings from the INI files in `CHECKER_CONFIG_DIR`. Set `CHECKER_SOCKET` to choose the API socket and `CHECKER_STATE_DIR` to choose the operation database directory. The existing Compose setup uses `run/checker.sock` on the host.

## API and health decisions

| Interface | Contract |
| --- | --- |
| `GET /status` · `GET /readyz` | `/status` reports the check timestamp, UDP binding, RCON response, world, and readiness. `/readyz` returns `200` when local state is `ready` and may temporarily continue to do so while consecutive failures are counted. |
| `GET /players` · `GET /saves` | Return the players in the current session and the list of saves. Return `503` when a verified response is unavailable. |
| `GET /rcon/statistics` · `GET /rcon/players` · `GET /rcon/commands` | Return full statistics, player history, and the list of supported commands. |
| `POST /actions` · `GET /operations/{id}` · `GET /events` | Record operator requests as SQLite operations and provide operation results and SSE events. `Idempotency-Key` is required. |

Before marking a newly started server ready, the router verifies that `/status` belongs to the expected server and reflects a check after the current game instance started. It also requires `local.state=ready`, `udp_bound=true`, `rcon_responded=true`, and a nonempty `world.name`.

The current operations API uses the Unix socket peer UID. When adding an internal HTTPS or authenticated HTTP interface for K3s, grant management permissions to `astro-api` and read-only health permissions to `astro-router`. Preserve the existing Unix socket contract.

## Source boundaries and verification

Currently, `src/monitor.rs` collects health data, `actions.rs` and `operations.rs` execute and store operations, and `rcon.rs` and `web.rs` handle external interfaces. In future changes, incrementally move health decisions and operation policies into the pure domain and let use cases reach the RCON, SQLite, and HTTP adapters through ports. Run the existing tests for RCON communication, readiness decisions, duplicate operations, and recovery.

See the [RCON reference](../../astroneeer-cluster/docs/rcon-reference.md) for commands and limitations by server build.
