# ASTRONEER dedicated server RCON API

Tests on ASTRONEER Dedicated Server `1.47.12.0` verified JSON responses for `DSServerStatistics`, `DSListPlayers`, and `DSListGames`. The tests ran in a temporary instance of `ghcr.io/birdhimself/astroneer-server:latest` with no external network access or published ports. The server responded to repeated statistics queries over both TCP connections, and saving a temporary world produced an entry in the save list. Assigning a category also adds a name with no connection history to the player list. Its GUID is an empty string until the player first joins. [AstroTuxLauncher data model](https://github.com/birdhimself/AstroTuxLauncher/blob/b9529fd8b9178991dc6e48a7f66238d15ab71d48/astro/dedicatedserver.py#L326), [AstroneerRconClient response specification](https://github.com/Esinko/AstroneerRconClient/blob/db0b842aab6bd5376fb816f193c3c33ec6c03d7d/README.md)

## DSServerStatistics

The test server returned all of the following fields.

| Information | RCON fields | Interpretation |
| --- | --- | --- |
| Server identity and version | `build`, `serverName`, `serverURL`, `ownerName` | `build` is the running game version. `serverURL` is the configured or reported connection address. Test external client connectivity separately. |
| Concurrent players and limits | `playersInGame`, `playersKnownToGame`, `maxInGamePlayers`, `playerActivityTimeout` | `playersInGame` is the current connection count. `playersKnownToGame` is the number of players the game remembers. The inactivity timeout is in seconds. |
| Active world and elapsed time | `saveGameName`, `secondsInGame` | Active save name and elapsed time in the game. Check Docker status for container uptime. |
| Game server frame rate | `averageFPS` | Average frame rate reported by the server. It can be low just after initialization or when nobody is connected, so readiness needs more than this value. |
| Access and gameplay policies | `hasServerPassword`, `isEnforcingWhitelist`, `creativeMode`, `isAchievementProgressionDisabled` | Indicates whether the server requires a password, enforces the allowlist, uses Creative Mode, and disables achievement progression. Password presence is a boolean. |

## DSListPlayers and DSListGames

| Command | Response and fields | Use |
| --- | --- | --- |
| `DSListPlayers` | A `playerInfo` array. Each entry has `playerGuid`, `playerName`, `playerCategory`, `inGame`, and `index`. | Includes player history and players added by name. Filter by `inGame=true` for currently connected players. Use `playerGuid` to kick a player. |
| `DSListGames` | `activeSaveName` and a `gameList` array. Save entries contained `name`, `date`, `bHasBeenFlaggedAsCreativeModeSave`, `bHasBeenFlaggedAsGlitchwalkersSave`, and `bHasBeenFlaggedAsMegatechSave`. | Shows the active world and list of saves. The `date` value is a `YYYY.MM.DD-HH.MM.SS` string. The checks on K3s showed UTC. |

In the initial test world, `activeSaveName` was `SAVE_1` and `gameList` was empty. Check the active world name separately from the list of saves written to disk. [Launcher player and save models](https://github.com/birdhimself/AstroTuxLauncher/blob/b9529fd8b9178991dc6e48a7f66238d15ab71d48/astro/dedicatedserver.py#L345), [Save list and date reference](https://haptic.gg/support/games/astroneer/console-commands)

## Information used by the checker

- `/status` provides the server name and version, active world, current and maximum player counts, average FPS, password presence, and allowlist status. The checker calculates the current player count from `DSListPlayers` and falls back to `playersInGame` from the statistics response if it cannot read the player list.
- `/players` returns the ID, name, and role of connected players. `/saves` returns the active world and the name, date, and Creative Mode, Glitchwalkers, and Megatech flags for each save. Since v0.2.0, `/status` also returns `fps_history` for the last hour with players and `last_saved_at`, which is null without a [save log](SPEC.md#gameplay-performance-history).
- CPU usage, memory use, container logs, and external UDP reachability are unavailable from these three RCON responses. If you add them to the operations interface, collect them from Docker metrics and [external connection tests](external-checks.md). On K3s, `astroctl doctor --context NAME --performance SERVER` checks CPU, UDP errors, external latency and temperature.

A separate test connected the Rust checker and AstroTuxLauncher's RCON client to the same temporary instance at the same time. The server continued answering statistics queries from both. PlayFab registration and Steam joins were verified later on K3s. [Record](https://github.com/astroneer-cluster/astroneeer-cluster/issues/5)

## Checker RCON API

Connect to `~/.astroneer/servers/<id>/run/checker.sock` under the default [installation home](https://github.com/astroneer-cluster/astroneeer-cluster/blob/main/docs/SPEC.md). Use `localhost` for the HTTP `Host` value. Processes with socket access can make read requests. The checker accepts action requests from the socket owner's UID or the root UID.

| RCON command | Checker API |
| --- | --- |
| `DSServerStatistics` | `GET /rcon/statistics` |
| `DSListPlayers` | `GET /rcon/players` |
| `DSListGames` | `GET /rcon/saves` or `GET /saves` |
| `DSSaveGame` | `POST /actions` with `{"type":"save_world"}` or `{"type":"save_world","name":"Backup"}` |
| `DSLoadGame` | `POST /actions` with `{"type":"load_world","name":"SAVE_1"}` |
| `DSNewGame` | `POST /actions` with `{"type":"create_world","name":"New World","mode":"standard"}` |
| `DSKickPlayerGuid` | `POST /actions` with `{"type":"kick_player","player_id":"<connected player's GUID>"}` |
| `DSSetPlayerCategoryForPlayerName` | `POST /actions` with `{"type":"set_player_category","player_name":"Player Name","category":"whitelisted"}` |
| `DSSetDenyUnlisted` | `POST /actions` with `{"type":"set_whitelist","enabled":true}` |
| `DSServerShutdown` | `POST /actions` with `{"type":"shutdown_server"}` |

- `GET /rcon/commands` also returns the command-to-API mapping. The JSON fields in read responses use snake case, such as `server_url` and `player_guid`. The checker returns `503` if there is no recent check result to query.
- The `name` parameter for `save_world` is optional. Giving a new name can save the game under that name and change the active world's save name. If only an existing save's timestamp changes, record the result as `unknown` because an autosave can cause the same change.
- The `category` for `set_player_category` accepts `unlisted`, `whitelisted`, `blacklisted`, `admin`, `pending`, or `owner`. The `kick_player` action requires the GUID of a player confirmed to be connected.
- `set_player_category` finds a player by name, and the game reads that name as ASCII only. On `1.47.12.0` a Korean name created a new entry `???`, and the entry of the player did not change. For a server on Kubernetes, use `astroctl admin SERVER PROFILE --context NAME --apply` to make such a player an admin.
- Save names and player names in management commands can be up to 128 bytes in UTF-8. They can contain letters, digits, interior spaces, underscores, hyphens, and periods.
- The `create_world` action defaults to `standard` mode and also accepts requests for `glitchwalkers` and `megatech`. On dedicated server `1.47.12.0`, running `DSNewGame` caused the game process to exit under Wine `10.19` and `11.20`. DLC world creation also remains unverified. If the checker cannot confirm the world name after the request, the operation is `unknown`.
- The `shutdown_server` action requests shutdown of the game process. A successful operation confirms that RCON stopped listening. The image's launcher and the Compose restart policy may start the game again.

Run the following commands from the server directory as an authorized user.

```bash
key=$(cat /proc/sys/kernel/random/uuid)
curl -i --unix-socket run/checker.sock http://localhost/actions \
  -H 'Content-Type: application/json' -H "Idempotency-Key: $key" \
  -d '{"type":"set_whitelist","enabled":true}'

operation_id='25f7c4a1-7bc6-4de0-8f0a-d4dd6dbf252a' # Use the operation_id from the response
curl --unix-socket run/checker.sock "http://localhost/operations/$operation_id"
curl -N --unix-socket run/checker.sock http://localhost/events
```

A new request returns `202` with `operation_id`, `state`, and a relative lookup URL in `status_url`. Resending the same request as the same user with the same key returns `200` and the existing operation ID. Reusing the key with a different request returns `409`. Invalid JSON or arguments return `400`. A process with socket access but no action permission receives `403`. If the server is unready or the queue is full, the checker returns `503`. An operation starts in `queued` and ends in `succeeded`, `failed`, `unknown`, or `cancelled`. A state of `dispatching` means the checker is preparing to send the command. A state of `sent` means the checker sent it. Receive `operation.updated` events at `/events` and retrieve the final result after reconnecting with `GET /operations/{id}`. The checker does not automatically resend commands when it cannot verify whether it sent them.

Tests on the temporary server used the API to save and load worlds, change player categories, toggle the allowlist, and request shutdown. The tests also verified SSE operation events, the rejection of actions from another UID, and reuse of an operation ID after restarting the checker. The real server rejected a kick request for a disconnected GUID. Mock RCON tests verified kicking a connected GUID and updating the player list.

## Verification of other console commands

Public community references also list `DSRenameGame`, `DSDeleteGame`, `DSBackupSaveGames`, `DSSetSaveGameInterval`, `DSSetBackupSaveGamesInterval`, `DSSetActivityTimeout`, `DSSetPassword`, `DSSetPlayerCategoryGuid`, `DSSetPlayerCategoryIdx`, `DSCreativeMode`, and detailed creative settings. The tested build produced no confirmed response or requested state change for these commands. Another test on 2026-12-25 with a real player tried `DSSetPlayerCategoryGuid`, `DSSetPlayerCategoryIdx` and `DSSetPlayerCategory` in six forms and had the same result. The references classify `DSTravel*` as client commands. The `/rcon/commands` endpoint returns the commands implemented for dedicated server management. [AstroneerRconClient command comparison](https://github.com/Esinko/AstroneerRconClient/blob/db0b842aab6bd5376fb816f193c3c33ec6c03d7d/README.md#L105), [AstroTuxLauncher RCON implementation](https://github.com/birdhimself/AstroTuxLauncher/blob/b9529fd8b9178991dc6e48a7f66238d15ab71d48/astro/rcon.py#L177)
