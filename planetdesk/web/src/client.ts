// PlanetDesk browser controller.
//
// Transport: WebTransport on UDP 47822 with the same reliable framed stream as
// the native QUIC client (one bidirectional stream, `[kind][len BE][payload]`).
// The self-signed host certificate is pinned by SHA-256, so no CA or TLS
// warning is involved.
import { PcmPlayer } from './audio.js';
import {
	FrameReader,
	KIND_AUDIO,
	KIND_CONTROL,
	KIND_FILE,
	KIND_VIDEO,
	decodeAudioPayload,
	decodeVideoPayload,
	encodeFrame
} from './framing.js';
import { InputController } from './input.js';
import { decodeEnvelope, encodeEnvelope, type EnvelopeBody, type EnvelopeMessage } from './protobuf.js';
import { openRelaySession, type RelayWire } from './relay.js';
import { H264Sink } from './video.js';

export interface ConnectOptions {
	/** Direct host address, e.g. `192.168.1.10:47820`. Not used by the relay. */
	address?: string;
	/** Lowercase or uppercase hex SHA-256 of the host's WebTransport certificate. */
	certHashHex?: string;
	/**
	 * `relay` (WebSocket through the relay, what the website uses),
	 * `webtransport` (same-LAN) or `webrtc` (Firestore-signaled). Defaults to
	 * `webtransport` so existing callers keep their behaviour.
	 */
	transport?: TransportKind;
	/** TLS WebSocket endpoint of the relay, e.g. `wss://relay.example/`. */
	relayUrl?: string;
	/** Stable account device id of the PC to dial. */
	deviceId?: string;
	/** Returns a fresh Firebase ID token; preferred over `authToken`. */
	getAuthToken?: () => Promise<string>;
	/**
	 * Signaling for the WebRTC transport. The page owns Firebase, so the client
	 * only needs this narrow interface rather than a Firebase dependency.
	 */
	signal?: WebRtcSignal;
	/** Override the ICE servers used by the WebRTC transport. */
	iceServers?: RTCIceServer[];
	/** Firebase ID token; the host checks it belongs to its own account. */
	authToken?: string;
	canvas: HTMLCanvasElement;
	clientName?: string;
	fps?: number;
	bitrateKbps?: number;
	/** Play host system audio. Defaults to true; needs a user gesture to start. */
	audio?: boolean;
	onState?: (state: ClientState) => void;
	onError?: (error: Error) => void;
}

export type TransportKind = 'relay' | 'webtransport' | 'webrtc';

export interface RtcSessionDescriptionLike {
	type: 'offer' | 'answer';
	sdp: string;
}

/**
 * Firestore-backed signaling supplied by the page. `sendOffer` writes the
 * non-trickle offer under the signed-in user's device and resolves with the
 * document id; `waitAnswer` resolves when the host publishes its answer.
 */
export interface WebRtcSignal {
	sendOffer(offer: RtcSessionDescriptionLike): Promise<string>;
	waitAnswer(sessionId: string, signal?: AbortSignal): Promise<RtcSessionDescriptionLike>;
	/** Best-effort cleanup of the signal document. */
	close?(sessionId: string): Promise<void>;
}

export type ClientPhase = 'idle' | 'connecting' | 'connected' | 'closed' | 'error';

export interface ClientState {
	phase: ClientPhase;
	address: string;
	rttMs: number;
	fps: number;
	width: number;
	height: number;
	codec: string;
	audio: boolean;
	gamepad: string;
	pointerLocked: boolean;
}

const DEFAULT_FPS = 60;
const DEFAULT_BITRATE_KBPS = 12_000;
const CAPTURE_DISPLAY = 0;
const DEFAULT_ICE_SERVERS: RTCIceServer[] = [{ urls: 'stun:stun.l.google.com:19302' }];
/** The host only forwards a data channel with this exact label. */
const DATA_CHANNEL_LABEL = 'planetdesk';

export function parseHostAddress(address: string): { host: string; port: number } {
	let value = address.trim();
	value = value.replace(/^https?:\/\//i, '').replace(/\/.*$/, '');
	// IPv6 literals need their brackets preserved.
	const ipv6 = value.match(/^\[([^\]]+)\](?::(\d+))?$/);
	if (ipv6) {
		return { host: ipv6[1]!, port: Number(ipv6[2] ?? 47822) || 47822 };
	}
	const lastColon = value.lastIndexOf(':');
	if (lastColon > -1 && value.indexOf(':') === lastColon) {
		const host = value.slice(0, lastColon);
		const port = Number(value.slice(lastColon + 1));
		return { host, port: Number.isFinite(port) && port > 0 ? port : 47822 };
	}
	return { host: value, port: 47822 };
}

/** The native QUIC port is 47820; WebTransport listens one above it. */
export function webTransportUrl(address: string): string {
	const { host, port } = parseHostAddress(address);
	const target = port === 47820 ? 47822 : port;
	const hostPart = host.includes(':') ? `[${host}]` : host;
	return `https://${hostPart}:${target}/`;
}

export function certHashBytes(hex: string): Uint8Array {
	const clean = hex.trim().replace(/[: \t]/g, '').toLowerCase();
	if (clean.length !== 64 || !/^[0-9a-f]+$/.test(clean)) {
		throw new Error('certificate hash must be 64 hex characters (SHA-256)');
	}
	const out = new Uint8Array(32);
	for (let i = 0; i < 32; i += 1) out[i] = Number.parseInt(clean.slice(i * 2, i * 2 + 2), 16);
	return out;
}

export class PlanetDeskClient {
	private readonly options: Required<
		Pick<ConnectOptions, 'fps' | 'bitrateKbps' | 'audio' | 'clientName'>
	> &
		ConnectOptions;
	private transport: WebTransport | null = null;
	private peer: RTCPeerConnection | null = null;
	private channel: RTCDataChannel | null = null;
	private relay: RelayWire | null = null;
	/** The ID token the relay accepted; the host checks the same token. */
	private sessionAuthToken = '';
	private signalAbort: AbortController | null = null;
	private signalSessionId: string | null = null;
	private writer: WritableStreamDefaultWriter<Uint8Array> | null = null;
	private writeChain: Promise<void> = Promise.resolve();
	private reader: ReadableStreamDefaultReader<Uint8Array> | null = null;
	private frameReader = new FrameReader();
	private video: H264Sink | null = null;
	private audio: PcmPlayer | null = null;
	private input: InputController | null = null;
	private seq = 0;
	private pingTimer = 0;
	private statsTimer = 0;
	private decodedAtWindowStart = 0;
	private closed = false;
	private failed = false;
	private lastKeyframeAt = 0;
	private captureRequested = false;
	private state: ClientState;
	private listeners = new Set<(state: ClientState) => void>();

	constructor(options: ConnectOptions) {
		this.options = {
			fps: DEFAULT_FPS,
			bitrateKbps: DEFAULT_BITRATE_KBPS,
			audio: true,
			clientName: browserName(),
			...options
		};
		this.state = {
			phase: 'idle',
			address: options.address ?? options.deviceId ?? '',
			rttMs: 0,
			fps: 0,
			width: 0,
			height: 0,
			codec: '',
			audio: false,
			gamepad: '',
			pointerLocked: false
		};
		this.video = new H264Sink({
			canvas: options.canvas,
			onKeyframeRequest: () => this.requestKeyframe(),
			onError: (error) => this.fail(error),
			onSize: (width, height) => this.patchState({ width, height })
		});
		if (this.options.audio) this.audio = new PcmPlayer();
		this.input = new InputController({
			canvas: options.canvas,
			send: (body) => this.send(body),
			onGamepad: (connected, id) => this.patchState({ gamepad: connected ? id : '' })
		});
	}

	onState(listener: (state: ClientState) => void): () => void {
		this.listeners.add(listener);
		listener(this.state);
		return () => this.listeners.delete(listener);
	}

	get currentState(): ClientState {
		return this.state;
	}

	async connect(): Promise<void> {
		if (this.transport || this.peer || this.relay) {
			throw new Error('client is already connected');
		}
		this.patchState({
			phase: 'connecting',
			address: this.options.address ?? this.options.deviceId ?? ''
		});
		const transport = this.options.transport ?? 'webtransport';
		if (transport === 'relay') {
			await this.connectRelay();
		} else if (transport === 'webrtc') {
			await this.connectWebRtc();
		} else {
			await this.connectWebTransport();
		}

		this.input?.attach();
		await this.audio?.resume().catch(() => undefined);

		this.decodedAtWindowStart = performance.now();
		this.patchState({ phase: 'connected' });
		this.startTimers();

		// Same order as the native client: identify, then ask what to capture.
		this.send({
			hello: {
				client_name: this.options.clientName,
				client_version: 'web-0.1.0',
				role: 0,
				session_id: '',
				auth_token: this.sessionAuthToken || (this.options.authToken ?? '')
			}
		});
		this.send({ captureDescribe: {} });
		if (transport === 'webtransport') void this.readLoop();
	}

	private async connectWebTransport(): Promise<void> {
		if (typeof WebTransport === 'undefined') {
			throw new Error('WebTransport is not available in this browser');
		}
		if (!this.options.address || !this.options.certHashHex) {
			throw new Error('WebTransport needs the host address and certificate hash');
		}
		const url = webTransportUrl(this.options.address);
		const hash = certHashBytes(this.options.certHashHex);

		let transport: WebTransport;
		try {
			transport = new WebTransport(url, {
				serverCertificateHashes: [{ algorithm: 'sha-256', value: hash.buffer as ArrayBuffer }],
				allowPooling: false
			});
			await transport.ready;
		} catch (error) {
			this.patchState({ phase: 'error' });
			throw new Error(`WebTransport handshake failed: ${errorMessage(error)}`);
		}
		this.transport = transport;
		this.closed = false;

		const stream = await transport.createBidirectionalStream();
		this.writer = stream.writable.getWriter();
		this.reader = stream.readable.getReader();
		void transport.closed
			.catch(() => undefined)
			.then(() => this.handleClosed('transport closed'));
	}

	/**
	 * The website's only transport: one TLS WebSocket to the relay. The relay
	 * authenticates the account, pairs this tab with one of its own PCs, and
	 * tunnels the session frames over a WebRTC data channel it negotiates.
	 */
	private async connectRelay(): Promise<void> {
		const url = this.options.relayUrl;
		const deviceId = this.options.deviceId;
		if (!url) throw new Error('the relay address is not configured');
		if (!deviceId) throw new Error('pick a PC to connect to');
		const getToken =
			this.options.getAuthToken ??
			(async () => {
				const token = this.options.authToken ?? '';
				if (!token) throw new Error('sign in again to use the relay');
				return token;
			});

		// The host re-checks the controller's Firebase token inside `Hello`, so
		// keep the exact token the relay accepted instead of asking Firebase
		// twice (and risking two tokens for one session).
		const sameToken = async () => {
			this.sessionAuthToken = await getToken();
			return this.sessionAuthToken;
		};
		let wire: RelayWire;
		try {
			wire = await openRelaySession(url, sameToken, deviceId);
		} catch (error) {
			this.patchState({ phase: 'error' });
			throw new Error(`relay connection failed: ${errorMessage(error)}`);
		}
		this.relay = wire;
		this.closed = false;

		wire.onBinary((bytes) => this.pushFrames(bytes));
		wire.onText((message) => {
			// Device pushes can still arrive while a session runs; they do not
			// belong to the session and the page's own list already handles them.
			if (message.t === 'devices' || message.t === 'renamed') return;
			this.handleRelayNotice(message);
		});
		wire.onClose(() => this.handleClosed('relay connection closed'));
	}

	private async connectWebRtc(): Promise<void> {
		if (typeof RTCPeerConnection === 'undefined') {
			throw new Error('WebRTC is not available in this browser');
		}
		const signal = this.options.signal;
		if (!signal) {
			throw new Error('WebRTC transport needs a signaling channel (Firestore)');
		}

		const pc = new RTCPeerConnection({
			iceServers: this.options.iceServers ?? DEFAULT_ICE_SERVERS
		});
		this.peer = pc;
		this.closed = false;
		const abort = new AbortController();
		this.signalAbort = abort;

		const channel = pc.createDataChannel(DATA_CHANNEL_LABEL, { ordered: true });
		this.channel = channel;
		channel.binaryType = 'arraybuffer';

		const opened = new Promise<void>((resolve, reject) => {
			const timer = window.setTimeout(
				() => reject(new Error('data channel did not open in time')),
				30_000
			);
			const cleanup = () => {
				window.clearTimeout(timer);
				channel.removeEventListener('open', onOpen);
				channel.removeEventListener('error', onError);
			};
			const onOpen = () => {
				cleanup();
				resolve();
			};
			const onError = () => {
				cleanup();
				reject(new Error('data channel failed to open'));
			};
			channel.addEventListener('open', onOpen);
			channel.addEventListener('error', onError);
		});

		channel.addEventListener('message', (event) => {
			const data = event.data as ArrayBuffer | Blob | ArrayBufferView;
			if (data instanceof ArrayBuffer) {
				this.pushFrames(new Uint8Array(data));
			} else if (ArrayBuffer.isView(data)) {
				this.pushFrames(new Uint8Array(data.buffer, data.byteOffset, data.byteLength));
			} else if (data instanceof Blob) {
				void data.arrayBuffer().then((buffer) => this.pushFrames(new Uint8Array(buffer)));
			}
		});
		channel.addEventListener('close', () => this.handleClosed('data channel closed'));
		pc.addEventListener('connectionstatechange', () => {
			if (this.closed) return;
			if (pc.connectionState === 'failed') {
				this.fail(new Error('WebRTC connection failed'));
			} else if (pc.connectionState === 'closed') {
				this.handleClosed('webrtc closed');
			}
		});
		pc.addEventListener('iceconnectionstatechange', () => {
			if (!this.closed && pc.iceConnectionState === 'failed') {
				this.fail(new Error('WebRTC ICE failed'));
			}
		});

		try {
			const offer = await pc.createOffer();
			await pc.setLocalDescription(offer);
			// Non-trickle: the host reads a single SDP document, so every
			// candidate must already be in it before it is published.
			await waitForIceGathering(pc, 10_000);
			const local = pc.localDescription;
			if (!local) throw new Error('WebRTC produced no local description');
			const sessionId = await signal.sendOffer({ type: 'offer', sdp: local.sdp });
			this.signalSessionId = sessionId;
			const answer = await signal.waitAnswer(sessionId, abort.signal);
			await pc.setRemoteDescription({ type: 'answer', sdp: answer.sdp });
			await opened;
		} catch (error) {
			const sessionId = this.signalSessionId;
			this.peer = null;
			this.channel = null;
			this.signalAbort = null;
			this.signalSessionId = null;
			try {
				pc.close();
			} catch {
				/* already closed */
			}
			if (sessionId) void signal.close?.(sessionId).catch(() => undefined);
			this.patchState({ phase: 'error' });
			throw new Error(`WebRTC connection failed: ${errorMessage(error)}`);
		}
	}

	disconnect(): void {
		if (this.closed) return;
		this.closed = true;
		window.clearInterval(this.pingTimer);
		window.clearInterval(this.statsTimer);
		this.input?.detach();
		this.video?.close();
		this.audio?.close();
		this.audio = null;
		// Keep the error phase visible when a failure is what ended the session.
		this.patchState({ phase: this.failed ? 'error' : 'closed' });
		this.signalAbort?.abort();
		this.signalAbort = null;
		const signal = this.options.signal;
		const sessionId = this.signalSessionId;
		this.signalSessionId = null;
		if (sessionId) {
			const pending = signal?.close?.(sessionId);
			void pending?.catch(() => undefined);
		}
		if (this.channel) {
			try {
				this.channel.close();
			} catch {
				/* already closed */
			}
			this.channel = null;
		}
		if (this.peer) {
			try {
				this.peer.close();
			} catch {
				/* already closed */
			}
			this.peer = null;
		}
		this.relay?.close();
		this.relay = null;
		void this.writer?.close().catch(() => undefined);
		this.transport?.close();
		this.transport = null;
		this.writer = null;
		this.reader = null;
	}

	setAudio(enabled: boolean): void {
		this.patchState({ audio: enabled });
		this.send({ audioControl: { enabled } });
	}

	setMuted(muted: boolean): void {
		this.audio?.setMuted(muted);
	}

	async requestControl(): Promise<void> {
		await this.input?.requestControl();
		this.patchState({ pointerLocked: this.input?.pointerLocked ?? false });
		await this.audio?.resume().catch(() => undefined);
	}

	requestKeyframe(): void {
		// CaptureState can arrive far more often than a keyframe is useful; the
		// relay drops a socket that sends too many messages per second.
		const now = performance.now();
		if (now - this.lastKeyframeAt < 250) return;
		this.lastKeyframeAt = now;
		this.send({ captureUpdate: { request_keyframe: true } });
	}

	get framesDecoded(): number {
		return this.video?.decodedFrames ?? 0;
	}

	private startTimers(): void {
		window.clearInterval(this.pingTimer);
		window.clearInterval(this.statsTimer);
		this.pingTimer = window.setInterval(() => {
			this.send({ ping: { sent_us: Math.round(performance.timeOrigin * 1000 + performance.now() * 1000) } });
		}, 1000);
		this.statsTimer = window.setInterval(() => {
			const now = performance.now();
			const seconds = Math.max(0.001, (now - this.decodedAtWindowStart) / 1000);
			const decoded = this.video?.decodedFrames ?? 0;
			this.patchState({
				fps: Math.round((decoded - this.lastDecoded) / seconds),
				pointerLocked: this.input?.pointerLocked ?? false
			});
			this.lastDecoded = decoded;
			this.decodedAtWindowStart = now;
		}, 1000);
	}

	private lastDecoded = 0;

	private send(body: EnvelopeBody): void {
		if (this.closed) return;
		this.seq += 1;
		const envelope: EnvelopeMessage = { seq: this.seq, ...body };
		this.sendBytes(encodeFrame(KIND_CONTROL, encodeEnvelope(envelope)));
	}

	private sendBytes(frame: Uint8Array): void {
		const channel = this.channel;
		if (channel) {
			if (channel.readyState !== 'open') return;
			try {
				// Frames are always freshly allocated (never SharedArrayBuffer),
				// which the DOM signature cannot infer from the generic type.
				channel.send(frame as Uint8Array<ArrayBuffer>);
			} catch (error) {
				this.fail(new Error(`send failed: ${errorMessage(error)}`));
			}
			return;
		}
		const writer = this.writer;
		if (!writer) {
			const relay = this.relay;
			if (!relay) return;
			try {
				relay.sendBinary(frame);
			} catch (error) {
				this.fail(new Error(`send failed: ${errorMessage(error)}`));
			}
			return;
		}
		// Serialize writes: a WritableStreamDefaultWriter rejects overlapping
		// write() calls, and input can fire between video chunks.
		this.writeChain = this.writeChain
			.then(() => writer.write(frame))
			.catch((error: unknown) => {
				this.fail(new Error(`send failed: ${errorMessage(error)}`));
			});
	}

	private async readLoop(): Promise<void> {
		const reader = this.reader;
		if (!reader) return;
		try {
			for (;;) {
				const { value, done } = await reader.read();
				if (done) break;
				if (!value) continue;
				this.pushFrames(value);
			}
			this.handleClosed('stream ended');
		} catch (error) {
			if (!this.closed) this.fail(new Error(`receive failed: ${errorMessage(error)}`));
		}
	}

	/** A WebRTC message can hold a partial frame or several; FrameReader buffers. */
	private pushFrames(value: Uint8Array): void {
		try {
			for (const [kind, payload] of this.frameReader.push(value)) {
				this.handleFrame(kind, payload);
			}
		} catch (error) {
			this.fail(new Error(`receive failed: ${errorMessage(error)}`));
		}
	}

	private handleFrame(kind: number, payload: Uint8Array): void {
		switch (kind) {
			case KIND_CONTROL:
				this.handleControl(payload);
				return;
			case KIND_VIDEO: {
				const video = decodeVideoPayload(payload);
				this.video?.push(video.data, video.keyframe, video.hostSendUs);
				return;
			}
			case KIND_AUDIO: {
				if (!this.options.audio) return;
				const audio = decodeAudioPayload(payload);
				if (audio) this.audio?.push(audio.sampleRate, audio.channels, audio.pcm);
				return;
			}
			case KIND_FILE:
				// File transfer is not part of the browser controller yet.
				return;
			default:
				return;
		}
	}

	private handleControl(payload: Uint8Array): void {
		let envelope;
		try {
			envelope = decodeEnvelope(payload);
		} catch (error) {
			this.fail(new Error(`bad control envelope: ${errorMessage(error)}`));
			return;
		}
		if (envelope.captureState) {
			const state = envelope.captureState as {
				width?: number;
				height?: number;
				codec?: string;
				active?: boolean;
			};
			const rawWidth = Number(state.width ?? 0);
			const rawHeight = Number(state.height ?? 0);
			const width = Number.isFinite(rawWidth) ? Math.max(0, Math.floor(rawWidth)) : 0;
			const height = Number.isFinite(rawHeight) ? Math.max(0, Math.floor(rawHeight)) : 0;
			const codec = String(state.codec ?? '').slice(0, 64);
			if (width > 0 && height > 0) this.video?.setSize(width, height);
			if (codec) this.video?.setCodec(codec);
			this.patchState({ width: width || this.state.width, height: height || this.state.height, codec });
			if (!this.captureRequested) {
				this.captureRequested = true;
				this.send({
					captureSelect: {
						display_index: CAPTURE_DISPLAY,
						width: 0,
						height: 0,
						fps: this.options.fps,
						bitrate_kbps: this.options.bitrateKbps,
						codec: 'h264',
						chroma: 0,
						hdr: false,
						window_id: 0
					}
				});
				if (this.options.audio) {
					this.patchState({ audio: true });
					this.send({ audioControl: { enabled: true } });
				}
			}
			// Joining mid-GOP needs an IDR before the decoder can start.
			this.requestKeyframe();
			return;
		}
		if (envelope.pong) {
			const pong = envelope.pong as { sent_us?: number | string; recv_us?: number | string };
			const sent = Number(pong.sent_us ?? 0);
			if (sent > 0) {
				const rttMs = Math.max(0, Math.round(performance.timeOrigin + performance.now() - sent / 1000));
				this.patchState({ rttMs });
			}
			return;
		}
		if (envelope.errorReport) {
			const report = envelope.errorReport as { code?: number; message?: string };
			this.fail(new Error(`host error ${report.code ?? 0}: ${report.message ?? ''}`));
		}
	}

	/**
	 * Text notices on the session socket. Device pushes belong to the page's own
	 * list; an `error` here means the relay gave up on this session.
	 */
	private handleRelayNotice(message: Record<string, unknown>): void {
		if (message.t === 'error') {
			this.fail(new Error(String(message.message ?? 'the relay reported an error')));
		}
	}

	private patchState(patch: Partial<ClientState>): void {
		this.state = { ...this.state, ...patch };
		for (const listener of this.listeners) listener(this.state);
		this.options.onState?.(this.state);
	}

	private fail(error: Error): void {
		if (this.closed) return;
		this.failed = true;
		this.patchState({ phase: 'error' });
		this.options.onError?.(error);
		this.disconnect();
	}

	private handleClosed(reason: string): void {
		if (this.closed) return;
		this.closed = true;
		window.clearInterval(this.pingTimer);
		window.clearInterval(this.statsTimer);
		this.signalAbort?.abort();
		this.signalAbort = null;
		const signal = this.options.signal;
		const sessionId = this.signalSessionId;
		this.signalSessionId = null;
		if (sessionId) {
			const pending = signal?.close?.(sessionId);
			void pending?.catch(() => undefined);
		}
		if (this.channel) {
			try {
				this.channel.close();
			} catch {
				/* already closed */
			}
			this.channel = null;
		}
		this.peer?.close();
		this.peer = null;
		this.relay?.close();
		this.relay = null;
		this.transport?.close();
		this.transport = null;
		this.writer = null;
		this.reader = null;
		this.input?.detach();
		this.video?.close();
		this.audio?.close();
		this.audio = null;
		this.patchState({ phase: 'closed' });
		this.options.onError?.(new Error(reason));
	}
}

/**
 * Resolves when ICE gathering finishes, or after `timeoutMs` so a filtered
 * network cannot stall the offer forever.
 */
function waitForIceGathering(pc: RTCPeerConnection, timeoutMs: number): Promise<void> {
	if (pc.iceGatheringState === 'complete') return Promise.resolve();
	return new Promise((resolve) => {
		const timer = window.setTimeout(done, timeoutMs);
		function done(): void {
			window.clearTimeout(timer);
			pc.removeEventListener('icegatheringstatechange', check);
			resolve();
		}
		function check(): void {
			if (pc.iceGatheringState === 'complete') done();
		}
		pc.addEventListener('icegatheringstatechange', check);
	});
}

function errorMessage(error: unknown): string {
	return error instanceof Error ? error.message : String(error);
}

function browserName(): string {
	const agent = navigator.userAgent;
	if (agent.includes('Edg/')) return 'PlanetDesk Web (Edge)';
	if (agent.includes('Chrome/')) return 'PlanetDesk Web (Chrome)';
	if (agent.includes('Firefox/')) return 'PlanetDesk Web (Firefox)';
	if (agent.includes('Safari/')) return 'PlanetDesk Web (Safari)';
	return 'PlanetDesk Web';
}
