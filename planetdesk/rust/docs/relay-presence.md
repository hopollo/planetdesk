# Device presence and WebRTC signaling on the relay

Why the apps stopped using Firestore, how the relay took over, and what to watch
when it breaks.

## Why

Firestore's free tier bills daily reads and writes, and a heartbeat that runs
while a PC is simply switched on burns them around the clock: one document write
per PC per minute, one list read per controller. A handful of machines exhausts
the daily quota, and an exhausted quota breaks pairing for everyone with no
obvious message.

The relay (`crates/relay`) already existed for internet assistance, costs one
open TCP socket per connected PC, and does no storage outside its own state
file. Moving presence and signaling there keeps Firestore out of the hot path
entirely. Firebase Auth stays: Google sign-in and ID tokens are unchanged, and
the relay verifies the token itself instead of trusting a document.

## What stays on Firebase

- Google sign-in and the resulting ID token (`crates/account` on the PC,
  `app/lib/core/account.dart` on the phone).
- Nothing else. No Firestore reads or writes happen in any program; the
  `firestore` modules in `crates/account`, `crates/client` and the host are gone,
  and the phone talks to `crates/client/src/devices.rs` through FFI instead of
  the Firestore REST API.

## Wire protocol

Newline-delimited JSON over TCP, port `47821` (the same number LAN discovery
uses on UDP, so the two never collide). The types live in `crates/core/src/relay.rs`
so the relay, host and controller cannot drift.

| Direction | Message | Meaning |
|---|---|---|
| client → relay | `Auth { id_token }` | Proves the account; the relay verifies the RS256 token against Google's published keys. |
| relay → client | `Authed { uid }` | Everything after this is scoped to `uid`. |
| host → relay | `Publish { device }` | This PC is online. It stays online exactly as long as this socket lives. |
| relay → host | `Renamed { id, name }` | A name typed elsewhere; the host adopts and persists it. |
| controller → relay | `Subscribe` | Send the device list now, and again on every change. |
| relay → controller | `Devices { list }` | The whole list, each row carrying `info` plus `online` and `last_seen`. |
| controller → relay | `Dial { device_id }` | Pair me with one of *my* online devices. |
| relay → controller | `Found { peer }` | The host's routing handle. |
| both | `Signal { to, data }` | Opaque blob. Only the offer and the answer ever travel here. |
| either | `Leave` | Drop my registration and rooms. |

The relay is a blind router: the assistance code and the session bytes never
reach it. After the data channel opens, both sides send `Leave` and the session
runs peer to peer.

## Host side (`crates/host/src/cloud.rs`)

One thread, one current-thread tokio runtime, one long-lived connection:

1. Adopt the session written by the account window; refresh the token with
   `spawn_blocking` if it is about to expire.
2. `Auth`, then wait up to 20 s for `Authed { uid }` and check that the uid is
   the one on disk. A mismatch is a hard failure, never a silent fallback.
3. `Publish` with the stable nine-digit device id (`assist::id()`), the computer
   name, the OS, the LAN address, the WebTransport certificate hash, and the
   MAC/broadcast pair when Wake-on-LAN is enabled.
4. Select loop: `Signal` spawns `answer_offer_sink` behind a `Semaphore(8)`;
   `Renamed` is written to settings and state; `Left` or a closed socket ends
   the link and the loop reconnects with 2 s → 60 s backoff.
5. `republish()` wakes the notifier immediately when a setting changes, so a
   rename or a Wake-on-LAN toggle shows up on the phone without waiting for a
   timer. A 300 s clock re-authenticates on token change and re-links on uid
   change.

`answer_offer_sink` builds the peer connection, sets the offer, creates the
answer, waits for non-trickle ICE gathering (10 s warning), sends
`Signal { to, data: { answer } }`, filters data channels by the `planetdesk`
label on its own task (never inside `on_data_channel`, where the peer-connection
lock is held), waits for the channel to open, and hands it to
`server::spawn_session`.

## Controller side (`crates/client/src/remote.rs`, `crates/desktop/src/app.rs`)

The client's two doors share one negotiation helper (`negotiate`): connect,
`Auth` + `Dial` (or `Lookup` for an attended code), `Found`, offer, answer,
channel open, `Leave`.

The desktop window runs the list on a second thread with the same shape as the
host's presence: one connection, `Subscribe`, then every pushed `Devices`. A
sign-in, a sign-out or a rename calls `wake_device_list()`, which bumps a watch
epoch: the open link is dropped (a signed-out link would keep pushing the old
account's devices) and the loop re-reads the session at once. There is no
polling anywhere: a PC that never changes costs one idle socket.

Devices are keyed by `id`, not by address, so a card stays the same PC after a
DHCP lease change or a reboot. A LAN-only card has an empty `id` and therefore
no remote credentials: the direct path is all it has, which is exactly right.

## Phone side (`crates/client/src/devices.rs`, `app/lib/core/relay_devices.dart`)

The Android app reuses the same Rust client through FFI instead of
reimplementing the protocol in Dart:

1. `pd_devices_start(relay, uid, id_token)` starts a subscription thread with
   its own current-thread runtime.
2. Dart polls `pd_devices_poll` once a second. It returns the newest snapshot
   only when the sequence changed, so an idle account costs no JSON decode and
   no widget rebuild.
3. `pd_devices_set_token` re-authenticates in place when Firebase rotates the
   token; `pd_devices_rename` and `pd_devices_forget` ride the same socket.
4. A tapped card passes its `relayId` to `pd_device_dial`, which keeps the
   direct QUIC path first and falls back to relay-signaled WebRTC only when the
   LAN address does not answer.

`DeviceSync` maps the pushed list into `DeviceStore`, matching rows by relay id
or address, and drops `cloud` rows the relay no longer returns. LAN discovery
still adds local cards; those keep working without an account.

## Configuration

| Variable | Used by | Meaning |
|---|---|---|
| `PD_RELAY` | host, desktop, client | Relay address, `host` or `host:port`. Unset means LAN only. |
| `PD_RELAY_BIND` / `PD_RELAY_PORT` | relay | Listen address, defaults `0.0.0.0:47821`. |
| `PD_RELAY_STATE` | relay | Registry state file, so offline PCs still list after a restart. |
| `PD_FIREBASE_PROJECT` | relay | Project whose Google keys verify tokens. Unset refuses every `Auth`. |
| `PD_RELAY_TLS_CERT` / `PD_RELAY_TLS_KEY` | relay | Certificate chain and key so browsers can use `wss://` on the main port. Without both files the relay stays plain TCP and logs that the browser transport is unavailable. |
| `PD_RELAY_WS_PORT` / `PD_RELAY_WS_BIND` | relay | Extra plain-WebSocket listener (bind defaults to `127.0.0.1:47822`) for a reverse proxy that terminates TLS. |
| `PD_RELAY_WS_TLS_PORT` | relay | Dedicated TLS-WebSocket listener when the certificate should not share the main port. |
| `PD_RELAY_TLS_MUX` | relay | `0` stops TLS sniffing on the main port, for deployments where a proxy owns the certificate. |
| `PD_TURN_URL` / `PD_TURN_USERNAME` / `PD_TURN_CREDENTIAL` | host | Opt-in TURN, for symmetric NATs. |

## Browser transport

The website cannot open a raw TCP socket, so the same process also accepts
browsers. A TLS ClientHello on the main port is sniffed and handed to a
WebSocket endpoint; anything else stays on the plain JSON protocol, so PCs keep
using `47821` unchanged. Control messages are the JSON above; once `Dial` pairs
a PC the relay negotiates WebRTC, and every binary WebSocket frame carries the
same session bytes the native client sends.

```
PD_RELAY_TLS_CERT=/etc/relay/fullchain.pem
PD_RELAY_TLS_KEY=/etc/relay/privkey.pem
```

Two deployment shapes are supported and both are unit-tested
(`one_port_serves_browsers_over_tls_and_pc_clients_over_plain_tcp`, plus the
browser transport tests in `crates/relay/src/ws.rs`):

1. The relay owns the certificate and browsers connect to the main port over
   `wss://`. This needs a certificate for a name that resolves to the server and
   a TCP port a browser can actually reach. Only ports open end to end work; on
   the OVH box that is `22` and `47821`, so `443`/`80` need a firewall change
   before anything can listen there.
2. A reverse proxy terminates TLS and forwards to `PD_RELAY_WS_PORT`. The
   WebSocket upgrade has to survive the proxy (Caddy, nginx and Cloudflare do
   this by default); the relay then sees plain WebSocket traffic on loopback.

Either way the website needs the resulting URL in
`PUBLIC_PLANETDESK_RELAY_URL`, and a page served over HTTPS cannot open
`ws://`.

### The deployed shape

`tools/vps-deploy.sh` writes `relay.env` and only enables TLS when
`~/certs/relay.crt` and `~/certs/relay.key` exist. On the VPS those files come
from Caddy, which already holds a Let's Encrypt certificate for
`51.75.128.71.sslip.io`; `tools/tls-from-caddy.sh` copies it as root and
installs a daily timer so a renewal restarts the relay with the new
certificate. Until that has run once the relay logs "TLS is not available for
the browser transport" and browsers cannot connect at all, because `443` and
`80` are closed at the OVH firewall and only `47821` is reachable from the
internet.

Without root there is a third shape that needs no firewall change and no
certificate on the relay: a Cloudflare tunnel to the loopback WebSocket
listener.

```
cloudflared tunnel --url http://127.0.0.1:47822
```

Cloudflare terminates TLS and gives back an `https://<name>.trycloudflare.com`
URL; the browser endpoint is the same host over `wss://`. Quick tunnels are
ephemeral (a new name on every restart), so this is for a demo or a bridge
until a named tunnel or the certificate above is in place. Verified end to end
with the real bundle: auth, device list and a live 1080p H.264 stream through
the relay.

## Failure modes worth knowing

- **The website list stays empty and the phase turns to an error**: the browser
  cannot reach the WebSocket. Check the certificate, the port, and that an HTTPS
  page is not pointed at `ws://`.
- **Relay refuses `Auth`**: the token is stale or `PD_FIREBASE_PROJECT` is
  wrong. The host logs the message and backs off; it never retries in a loop.
- **`Dial` answers "not available"**: the PC is signed in but its presence
  socket is down, or the device belongs to another account. uid isolation is
  enforced in the relay and unit-tested there.
- **STUN unreachable**: gathering times out after 10 s and the offer is sent
  without server-reflexive candidates. On a symmetric NAT with no TURN
  configured the data channel will not open; set the TURN variables.
- **Certificate hash mismatch**: WebTransport is only the fallback for browsers;
  the PC-to-PC path ignores it.

## Testing

- `crates/relay` unit tests cover uid isolation, rename/forget, offline
  retention and the line-length bound.
- `crates/core/src/relay.rs` covers address normalization and id validation.
- `crates/client/src/remote.rs` covers credential validation and that the message
  tags match the relay's (a rename would otherwise break pairing silently).
- `crates/client/src/devices.rs` covers the snapshot shape Dart parses, duplicate
  suppression, and credential gating.
- `mod loopback` in the same file opens a real TCP socket and asserts the
  framing survives a round trip.
