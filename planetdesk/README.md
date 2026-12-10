# PlanetDesk

A remote desktop app for phones/tablets controlling PCs - built from scratch with
**Flutter** (UI) and **Rust** (transport, host agent, protocol).
See `docs/planetdesk-architecture.md` for the design and the feature set.

## Layout

```
planetdesk/
  rust/            cargo workspace
    crates/protocol  protobuf schema (prost) shared by host and controller
    crates/core      framing, video packetization, session config
    crates/host      Windows host agent (capture -> encode -> transport)
    crates/relay     signaling hub (room create/join, signal relay)
    crates/cli       headless controller for smoke tests
  app/             Flutter app (android, ios, windows, macos, linux)
  ../docs/         analysis + architecture
```

## Quick start

```powershell
# terminal 1 - host agent
cd planetdesk\rust
cargo run -p planetdesk-host

# terminal 2 - headless controller smoke test
cargo run -p planetdesk-cli -- 127.0.0.1:47820

# terminal 3 - signaling hub
cargo run -p planetdesk-relay
```

```powershell
cargo test -p planetdesk-core     # framing + packetization tests
cd ../app && flutter run -d windows
```

## Power control and Wake-on-LAN

Shutdown, restart and sleep are allowed by default for account-verified controllers.
Turn off "Allow power control" in the host window to refuse them; `--allow-power`
still forces them on for older setups.

```powershell
cargo run -p planetdesk-host -- --allow-power
```

From a session the phone can shut down, restart or sleep the PC immediately, or arm
a timer for 15/30/60/120 minutes. `minutes == 0` cancels a pending timer, whatever
action it carried. The host keeps the timer across disconnects and reports the
deadline to every connected controller, so the UI can show the remaining time.

Waking a sleeping PC needs the NIC MAC address and the subnet broadcast, which the
host publishes in its relay presence entry. The device list offers **Wake on LAN**
for an offline device that has a published MAC. The PC must also have Wake-on-LAN
enabled in firmware and in the adapter's driver settings - the app can only send
the magic packet.

## Peer updates

The host and the controller compare versions as soon as a session's
capabilities arrive. When they differ, the newer side offers its cached
`setup\PlanetDesk-Setup.exe` (the installer copies itself there), and the
session asks once per device and version whether to apply it. A downgrade is
never offered.

* Updating the remote PC uploads this build's setup to
  `%ProgramData%\PlanetDesk\update`, where the host checks the folder, the
  `.exe` extension, the SHA-256 and that the version is strictly newer before
  it starts the installer with `/VERYSILENT`. The controller then reconnects
  every 3 seconds for up to 3 minutes.
* Updating this PC downloads the host's setup into
  `%LOCALAPPDATA%\PlanetDesk\update`, verifies size and hash, and runs it
  through the shell's `runas` verb, so Windows shows its normal consent
  prompt. The installer reopens the controller when it finishes.

A five-minute `%LOCALAPPDATA%\PlanetDesk\resume.json` reopens the session if
the controller restarts mid-update. A build installed without the cached setup
can still be updated by a newer controller, but cannot offer its own setup, and
older builds have no version field and are ignored.

## Status

| Phase | Scope | State |
|---|---|---|
| P0 | workspace, protocol, framing, packetizer, TCP control echo, signaling hub | done |
| P1 | capture + H.264 encode + decode loop (done, TCP), QUIC transport, Flutter texture | in progress |
| P2 | quality controls, multi-monitor, clipboard, gamepad, stats | planned |
| P3 | files, terminal, privacy screen, draw, virtual keys | planned |
| P4 | accounts, relay/TURN, hole punching, QR pairing | accounts and the WebRTC data-channel relay are done (direct QUIC first, relay when the LAN address fails); TURN, hole punching and QR pairing planned |
| P5 | macOS/Android hosts, virtual display driver | planned |

Peer-to-peer updates between two Windows installs are done; see **Peer
updates** above.
