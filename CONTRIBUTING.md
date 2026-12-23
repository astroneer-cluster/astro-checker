# Contributing to astro-checker

Contributions to game readiness, RCON operations, the Unix socket API, and internal K3s endpoints are welcome. See the [requirements](docs/PRD.md), [service contract](docs/SPEC.md), and [repository workflow](AGENTS.md#delivery-workflow).

## Plan the change

1. Agree on the scope and acceptance criteria, then document them in the SPEC. Open or update an [issue](https://github.com/astroneer-cluster/astro-checker/issues). For a bug, include the checker and game build versions, reproduction steps, and expected and observed behavior. Use synthetic data when sharing logs or configuration.
2. Link the SPEC in the issue. Coordinate changes to readiness or management responses with `astro-router`, `astro-api`, and the cluster maintainers. Update the relevant OpenAPI document when an interface changes.
3. Create a short-lived branch from the latest `main`. For behavior changes, start with a failing test and keep refactoring separate.

## Verify locally

From the repository root on Linux, use the Rust version in the [Dockerfile](Dockerfile) with the Rustfmt and Clippy components installed.

```sh
cargo fmt --check
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
docker build -t astro-checker:local .
```

Use mock loopback RCON responses and temporary sockets and databases. For readiness changes, cover UDP binding, RCON failures, and recovery. For API changes, exercise the affected Unix socket or HTTPS interface and verify that read-only health access cannot submit actions. Use disposable instances for integration checks and keep RCON passwords, private keys, and world saves out of issues, logs, and commits.

## Submit for review

Open a pull request against `main` and link the issue and SPEC. Summarize contract changes and record commands and results, including any checks you could not run. Request review from someone other than the author and address blocking findings before merging. Contributions to this repository's original work are covered by the [MIT license](LICENSE).
