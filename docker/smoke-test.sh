#!/usr/bin/env bash
set -euo pipefail

image=${1:?Provide the checker image reference}
container=$(docker run --detach --network none \
    --tmpfs /checker:uid=1000,gid=1000,mode=0700 \
    --env CHECKER_SERVER_ID=smoke \
    --env CHECKER_SOCKET=/checker/checker.sock \
    "$image")

cleanup() {
    if [[ $1 != 0 ]]; then
        docker logs "$container" >&2 || true
    fi
    docker rm --force "$container" >/dev/null || true
}
trap 'cleanup "$?"' EXIT

for attempt in {1..30}; do
    status=0
    result=$(docker exec "$container" /usr/local/bin/astro-checker health 2>&1) || status=$?
    if [[ $status == 1 && $result == 'astro-checker: server is not ready' ]]; then
        # The health subcommand reached /readyz and received the expected unready response.
        docker stop --time 10 "$container" >/dev/null
        [[ $(docker inspect --format '{{.State.ExitCode}}' "$container") == 0 ]]
        echo 'Checker answered on its Unix socket and shut down cleanly.'
        exit 0
    fi
    if [[ $(docker inspect --format '{{.State.Running}}' "$container") != true ]]; then
        break
    fi
    sleep 1
done

printf 'Checker did not report the expected unready state over its Unix socket. Last health check: %s\n' "$result" >&2
exit 1
