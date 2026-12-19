# astro-checker PRD

## Goal

Let operators check each game server's local readiness, active world, players, and saves, and retrieve the results of RCON administrative commands. The checker runs in the same Pod or Docker network namespace as the game.

## Requirements

| ID | Requirement | Acceptance criteria |
| --- | --- | --- |
| C-1 | Determine local health from the UDP port binding and an authenticated RCON response. | Distinguish startup from consecutive failures. Report the check timestamp and the individual UDP and RCON results. |
| C-2 | Report game status, players, and saves. | Show currently connected players and connection history separately. Return the active world and the list of saves. |
| C-3 | Accept defined administrative commands as operations and record their results. | Return the existing operation when a request key is reused. Record `unknown` when the execution outcome cannot be verified. |
| C-4 | Let `astro-api` and `astro-router` access the checker over the internal K3s network. | `astro-api` uses the authorized management API, and `astro-router` uses read-only health endpoints. Direct connections from outside the cluster are blocked. |

C-1 through C-3 are implemented over the Unix socket. The checker implements the read-only router health listener for C-4. The K3s deployment and remote management access for `astro-api` are separate increments. Verify external client connectivity through PlayFab registration and an actual game connection.
