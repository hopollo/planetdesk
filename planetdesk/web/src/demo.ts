// Local demo page: connects straight to a host address with a pinned cert hash.
// The SvelteKit route uses the same client class but fills address/hash from
// Firestore instead of a form.
import {
	PlanetDeskClient,
	pickSupportedAvcCodec,
	type ClientState,
	type ConnectOptions
} from './index.js';

const $ = <T extends HTMLElement>(id: string): T => {
	const element = document.getElementById(id);
	if (!element) throw new Error(`missing #${id}`);
	return element as T;
};

const form = $<HTMLFormElement>('connect');
const addressInput = $<HTMLInputElement>('address');
const hashInput = $<HTMLInputElement>('hash');
const tokenInput = $<HTMLInputElement>('token');
const fpsInput = $<HTMLInputElement>('fps');
const bitrateInput = $<HTMLInputElement>('bitrate');
const connectButton = $<HTMLButtonElement>('connectButton');
const disconnectButton = $<HTMLButtonElement>('disconnectButton');
const controlButton = $<HTMLButtonElement>('controlButton');
const muteButton = $<HTMLButtonElement>('muteButton');
const audioButton = $<HTMLButtonElement>('audioButton');
const canvas = $<HTMLCanvasElement>('screen');
const errorBox = $<HTMLDivElement>('error');
const badge = $<HTMLSpanElement>('badge');
const hint = $<HTMLParagraphElement>('hint');

let client: PlanetDeskClient | null = null;
let muted = false;
let audioEnabled = true;

function setConnected(connected: boolean): void {
	connectButton.disabled = connected;
	disconnectButton.disabled = !connected;
	controlButton.disabled = !connected;
	muteButton.disabled = !connected;
	audioButton.disabled = !connected;
	for (const input of [addressInput, hashInput, tokenInput, fpsInput, bitrateInput]) {
		input.disabled = connected;
	}
	hint.hidden = connected;
}

function renderState(state: ClientState): void {
	badge.textContent = state.phase;
	badge.className = state.phase === 'connected' ? 'ok' : '';
	$('sTransport').textContent = state.phase;
	$('sStream').textContent =
		state.width && state.height ? `${state.width}×${state.height}` : state.phase === 'connected' ? 'waiting' : '-';
	$('sCodec').textContent = state.codec || '-';
	$('sRtt').textContent = state.rttMs ? `${state.rttMs} ms` : '-';
	$('sFps').textContent = state.fps ? `${state.fps} fps` : '-';
	$('sPad').textContent = state.gamepad || 'none';
	setConnected(state.phase === 'connected' || state.phase === 'connecting');
}

form.addEventListener('submit', async (event) => {
	event.preventDefault();
	errorBox.textContent = '';
	if (client) return;
	try {
		const options: ConnectOptions = {
			address: addressInput.value.trim(),
			certHashHex: hashInput.value.trim(),
			authToken: tokenInput.value.trim() || undefined,
			canvas,
			fps: Number(fpsInput.value) || undefined,
			bitrateKbps: Number(bitrateInput.value) || undefined,
			audio: true,
			onState: renderState,
			onError: (error) => {
				errorBox.textContent = error.message;
			}
		};
		client = new PlanetDeskClient(options);
		await client.connect();
		canvas.focus();
	} catch (error) {
		errorBox.textContent = error instanceof Error ? error.message : String(error);
		client?.disconnect();
		client = null;
		setConnected(false);
	}
});

disconnectButton.addEventListener('click', () => {
	client?.disconnect();
	client = null;
	renderState({
		phase: 'idle',
		address: addressInput.value,
		rttMs: 0,
		fps: 0,
		width: 0,
		height: 0,
		codec: '',
		audio: false,
		gamepad: '',
		pointerLocked: false
	});
	setConnected(false);
});

controlButton.addEventListener('click', () => {
	void client?.requestControl().then(() => canvas.focus());
});

muteButton.addEventListener('click', () => {
	muted = !muted;
	client?.setMuted(muted);
	muteButton.textContent = muted ? 'Unmute' : 'Mute';
});

audioButton.addEventListener('click', () => {
	audioEnabled = !audioEnabled;
	client?.setAudio(audioEnabled);
	audioButton.textContent = audioEnabled ? 'Audio off' : 'Audio on';
});

// Warn early instead of failing at the first decoded frame.
void pickSupportedAvcCodec().then((codec) => {
	const target = $('sCodecSupport');
	target.textContent = codec ?? 'no H.264 decoder';
	target.className = codec ? 'ok' : '';
	if (!codec) errorBox.textContent = 'This browser cannot decode H.264 (WebCodecs). Use Chrome or Edge on desktop.';
	if (typeof WebTransport === 'undefined') {
		errorBox.textContent = 'WebTransport is disabled in this browser.';
		connectButton.disabled = true;
	}
});
