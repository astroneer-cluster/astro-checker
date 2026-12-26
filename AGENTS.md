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
3. **Track the work in GitHub.** Open or update an issue in the owning repository. Link the SPEC and, when applicable, the parent orchestrator issue. Record the GitHub issue number before starting implementation. Follow the [project workflow](#github-project-issue-management) through closure.
4. **Implement and verify.** Work on a short-lived branch based on the current `main`. Follow the repository's TDD and Tidy First practices and run the applicable checks.
5. **Open a pull request.** Target `main`, link the tracking issue, and include verification steps and results.
6. **Obtain code review.** Have someone other than the author review the pull request. Address blocking findings and rerun the applicable checks.
7. **Merge.** Merge into `main` once the required review, CI checks, and branch protection conditions are satisfied.

### GitHub Project issue management

Use the [Astroneer Cluster board](https://github.com/orgs/astroneer-cluster/projects/3/views/1) and [priority table](https://github.com/orgs/astroneer-cluster/projects/3/views/2) throughout steps 3–7.

- **Register.** For cross-repository work, add the owning issue as a GitHub sub-issue of the parent in `astroneer-cluster/orchestrator`. Open orchestrator issues and sub-issues of project items are added automatically. Verify membership for every issue. Use the issue’s **Projects** menu to add standalone child-repository issues and any missing items to Astroneer Cluster.
- **Plan.** Set `Status` to `Todo` for new work. Set `우선순위` to P0, P1 or P2 in delivery order, with P0 first. A parent used only for tracking may omit priority. Record the next action and any blocking issue references in `다음 작업 및 선행 조건`.
- **Start and review.** Move active work to `In Progress`. Refresh the next action and dependencies at review, handoff or blockage. Use `Refs` in partial PRs. Reserve `Closes` for a PR that satisfies all acceptance criteria.
- **Finish.** Record the merged PR and verification evidence in the issue. Keep it open while required checks remain. Close it when accepted and verify that the project moves it to `Done`. On reopening, restore `Todo` or `In Progress` and update the next action.

## Repository Work and Verification

See `docs/PRD.md` for service requirements and `docs/SPEC.md` for contracts. When working in the parent workspace, also consult its `AGENTS.md` and `../astroneeer-cluster/docs/SPEC.md`.

Use the [astro-checker release skill](.agents/skills/astro-checker-release/SKILL.md) for English release notes and GitHub Packages image publication.

For assignments from the orchestrator involving game health, RCON, or the checker API, update this directory's source, tests, and documentation. If checker responses or state semantics change, tell the orchestrator what `astro-api` and `astro-router` need to update. Report changed files, contract changes, test results, and anything left unverified.

- Use TDD. Start with tests that reproduce health decisions, RCON boundary behavior, or command state transitions. Control dependencies outside the cluster with mock loopback responses.
- Apply Tidy First to separate file moves and deduplication from behavior changes. Work in small steps to preserve the existing `src/` modules and the contracts of standard entry points.
- Use DDD to model readiness, worlds, players, and command operations in the checker's own terms. Use Clean Architecture to separate state transitions and use cases from RCON, SQLite, and Axum adapters.
- Use design patterns where they clarify what may change or what to test. For example, use the Adapter pattern for RCON or persistence to limit how much use cases depend directly on external interfaces. Choose the level of abstraction the problem requires.
- Apply Clean Code to make timeouts and uncertainty about command delivery or execution outcomes explicit. Keep passwords, raw authentication data, and arbitrary console input out of APIs and logs.
- Keep the Unix socket usable. When changing the HTTPS listeners, verify the permission boundary between the management and read-only health endpoints.
- Check formatting, tests with the lockfile, Clippy, and the Docker image build.
