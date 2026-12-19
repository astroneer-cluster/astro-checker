# astro-checker Development Guidelines

The Git remote is `git@github.com:astroneer-cluster/astro-checker.git`. Manage issues, commits, and pushes for this crate in this repository.

## Trunk-Based Development

Trunk-Based Development is the default workflow for this repository.

- Use `main` as the trunk. Integrate small, independently verifiable changes frequently and aim to integrate at least daily during active work.
- Base each short-lived branch on the current `main` and target `main` in its pull request. Aim to merge within two days, including review, and retire the branch after integration.
- Run the applicable repository checks before integrating and follow the repository's branch protection and CI requirements.
- For cross-repository changes, coordinate the integration order with the orchestrator and keep each intermediate state compatible.

[Trunk-Based Development guide](https://trunkbaseddevelopment.com/)

## Delivery Workflow

Use these steps for every repository change.

1. **Brainstorm.** Agree on the goal, scope, approach, and acceptance criteria.
2. **Record the SPEC.** Document expected behavior, deliverables, acceptance criteria, and dependencies before implementation.
3. **Track the work in GitHub.** Open or update an issue in the owning repository. Link the SPEC and, when applicable, the parent orchestrator issue. Record the GitHub issue number before starting implementation.
4. **Implement and verify.** Work on a short-lived branch based on the current `main`. Follow the repository's TDD and Tidy First practices and run the applicable checks.
5. **Open a pull request.** Target `main`, link the tracking issue, and include verification steps and results.
6. **Obtain code review.** Have someone other than the author review the pull request. Address blocking findings and rerun the applicable checks.
7. **Merge.** Merge into `main` once the required review, CI checks, and branch protection conditions are satisfied.

## Repository Work and Verification

See `docs/PRD.md` for service requirements and `docs/SPEC.md` for contracts. When working in the parent workspace, also consult its `AGENTS.md` and `../astroneeer-cluster/docs/SPEC.md`.

For assignments from the orchestrator involving game health, RCON, or the checker API, update this directory's source, tests, and documentation. If checker responses or state semantics change, tell the orchestrator what `astro-api` and `astro-router` need to update. Report changed files, contract changes, test results, and anything left unverified.

- Use TDD. Start with tests that reproduce health decisions, RCON boundary behavior, or command state transitions. Control dependencies outside the cluster with mock loopback responses.
- Apply Tidy First to separate file moves and deduplication from behavior changes. Work in small steps to preserve the existing `src/` modules and the contracts of standard entry points.
- Use DDD to model readiness, worlds, players, and command operations in the checker's own terms. Use Clean Architecture to separate state transitions and use cases from RCON, SQLite, and Axum adapters.
- Use design patterns where they clarify what may change or what to test. For example, use the Adapter pattern for RCON or persistence to limit how much use cases depend directly on external interfaces. Choose the level of abstraction the problem requires.
- Apply Clean Code to make timeouts and uncertainty about command delivery or execution outcomes explicit. Keep passwords, raw authentication data, and arbitrary console input out of APIs and logs.
- Keep the Unix socket usable. When adding the cluster API, verify the permission boundary between management and read-only health endpoints.
- Check formatting, tests with the lockfile, Clippy, and the Docker image build.
