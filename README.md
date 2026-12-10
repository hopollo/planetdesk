# PlanetDesk

Control your Windows PC from your phone, tablet or browser.

- **Website and browser client:** https://www.hopollo.fr/planetdesk
- **Windows download:** [latest release](https://github.com/hopollo/planetdesk/releases/latest/download/PlanetDesk-Setup.exe)
- **Android:** Google Play (closed testing for now)
- **Privacy policy:** https://www.hopollo.fr/planetdesk/privacy

## How it works

1. Install PlanetDesk on your Windows PC and sign in with Google.
2. Sign in with the same Google account on your phone or on the website.
3. Your PCs appear in the list. Tap one to connect.

Sessions go through the PlanetDesk relay, or directly when the phone and the PC
are on the same network. The direct path is pinned to the PC's certificate,
which the PC publishes through your account.

## Repository layout

```
planetdesk/
  app/     Flutter app (Android, Windows)
  rust/    Cargo workspace
    crates/protocol  wire format shared by host and clients
    crates/core      framing and video packetization
    crates/host      Windows host (capture, encode, input)
    crates/client    client library used by the app (FFI)
    crates/relay     relay server (presence, signaling, tunneling)
    crates/account   Google / Firebase sign-in
  web/     browser client (WebCodecs)
  tools/   installer, relay deployment scripts
docs/      Firebase setup
```

## Building

Host (Windows, GNU toolchain from `rust-toolchain.toml`):

```powershell
cd planetdesk\rust
cargo build --release -p planetdesk-host
cd ..\tools\installer
.\build.ps1 -SkipHostBuild   # needs Inno Setup 6
```

Android app:

```powershell
cd planetdesk\app
flutter build apk --release --dart-define-from-file=firebase.env
```

Sign-in needs your own Firebase project. Put its values in
`planetdesk/app/firebase.env` and `planetdesk/host-oauth.env` (both ignored by
git). See `docs/firebase-setup.md`.

Relay (Linux):

```bash
cd planetdesk/rust
cargo build --release -p planetdesk-relay
```

## License

[GNU AGPL-3.0](LICENSE). You can use, study, change and share PlanetDesk for
free. If you distribute a modified version, or run one as a network service,
you must publish its source under the same license.
