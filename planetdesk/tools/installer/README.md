# PlanetDesk host installer

Inno Setup 6 script that packages the single `planetdesk.exe` (controller plus
host body), registers the host service, opens the two host UDP ports, and cleans
everything up on uninstall.

## What it does

| Step | Detail |
|---|---|
| Files | `planetdesk.exe` into `%ProgramFiles%\PlanetDesk` |
| Service | `PlanetDeskHost` (LocalSystem, automatic start, restart on failure) registered by running `planetdesk.exe --install-service` |
| Session host | The service launches `planetdesk.exe --service-session` in the active console session with a duplicate of its own SYSTEM token (`SetTokenInformation(TokenSessionId)` + `CreateProcessAsUser`), and relaunches it after a crash, logon or session switch. Running it as SYSTEM is what lets it keep serving at the login screen, the lock screen and UAC prompts |
| Firewall | Inbound UDP `47820` (QUIC control/video) and `47822` (WebTransport), all profiles |
| Autostart | Writes the per-user `Run\PlanetDesk` value (`planetdesk.exe --minimized`) so the controller waits in the tray; the host body is the service's job |
| Uninstall | Stops and deletes the service, kills any leftover controller or host, removes both firewall rules and the Run value, then removes the app directory and `%ProgramData%\PlanetDesk` service log |

## Build

```powershell
cd planetdesk\rust
cargo build --release -p planetdesk-host

cd ..\tools\installer
.\build.ps1
```

`build.ps1` looks for `ISCC.exe` on `PATH` and in the usual Inno Setup 6
install locations. You can also compile manually:

```powershell
ISCC.exe planetdesk.iss
```

The output lands in `planetdesk\dist\installer\PlanetDesk-Setup-<version>.exe` (version from `rust/Cargo.toml` + `planetdesk.iss`, keep both in sync).

## Service CLI

The installer is only a wrapper around the host's own commands:

```powershell
planetdesk.exe --install-service     # register + start (needs admin)
planetdesk.exe --uninstall-service   # stop + delete (needs admin)
sc.exe query PlanetDeskHost               # inspect state
```

Service logs go to `%ProgramData%\PlanetDesk\service.log`. The host launched in
the user session keeps its usual `%LOCALAPPDATA%\PlanetDesk\host.log`, and as
SYSTEM it reads the account file from the most recently used user profile, so it
can authenticate before anyone signs in.

Stopping the service also terminates the session host it started. Disconnecting
a session (lock screen, RDP drop) does not: the host keeps serving that session
until another user session becomes active.

## Notes

- `PrivilegesRequired=admin`; the service must run as LocalSystem to open the
  secure window station (`winsta0\winlogon`) and the secure desktop.
- Nothing the remote phone or the tray starts runs as SYSTEM: the terminal
  shells and the sign-in browser page are launched with the console user's
  token (`WTSQueryUserToken` + `CreateEnvironmentBlock` +
  `CreateProcessAsUser`), which is what the service enables `SeTcbPrivilege`,
  `SeAssignPrimaryTokenPrivilege` and `SeIncreaseQuotaPrivilege` for. Before
  anyone signs in there is no user token, so opening a terminal is refused with
  "sign in to Windows to open a terminal".
- `ArchitecturesAllowed=x64compatible` needs Inno Setup 6.3 or newer.
- Installing over an existing installation stops the old service and any
  running host before replacing the exe.
- The Run key starts the controller only. The host body exists solely as the
  service's session child, so the two never fight over the UDP ports.
