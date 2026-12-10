// Browser side of the relay's WebSocket transport.
//
// The socket carries the same newline-delimited JSON control messages as the PC
// app's relay connection (`auth`, `subscribe`, `dial`, `rename`, `forget`) and,
// once `dial` has paired a PC, binary messages that hold the very same
// `[kind][len BE][payload]` frames the QUIC and WebRTC paths use.
//
// Nothing here touches Firestore: the PC announces itself on the relay socket it
// already keeps open, so the device list and the session both come from one
// connection to the relay.

export interface RelayDevice {
	id: string;
	name: string;
	os: string;
	online: boolean;
	lastSeen: number;
}

interface RelayDeviceEntry {
	info?: {
		id?: string;
		name?: string;
		os?: string;
	};
	online?: boolean;
	last_seen?: number;
}

export type RelayPhase = 'idle' | 'connecting' | 'live' | 'error';

type JsonMessage = Record<string, unknown>;

interface Waiter {
	match: (message: JsonMessage) => boolean;
	resolve: (message: JsonMessage) => void;
	reject: (error: Error) => void;
	timer: number;
}

const OPEN_TIMEOUT_MS = 15_000;
const AUTH_TIMEOUT_MS = 20_000;
const DIAL_TIMEOUT_MS = 90_000;
/** The relay drops a socket that sends more than 60 messages a second. */
const MAX_MESSAGES_PER_SEC = 20;
/** Control replies are tiny; refuse pathological text frames from the relay. */
const MAX_TEXT_MESSAGE = 1 * 1024 * 1024;
const MAX_DEVICE_ROWS = 500;
const MAX_ID_LENGTH = 256;
const MAX_NAME_LENGTH = 128;

/**
 * Checks the relay URL before handing it to the browser. A page served over
 * HTTPS cannot open `ws://` (mixed content), and sending an account token over
 * an unencrypted socket is not acceptable.
 */
export function assertRelayUrl(url: string): string {
	const value = url.trim();
	if (!value) throw new Error('the relay address is not configured');
	if (typeof location !== 'undefined' && location.protocol === 'https:') {
		if (!value.startsWith('wss://')) {
			throw new Error('the relay must use wss:// when the page is served over HTTPS');
		}
	}
	if (!/^wss?:\/\//i.test(value)) throw new Error('the relay address must start with ws:// or wss://');
	return value;
}

export function parseRelayDevices(list: unknown): RelayDevice[] {
	if (!Array.isArray(list)) return [];
	const devices: RelayDevice[] = [];
	for (const raw of list.slice(0, MAX_DEVICE_ROWS)) {
		const entry = raw as RelayDeviceEntry;
		const info = entry?.info;
		if (!info || typeof info.id !== 'string' || !info.id) continue;
		const id = info.id.slice(0, MAX_ID_LENGTH);
		const name = String(info.name || info.os || 'PC').slice(0, MAX_NAME_LENGTH);
		const seen = Number(entry.last_seen ?? 0);
		devices.push({
			id,
			name,
			os: String(info.os ?? '').slice(0, MAX_NAME_LENGTH),
			online: entry.online === true,
			lastSeen: Number.isFinite(seen) ? seen : 0
		});
	}
	return devices.sort((a, b) => {
		if (a.online !== b.online) return a.online ? -1 : 1;
		return a.name.localeCompare(b.name);
	});
}

/** One JSON control connection to the relay. */
export class RelayWire {
	private readonly socket: WebSocket;
	private readonly waiters: Waiter[] = [];
	private readonly textListeners = new Set<(message: JsonMessage) => void>();
	private readonly binaryListeners = new Set<(bytes: Uint8Array) => void>();
	private closedError: Error | null = null;
	private sent: number[] = [];
	private readonly closeListeners = new Set<() => void>();

	private constructor(socket: WebSocket) {
		this.socket = socket;
		socket.binaryType = 'arraybuffer';
		socket.addEventListener('message', (event) => {
			if (typeof event.data === 'string') {
				this.handleText(event.data);
				return;
			}
			const data = event.data as ArrayBuffer | Blob | ArrayBufferView;
			if (data instanceof ArrayBuffer) {
				this.emitBinary(new Uint8Array(data));
			} else if (ArrayBuffer.isView(data)) {
				this.emitBinary(new Uint8Array(data.buffer, data.byteOffset, data.byteLength));
			} else if (data instanceof Blob) {
				void data.arrayBuffer().then((buffer) => this.emitBinary(new Uint8Array(buffer)));
			}
		});
		socket.addEventListener('close', () => this.failWith('the relay closed the connection'));
		socket.addEventListener('error', () => this.failWith('the relay connection failed'));
	}

	static open(url: string): Promise<RelayWire> {
		const target = assertRelayUrl(url);
		return new Promise((resolve, reject) => {
			let socket: WebSocket;
			try {
				socket = new WebSocket(target);
			} catch (error) {
				reject(new Error(`could not reach the relay: ${errorMessage(error)}`));
				return;
			}
			const timer = window.setTimeout(() => {
				try {
					socket.close();
				} catch {
					/* already gone */
				}
				reject(new Error('the relay did not respond in time'));
			}, OPEN_TIMEOUT_MS);
			const onOpen = () => {
				window.clearTimeout(timer);
				resolve(new RelayWire(socket));
			};
			socket.addEventListener('open', onOpen, { once: true });
			socket.addEventListener(
				'error',
				() => {
					window.clearTimeout(timer);
					reject(new Error('the relay connection failed'));
				},
				{ once: true }
			);
		});
	}

	onText(listener: (message: JsonMessage) => void): () => void {
		this.textListeners.add(listener);
		return () => this.textListeners.delete(listener);
	}

	onBinary(listener: (bytes: Uint8Array) => void): () => void {
		this.binaryListeners.add(listener);
		return () => this.binaryListeners.delete(listener);
	}

	onClose(listener: () => void): () => void {
		this.closeListeners.add(listener);
		return () => this.closeListeners.delete(listener);
	}

	send(message: JsonMessage): void {
		if (this.closedError) throw this.closedError;
		this.rateLimit();
		this.socket.send(JSON.stringify(message));
	}

	sendBinary(bytes: Uint8Array): void {
		if (this.closedError) throw this.closedError;
		if (this.socket.readyState !== WebSocket.OPEN) return;
		try {
			// Always a freshly allocated view; the DOM signature cannot infer it.
			this.socket.send(bytes as Uint8Array<ArrayBuffer>);
		} catch (error) {
			throw new Error(`send failed: ${errorMessage(error)}`);
		}
	}

	/** Resolves with the next text message matching `match`, or rejects. */
	waitFor(
		match: (message: JsonMessage) => boolean,
		timeoutMs: number,
		what: string
	): Promise<JsonMessage> {
		if (this.closedError) return Promise.reject(this.closedError);
		return new Promise((resolve, reject) => {
			const timer = window.setTimeout(() => {
				remove();
				reject(new Error(`${what} timed out`));
			}, timeoutMs);
			const waiter: Waiter = {
				match,
				resolve: (message) => {
					window.clearTimeout(timer);
					resolve(message);
				},
				reject: (error) => {
					window.clearTimeout(timer);
					reject(error);
				},
				timer
			};
			const remove = () => {
				const index = this.waiters.indexOf(waiter);
				if (index >= 0) this.waiters.splice(index, 1);
			};
			const originalResolve = waiter.resolve;
			waiter.resolve = (message) => {
				remove();
				originalResolve(message);
			};
			const originalReject = waiter.reject;
			waiter.reject = (error) => {
				remove();
				originalReject(error);
			};
			this.waiters.push(waiter);
		});
	}

	/** Signs in, surfacing the relay's own refusal message. */
	async authenticate(getToken: () => Promise<string>): Promise<string> {
		const token = await getToken();
		if (!token) throw new Error('the account token is missing');
		const answered = this.waitFor(
			(message) => message.t === 'authed' || message.t === 'error',
			AUTH_TIMEOUT_MS,
			'sign-in'
		);
		this.send({ t: 'auth', id_token: token });
		const reply = await answered;
		if (reply.t === 'error') throw new Error(String(reply.message ?? 'sign-in was refused'));
		return String(reply.uid ?? '').slice(0, MAX_ID_LENGTH);
	}

	close(): void {
		try {
			this.socket.close();
		} catch {
			/* already closed */
		}
	}

	private handleText(text: string): void {
		if (text.length > MAX_TEXT_MESSAGE) return;
		let message: JsonMessage;
		try {
			message = JSON.parse(text) as JsonMessage;
		} catch {
			return;
		}
		for (const waiter of [...this.waiters]) {
			if (waiter.match(message)) waiter.resolve(message);
		}
		for (const listener of this.textListeners) listener(message);
	}

	private emitBinary(bytes: Uint8Array): void {
		for (const listener of this.binaryListeners) listener(bytes);
	}

	private failWith(reason: string): void {
		if (this.closedError) return;
		this.closedError = new Error(reason);
		for (const waiter of [...this.waiters]) waiter.reject(this.closedError);
		this.waiters.length = 0;
		for (const listener of this.closeListeners) listener();
	}

	private rateLimit(): void {
		const now = Date.now();
		this.sent = this.sent.filter((at) => now - at < 1000);
		if (this.sent.length >= MAX_MESSAGES_PER_SEC) {
			throw new Error('sending too fast to the relay');
		}
		this.sent.push(now);
	}
}

export interface RelayDeviceListOptions {
	url: string;
	/** Firebase owns the session, so the list only asks for a fresh ID token. */
	getToken: () => Promise<string>;
	onDevices: (devices: RelayDevice[]) => void;
	onPhase?: (phase: RelayPhase) => void;
	onError?: (error: Error) => void;
}

/**
 * Keeps the signed-in user's device list live. The relay pushes on every
 * change, so no polling and no Firestore listener is involved.
 */
export class RelayDeviceList {
	private readonly options: RelayDeviceListOptions;
	private wire: RelayWire | null = null;
	private stopped = true;
	private retryTimer = 0;
	private attempt = 0;
	private unsubscribe: Array<() => void> = [];

	constructor(options: RelayDeviceListOptions) {
		this.options = options;
	}

	start(): void {
		if (!this.stopped) return;
		this.stopped = false;
		this.attempt = 0;
		void this.connect();
	}

	stop(): void {
		this.stopped = true;
		window.clearTimeout(this.retryTimer);
		this.teardown();
		this.options.onPhase?.('idle');
	}

	async rename(id: string, name: string): Promise<void> {
		this.wire?.send({ t: 'rename', id, name });
	}

	async forget(id: string): Promise<void> {
		this.wire?.send({ t: 'forget', id });
	}

	private async connect(): Promise<void> {
		if (this.stopped) return;
		this.options.onPhase?.('connecting');
		try {
			const wire = await RelayWire.open(this.options.url);
			if (this.stopped) {
				wire.close();
				return;
			}
			this.wire = wire;
			this.unsubscribe = [
				wire.onText((message) => this.handle(message)),
				wire.onClose(() => this.handleClose())
			];
			await wire.authenticate(this.options.getToken);
			if (this.stopped) return;
			wire.send({ t: 'subscribe' });
			this.attempt = 0;
			this.options.onPhase?.('live');
		} catch (error) {
			if (this.stopped) return;
			this.teardown();
			this.options.onError?.(new Error(errorMessage(error)));
			this.options.onPhase?.('error');
			this.scheduleRetry();
		}
	}

	private handle(message: JsonMessage): void {
		if (message.t === 'devices') {
			this.options.onDevices(parseRelayDevices(message.list));
			return;
		}
		if (message.t === 'error') {
			this.options.onError?.(new Error(String(message.message ?? 'relay error')));
		}
	}

	private handleClose(): void {
		if (this.stopped) return;
		this.teardown();
		this.options.onPhase?.('connecting');
		this.scheduleRetry();
	}

	private scheduleRetry(): void {
		if (this.stopped) return;
		this.attempt += 1;
		const delay = Math.min(30_000, 1000 * 2 ** Math.min(this.attempt, 5));
		window.clearTimeout(this.retryTimer);
		this.retryTimer = window.setTimeout(() => void this.connect(), delay);
	}

	private teardown(): void {
		for (const off of this.unsubscribe) off();
		this.unsubscribe = [];
		this.wire?.close();
		this.wire = null;
	}
}

/** Session half: authenticate, dial one PC, then hand over the socket. */
export async function openRelaySession(
	url: string,
	getToken: () => Promise<string>,
	deviceId: string
): Promise<RelayWire> {
	const wire = await RelayWire.open(url);
	try {
		await wire.authenticate(getToken);
		const found = wire.waitFor(
			(message) => message.t === 'found' || message.t === 'error',
			DIAL_TIMEOUT_MS,
			'pairing with your PC'
		);
		wire.send({ t: 'dial', device_id: deviceId });
		const paired = await found;
		if (paired.t === 'error') throw new Error(String(paired.message ?? 'the PC is not online'));
		// The relay says `joined` once the data channel to the PC is open.
		const ready = wire.waitFor(
			(message) => message.t === 'joined' || message.t === 'error',
			DIAL_TIMEOUT_MS,
			'opening the session'
		);
		const opened = await ready;
		if (opened.t === 'error') throw new Error(String(opened.message ?? 'the PC refused the session'));
		return wire;
	} catch (error) {
		wire.close();
		throw error;
	}
}

function errorMessage(error: unknown): string {
	return error instanceof Error ? error.message : String(error);
}
