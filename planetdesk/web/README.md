# @planetdesk/web

Browser-only controller for PlanetDesk. It speaks the same wire protocol as the
native client: WebTransport on UDP **47821** with one reliable bidirectional
stream carrying `[kind:1][len:4 BE][payload]` frames (control protobuf, H.264
Annex-B video, interleaved 16-bit PCM audio). A WebRTC data channel can carry
the same stream when the PC is not reachable on the LAN.

No framework imports, no Node APIs. Any page can load it:

```ts
import { PlanetDeskClient } from '@planetdesk/web';

const client = new PlanetDeskClient({
	address: '192.168.1.10:47820', // as published by the host
	certHashHex: '<64 hex chars from Firestore webtransport_cert_hash>',
	authToken: firebaseIdToken, // the host checks this belongs to its account
	canvas: document.querySelector('canvas')!
});
await client.connect();
await client.requestControl(); // fullscreen + pointer lock + Keyboard Lock
```

`address` is the host's normal QUIC address (`host:47820`). The client swaps the
port to `47821`; a custom port is used verbatim.

### Remote access over WebRTC

Pass `transport: 'webrtc'` and a signaling implementation. The client creates an
ordered, reliable data channel labelled `planetdesk`, gathers ICE candidates,
and hands the non-trickle offer to `signal.sendOffer`. It then waits for the
host's answer via `signal.waitAnswer` and reuses the same framing, protobuf,
video, audio and input code:

```ts
const client = new PlanetDeskClient({
	address: '192.168.1.10:47820',
	certHashHex: '', // not used by the WebRTC transport
	transport: 'webrtc',
	signal: {
		async sendOffer(offer) {
			const id = crypto.randomUUID();
			await setDoc(doc(db, 'users', uid, 'devices', deviceId, 'signal', id), {
				offer: offer.sdp,
				offer_type: offer.type,
				state: 'offer',
				created_at: Date.now()
			});
			return id;
		},
		async waitAnswer(id, abort) {
			return await new Promise((resolve, reject) => {
				const stop = onSnapshot(doc(db, 'users', uid, 'devices', deviceId, 'signal', id), (snap) => {
					const sdp = snap.data()?.answer;
					if (!sdp) return;
					stop();
					resolve({ type: 'answer', sdp });
				}, reject);
				abort?.addEventListener('abort', () => {
					stop();
					reject(new DOMException('aborted', 'AbortError'));
				});
			});
		}
	},
	authToken: firebaseIdToken,
	canvas: document.querySelector('canvas')!
});
```

The host polls `users/{uid}/devices/{deviceId}/signal` with its own ID token and
publishes the answer, so the Firestore rules and document shape live in
`docs/firebase-setup.md`. STUN defaults to `stun:stun.l.google.com:19302`; pass
`iceServers` to add a TURN server (the host reads `PD_TURN_*` environment
variables).

### Relay transport (the website)

`transport: 'relay'` is what the public site uses: no address, no certificate
hash, no Firestore. The page only needs the relay URL, the account device id and
a way to get a fresh Firebase ID token. The relay lists the account's PCs, pairs
the browser with the one that was picked, and video, audio and input then travel
over the negotiated WebRTC data channel.

```ts
const client = new PlanetDeskClient({
	transport: 'relay',
	relayUrl: 'wss://relay.example/',
	deviceId: device.id, // from the relay device list
	getAuthToken: () => user.getIdToken(), // the host re-checks this token
	canvas: document.querySelector('canvas')!,
	clientName: 'PlanetDesk web'
});
```

`RelayDeviceList` keeps the list current: create it with the same URL and token
getter and it calls `onDevices` every time the relay pushes a change.

The relay has to accept `wss://` from a browser, which means a certificate and a
port reachable from the internet. `crates/relay` sniffs TLS on its main port, so
browsers and PCs share one port; `rust/docs/relay-presence.md` documents the
deployment shapes and environment variables.

## Requirements

- Chromium-based browser (Chrome/Edge 97+, including WebCodecs and
  `serverCertificateHashes`). WebRTC works in more browsers, but H.264 decoding
  still needs WebCodecs, so Chrome/Edge is the supported target.
- Secure context (`https://` or `http://localhost`) for WebTransport and pointer
  lock. A page served over plain HTTP on a LAN IP will not work. WebRTC itself
  does not need `serverCertificateHashes`, only a secure context for input.
- The host must publish `webtransport_cert_hash` next to its address. The
  certificate is self-signed, valid 13 days, and regenerated automatically when
  fewer than 2 days remain. When it rotates, the hash in Firestore changes and
  old links stop pinning.

## API

| Member | Purpose |
| --- | --- |
| `connect()` | Opens the session, sends `Hello` + `CaptureDescribe`, then requests H.264 60 fps. |
| `disconnect()` | Closes the stream, releases input/audio. |
| `requestControl()` | Call from a click: fullscreen, pointer lock, keyboard lock. |
| `setAudio(enabled)` / `setMuted(muted)` | Host microphone-free system audio. |
| `requestKeyframe()` | Forces an IDR after a decode error. |
| `onState(cb)` | Phase, resolution, codec, RTT, FPS, gamepad, pointer lock. |
| `parseHostAddress`, `webTransportUrl`, `certHashBytes` | Address and hash helpers. |

Input works without pointer lock (absolute mouse), but relative mouse (FPS
games) needs pointer lock. Keyboard uses Windows set-1 scancodes matching
`app/lib/core/scancodes.dart`; gamepads map standard W3C button/axis ordering to
XInput bits.

## Development

```sh
npm install
npm run proto     # regenerate src/descriptor.ts from the Rust .proto
npm run typecheck
npm run dev       # http://localhost:5173 with the manual connect form
npm run build     # emits dist/ (tsc, per-module ESM)
npm run bundle    # emits bundle/planetdesk-web.js with protobufjs inlined
```

The demo form asks for address, certificate hash and an optional Firebase ID
token. For a real deployment the SvelteKit route fills these from the signed-in
user's Firestore device list.

## Not implemented

- File transfer (`file*` messages) and clipboard sync.
- Window capture selection; the client always asks for display 0.
- HEVC/AV1: the endpoint requests H.264 only, and `H264Sink` maps any host codec
  name to a supported `avc1` profile.
