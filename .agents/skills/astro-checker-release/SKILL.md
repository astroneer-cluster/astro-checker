---
name: astro-checker-release
description: Prepare English astro-checker release notes and publish or resume its GitHub Release and Linux Docker image in GitHub Packages. Use for astro-checker release, notes-only, or image-only requests.
---

# Release Astro Checker

Use the `astroneer-cluster/astro-checker` checkout and specify `-R astroneer-cluster/astro-checker` in GitHub CLI commands that select a repository. The package is `ghcr.io/astroneer-cluster/astro-checker`. Follow the [repository guidelines](../../../AGENTS.md) and [image publication contract](../../../docs/SPEC.md#image-publication).

## Select the release

Check the worktree and origin, fetch main and tags, and resolve the intended reviewed commit on `origin/main`. Verify its Rust and native container checks. Preserve unrelated local work.

Use the requested version when given. Otherwise reuse a version already in progress for the same commit. For a new release, start with the [Cargo version](../../../Cargo.toml) prefixed with `v`. If that version has shipped and main has advanced, select the next version using the scope of the changes and the latest stable release. If the commit already has a published release, verify and return it.

Inspect the tag, package, and GitHub Release before publishing. Draft English notes from the changes since the previous release and their merged pull requests. For a notes-only request or dry run, return the draft and flag any image details that still need verification. An explicit image-only request can dispatch the image workflow on `main` and verify the resulting `sha-<full commit>` tag.

## Build and verify the versioned image

Use the [image workflow](../../../.github/workflows/image.yml) to build and publish. For a new version, create an annotated tag on the verified source commit and push only that tag. When the tag already resolves to that commit, find the existing workflow run and resume from its last verified result. Preserve existing tags, images, and authored notes on retries. Treat registry authentication and connection errors as unknown state. Stop if a published artifact resolves to a different commit.

```sh
repo=astroneer-cluster/astro-checker
git tag -a "$tag" "$sha" -m "astro-checker $tag"
git push origin "refs/tags/$tag"
gh run list -R "$repo" --workflow image.yml --event push --commit "$sha" \
  --json databaseId,headBranch,headSha,status,conclusion
```

Select the run for the intended tag and commit. Use `gh run watch RUN_ID -R "$repo" --exit-status` and inspect the Rust checks, both native smoke tests, and the publication job. Retry failed jobs after diagnosing the cause and determining whether the image already exists. If the image was published, verify it and resume the notes.

Record the final OCI index digest for the version tag. Verify the expected source revision for each of Linux amd64 and arm64 using the workflow's publication output or direct registry inspection. Record the result of an anonymous pull from a clean Docker config. If the package requires authentication, explain the access requirement. Wait for a verified versioned image before publishing release notes.

## Publish the notes

Use English even when the request is in Korean. Describe operator-visible changes, configuration or state migration, versioned and digest-pinned pull commands, platforms, source and workflow links, and verification limits. For the checker, explain the shared game network namespace, separate socket and SQLite state directories, and the distinction between local readiness and a verified game-client join. List only implemented endpoints and capabilities. [Checker runtime and API](../../../docs/SPEC.md)

```sh
gh release create "$tag" -R "$repo" --verify-tag --title "astro-checker $tag" --notes-file "$notes"
```

For a prerelease add `--prerelease`. Verify the tag, published English body, and URL with `gh release view`. Record the release URL, image tag and digest, workflow, pull result, and any remaining verification in the tracking issue. Release publication leaves deployment decisions with the operator.
