# astro-checker

[![Image build](https://github.com/astroneer-cluster/astro-checker/actions/workflows/image.yml/badge.svg?branch=main)](https://github.com/astroneer-cluster/astro-checker/actions/workflows/image.yml)
[![Release](https://img.shields.io/github/v/release/astroneer-cluster/astro-checker)](https://github.com/astroneer-cluster/astro-checker/releases)
[![Docker image](https://img.shields.io/badge/GHCR-astro--checker-2496ED?logo=docker&logoColor=white)](https://github.com/astroneer-cluster/astro-checker/pkgs/container/astro-checker)
[![Platforms](https://img.shields.io/badge/platforms-linux%2Famd64%20%7C%20linux%2Farm64-555)](https://github.com/astroneer-cluster/astro-checker/pkgs/container/astro-checker)
[![GitHub issues](https://img.shields.io/github/issues/astroneer-cluster/astro-checker)](https://github.com/astroneer-cluster/astro-checker/issues)
[![License](https://img.shields.io/github/license/astroneer-cluster/astro-checker)](https://github.com/astroneer-cluster/astro-checker/blob/main/LICENSE)
[![Sponsor](https://img.shields.io/badge/Sponsor-%E2%9D%A4-ea4aaa?logo=githubsponsors)](https://github.com/sponsors/smallmiro)

A Rust service that checks Astroneer dedicated server health and runs administrative operations. It shares the game server's network namespace and determines local readiness by checking the game UDP port binding and loopback RCON response. Verify external game connectivity separately.

The checker serves its full API over a Unix socket. On K3s, two optional mutual TLS listeners serve health to `astro-router` and management calls to `astro-api`. The checker records administrative requests and results in SQLite and streams status and operation updates over SSE.

## Running and verifying the checker

[Install the server](https://github.com/astroneer-cluster/astroneeer-cluster/blob/main/docs/guides/dedicated-server.md#create-and-start-a-project) first. Then run these commands from its directory, such as `~/.astroneer/servers/astroneer-main`. The checker reads the game's `Engine.ini` and `AstroServerSettings.ini` from `/config`. The user who installed the server needs read access to them and write access to `run` and `checker-data`.

```sh
docker compose --project-name "$(basename "$PWD")" -f compose.yml -f compose.checker.yml up -d
curl --unix-socket run/checker.sock http://localhost/status
curl --unix-socket run/checker.sock http://localhost/readyz
```

`astro-checker serve` starts the checker process, and `astro-checker health` checks `/readyz` on the same socket. Compose runs `health` as the container health check. The [SPEC](docs/SPEC.md) covers status queries, player and save lists, and supported RCON operations.

The Unix and management status responses summarize occupied FPS samples for the last hour. To display a save timestamp, point `CHECKER_GAME_LOG` at a trusted read-only event file using the [documented format](docs/SPEC.md#gameplay-performance-history). Without that source, `last_saved_at` is null.

For K3s, enable the mutually authenticated HTTPS status listener for `astro-router` with `CHECKER_HEALTH_LISTEN`. Configure the Pod UID, server certificate chain and key, and dedicated router client CA before starting the checker. See the [K3s health API contract](docs/SPEC.md#k3s-health-api). For authenticated `astro-api` calls, enable the separate [K3s management listener](docs/SPEC.md#k3s-management-api).

## Swagger API reference

- [Unix socket API](docs/openapi.yaml) covers readiness, RCON queries and actions, operation results, and SSE.
- [K3s HTTPS health API](docs/openapi-k3s-health.yaml) covers the router's status endpoint and mutual TLS.
- [K3s HTTPS management API](docs/openapi-k3s-management.yaml) covers HTTPS access for the API workload, delegated permissions, and persistent game actions.

Run [Swagger Editor](https://swagger.io/docs/open-source-tools/swagger-editor/#docker) locally to browse an OpenAPI 3.1 document.

```sh
docker run --rm -p 127.0.0.1:8080:80 docker.swagger.io/swaggerapi/swagger-editor:next-v5
```

Open `http://localhost:8080` and choose **File → Import File** for the standalone Unix socket and HTTPS health documents. To resolve the management reference from the editor, use **File → Import URL** with the management YAML served alongside the Unix socket YAML. Swagger Editor renders the Unix socket contract. To send requests over the socket, run these commands from the server directory.

```sh
curl --unix-socket run/checker.sock http://localhost/rcon/commands
curl --no-buffer --unix-socket run/checker.sock http://localhost/events
```

## Development checks

Run these commands from this repository.

```sh
cargo fmt --check
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
docker build -t astro-checker:local .
```

- See the [PRD](docs/PRD.md) for requirements and acceptance criteria.
- See [AGENTS.md](AGENTS.md) for development practices and verification scope.

## Contributing and license

Read the [contribution guide](CONTRIBUTING.md) to report an issue, verify a change, or open a pull request.

The original work in this repository is available under the [MIT license](LICENSE).
