# Local readiness and external reachability

The checker decides `ready` from inside the game's network namespace. It cannot tell whether a player on the internet reaches the server. This page explains why the two results are separate and how to check the external path.

## What each source can prove

| Source | What it proves |
| --- | --- |
| Bound game UDP port and a valid `DSServerStatistics` response | The game process answers. The checker uses both for `ready`. |
| Join with the official client from another network | The whole path works, including the firewall, the port mapping and the game build. |
| PlayFab `Client/GetCurrentGames` | The server is listed. A firewall can still block its UDP port. Microsoft lists this call among the removed legacy calls in the [2023 SDK notes](https://learn.microsoft.com/en-us/xbox/playfab/release-notes/2023#230320), so new code must not depend on it. |
| `CheckNetwork` of AstroTuxLauncher | The UDP path before the game starts. |
| Valve `A2S_INFO` | Nothing. The research of 2026-12-19 found no public evidence that the game supports it, and no other public UDP query for status, version or players. |

UDP has no connection setup. A successful `sendto()`, `nc -z -u` or `ping` does not show that the game answered. A timeout can mean filtering, packet loss or an open socket that sends no reply. Keep `external.state` at `unknown` until a client from outside has joined, and show the time of an old result. [udp(7)](https://man7.org/linux/man-pages/man7/udp.7.html)

## Launcher network check

With `CheckNetwork=true` in `launcher.toml`, [AstroTuxLauncher](https://github.com/birdhimself/AstroTuxLauncher/blob/b9529fd8b9178991dc6e48a7f66238d15ab71d48/utils/net.py#L180) checks the path before it starts the game. The Compose and K3s templates keep it `false`.

1. The launcher checks that the game port is free.
2. Local check: it sends a random value from the container to `PublicIP:Port` and waits for it on a temporary UDP socket. Without NAT loopback on the router, this check fails even when the external path works.
3. External check: it opens the socket again and asks a community service over HTTPS to send a UDP message. The service can fail on its own.
4. The game starts afterwards. The log line `Dedicated Server ready` marks the registration of a new PlayFab lobby.

The [community checker](https://astroservercheck.joejoetv.de/) also runs by hand. Use its result as a hint.

## Check a running server from outside

- Join `PUBLIC_IPV4:PORT` with the official client over a different internet connection and enter the world.
- If the join fails, watch the UDP traffic of the game port on the host. It shows whether requests arrive and replies leave.
- For your own UDP responder, stop the game first and use the same port and path. Allow only the address of the probe, compare a request ID in the reply, and stop the responder before the game starts.
