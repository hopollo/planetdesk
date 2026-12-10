# Firebase setup (accounts + device sharing)

PlanetDesk uses a Firebase project for the two things a direct QUIC session
cannot do on its own: knowing **who** you are, and showing the **same device
list** on every phone. LAN and direct sessions never touch Firebase: they
connect straight to the host. Only the optional WebRTC transport uses Firestore,
as a one-shot offer/answer mailbox (section 5).

Everything goes through Firebase's public REST APIs (`identitytoolkit`,
`securetoken`, `firestore`) because the official FlutterFire plugins need
Windows symlink support (Developer Mode) at build time. Google Sign-In runs in
native Kotlin (`play-services-auth`), which needs no Flutter plugin.

## 1. Console steps (once)

1. **Project**: create or reuse one (`PlanetDesk`).
2. **Authentication > Sign-in method**: enable **Google**. Optionally enable
   **Email/Password** and **Anonymous** (the app offers "Continue as guest").
3. **Project settings > Your apps > Add app > Android**
   - Package name: `net.planetdesk.planetdesk`
   - SHA-1: run `node tools\firebase-config.mjs --sha1` to print the fingerprint
     of this machine's debug keystore (currently
     `98:47:C4:F1:F0:E3:19:2A:B9:2B:61:52:2A:05:96:D4:04:BB:82:B6`).
     Release builds are signed with the same key for now (`android/app/
     build.gradle.kts` uses `signingConfigs.debug`), so one fingerprint covers
     both; add the release fingerprint once a real keystore exists.
4. **Authentication > Sign-in method > Google > Web SDK configuration**:
   the **Web client ID** (`<id>.apps.googleusercontent.com`) is what Dart hands
   to `GoogleSignInOptions.requestIdToken`. Without it there is no ID token and
   no Firebase session.
5. **Firestore Database**: create it, then paste the rules from section 4.

## 2. Local config

Either drop `google-services.json` into `planetdesk/app/android/app/`, or pass the
three values directly:

```powershell
# from google-services.json
node tools\firebase-config.mjs

# or by hand
node tools\firebase-config.mjs --project planetdesk-1234 --key AIza... --client 123-abc.apps.googleusercontent.com
```

Both write `planetdesk/app/firebase.env` (gitignored):

```
PD_FIREBASE_PROJECT=...
PD_FIREBASE_API_KEY=...
PD_GOOGLE_CLIENT_ID=...
```

Build and install through the wrapper, which refuses to ship a build whose
values did not reach the binary:

```powershell
powershell -File tools\build-app.ps1 -Install -Serial <device>
```

It passes `--dart-define-from-file=firebase.env`, then unzips `libapp.so` and
checks the project id is really compiled in. Use `-AllowUnconfigured` to build
without Firebase (the Account tab then shows what is missing and sign-in stays
hidden).

## 3. What each value is used for

| Value | Used by | Failure symptom if wrong |
| --- | --- | --- |
| `PD_FIREBASE_PROJECT` | Firestore REST paths | 403 / `PERMISSION_DENIED` |
| `PD_FIREBASE_API_KEY` | identitytoolkit + securetoken | `API key not valid` |
| `PD_GOOGLE_CLIENT_ID` | `requestIdToken` on Android | `no_client_id`, or no ID token |
| SHA-1 in the console | Google Play Services | `sign_in_failed` / `INVALID_IDP_RESPONSE` |

The app maps these into readable messages on the Account tab instead of showing
raw codes (`lib/core/account.dart`, `_friendly`).

## 4. Firestore rules

Devices live under `users/{uid}/devices/{docId}`, one document per host:

```
rules_version = '2';
service cloud.firestore {
  match /databases/{database}/documents {
    match /users/{uid} {
      allow read, write: if request.auth != null && request.auth.uid == uid;
      match /devices/{device} {
        allow read, write: if request.auth != null && request.auth.uid == uid;
        match /signal/{session} {
          allow read, write: if request.auth != null && request.auth.uid == uid;
        }
      }
    }
  }
}
```

Only the owning account can see its own devices.

## 5. WebRTC remote access (outside the LAN)

WebTransport needs a routable address, so the browser controller also supports
WebRTC. The browser cannot reach the host to negotiate directly, so Firestore
acts as a short-lived mailbox:

```
users/{uid}/devices/{sanitizedAddress}/signal/{sessionId}
  offer:       string   browser SDP (all ICE candidates already gathered)
  offer_type:  string   "offer"
  state:       string   "offer" then "answer"
  created_at:  integer  epoch millis
  answer:      string   host SDP, written by the host
  answer_type: string   "answer"
  answered_at: integer  epoch millis
```

1. The signed-in browser creates `signal/{sessionId}` with its non-trickle
   offer.
2. The host polls the subcollection once a second with its own ID token,
   creates the answer, waits for ICE gathering, then writes `answer` into the
   same document.
3. The browser's `onSnapshot` receives the answer, sets it as the remote
   description, and the `planetdesk` data channel opens. It carries exactly the
   same framed stream as WebTransport, so authentication and the session loop
   are unchanged.
4. Both sides delete the document; the host also sweeps unanswered offers and
   answered sessions older than two minutes.

STUN defaults to `stun:stun.l.google.com:19302`. A host behind a symmetric NAT
needs a TURN relay, configured through the environment before starting the
host (values are intentionally not written to Firestore):

```powershell
$env:PD_TURN_URL = "turn:turn.example.com:3478"
$env:PD_TURN_USERNAME = "planetdesk"
$env:PD_TURN_CREDENTIAL = "..."
cargo run --release -p planetdesk-host
```

`PD_TURN_URL` accepts a comma-separated list (`turn:host:3478,turns:host:5349`).
The browser bundle uses the same STUN default; pass `iceServers` to
`PlanetDeskClient` to point it at the same TURN server.

## 6. What the app does with it

| Screen | Behaviour |
| --- | --- |
| Account tab | Google / guest / email sign-in, sign-out, session restored on launch |
| After sign-in | pulls the cloud device list and pushes the local one automatically |
| Account tab > Sync | manual re-sync, reports how many devices came from the cloud |
| Device list | merged local + cloud hosts, each still opened by direct address |
| Device list presence | re-reads the cloud list every 30 s while visible; a host is shown online only when `last_seen` is under 90 s old |

Document shape:

```
users/{uid}/devices/{sanitizedAddress}
  name:       string   "GROS-PC"
  address:    string   "192.168.1.10:47820"
  os:         string   "windows"
  online:     boolean
  last_seen:  integer  epoch millis of the host's last heartbeat
  updated_at: integer  epoch millis
```

Presence is a host heartbeat, not a stored flag. A signed-in `planetdesk-host`
rewrites `online: true` and `last_seen` every 30 seconds with its own ID token,
and writes `online: false` when the host exits cleanly (tray Quit). Controllers
ignore the flag on its own: a PC is online only when `online` is true **and**
`last_seen` is less than 90 seconds old, so a power cut or crash turns the
device offline within roughly two heartbeats. `updated_at` stays as the
last-write-wins stamp and is the fallback for documents written before
`last_seen` existed.

## 7. Known limits

- Presence is heartbeat-based, not push-based: an unclean host exit leaves
  `online: true` on disk and only the 90-second `last_seen` window clears it.
  Console-mode hosts (`--console`) are expected to be killed, so they rely on
  the same window rather than the clean-shutdown write.
- The session is stored in the app's private files directory
  (`planetdesk/files` channel, `filesDir`), not in secure storage; it is an ID
  token plus refresh token, which is what Firebase expects apps to keep.
- The REST client refreshes ID tokens with the stored refresh token. Revoking a
  user in the console makes the next refresh fail, and the app signs out on the
  next launch.
- Firestore documents are written one by one on push; a user with dozens of
  hosts would want a batched `:commit` call instead.
