// Exact same wire framing as `planetdesk_core::frame`:
//   [kind: 1][length: 4 BE][payload: length]
// kind 0 control protobuf, 1 video, 2 audio PCM, 3 file chunk.
export const KIND_CONTROL = 0;
export const KIND_VIDEO = 1;
export const KIND_AUDIO = 2;
export const KIND_FILE = 3;

const VIDEO_FLAG_KEYFRAME = 1 << 0;
const VIDEO_FLAG_HOST_TS = 1 << 1;
const MAX_CONTROL_FRAME = 1 * 1024 * 1024;
const MAX_VIDEO_FRAME = 64 * 1024 * 1024;
const MAX_AUDIO_FRAME = 1 * 1024 * 1024;
const MAX_FILE_FRAME = 16 * 1024 * 1024;
const MAX_UNKNOWN_FRAME = 1 * 1024 * 1024;

/** Largest payload accepted for one frame kind. Everything is untrusted input. */
function frameLimit(kind: number): number {
	switch (kind) {
		case KIND_CONTROL:
			return MAX_CONTROL_FRAME;
		case KIND_VIDEO:
			return MAX_VIDEO_FRAME;
		case KIND_AUDIO:
			return MAX_AUDIO_FRAME;
		case KIND_FILE:
			return MAX_FILE_FRAME;
		default:
			return MAX_UNKNOWN_FRAME;
	}
}

export function encodeFrame(kind: number, payload: Uint8Array): Uint8Array {
	const out = new Uint8Array(5 + payload.length);
	out[0] = kind;
	new DataView(out.buffer).setUint32(1, payload.length, false);
	out.set(payload, 5);
	return out;
}

/**
 * Incremental decoder. `push` appends bytes and returns every complete frame;
 * partial frames stay buffered, so WebTransport chunks can split anywhere.
 */
export class FrameReader {
	private buffer = new Uint8Array(0);

	push(chunk: Uint8Array): Array<[number, Uint8Array]> {
		let buffer: Uint8Array<ArrayBufferLike> = this.buffer;
		if (chunk.length > 0) {
			if (buffer.length === 0) {
				// Parse straight out of the received chunk instead of copying it
				// once here and again per frame below.
				buffer = chunk;
			} else {
				const merged = new Uint8Array(buffer.length + chunk.length);
				merged.set(buffer, 0);
				merged.set(chunk, buffer.length);
				buffer = merged;
			}
		}

		const frames: Array<[number, Uint8Array]> = [];
		let start = 0;
		for (;;) {
			if (buffer.length - start < 5) break;
			const kind = buffer[start]!;
			// Read the big-endian u32 without allocating a DataView per frame.
			const length =
				((buffer[start + 1]! << 24) |
					(buffer[start + 2]! << 16) |
					(buffer[start + 3]! << 8) |
					buffer[start + 4]!) >>> 0;
			const cap = frameLimit(kind);
			if (length > cap) {
				throw new Error(`frame kind ${kind} exceeds ${cap} bytes (${length})`);
			}
			if (buffer.length - start < 5 + length) break;
			frames.push([kind, buffer.slice(start + 5, start + 5 + length)]);
			start += 5 + length;
		}
		// Keep only the unterminated tail for the next chunk.
		if (start === buffer.length) {
			this.buffer = new Uint8Array(0);
		} else {
			this.buffer = buffer.slice(start);
		}
		return frames;
	}
}

export interface VideoPayload {
	keyframe: boolean;
	hostSendUs?: number;
	data: Uint8Array;
}

export function decodeVideoPayload(payload: Uint8Array): VideoPayload {
	if (payload.length === 0) throw new Error('empty video payload');
	const flags = payload[0]!;
	let offset = 1;
	let hostSendUs: number | undefined;
	if (flags & VIDEO_FLAG_HOST_TS) {
		if (payload.length < 9) throw new Error('short video payload: missing host timestamp');
		const view = new DataView(payload.buffer, payload.byteOffset + 1, 8);
		hostSendUs = Number(view.getBigUint64(0, true));
		offset = 9;
	}
	return {
		keyframe: (flags & VIDEO_FLAG_KEYFRAME) !== 0,
		hostSendUs,
		data: payload.subarray(offset)
	};
}

export interface AudioPayload {
	sampleRate: number;
	channels: number;
	/** Interleaved signed 16-bit PCM. */
	pcm: Int16Array;
}

export function decodeAudioPayload(payload: Uint8Array): AudioPayload | null {
	// [u32 rate][u16 channels][u16 pad][i16 samples...]
	if (payload.length < 8) return null;
	const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength);
	const sampleRate = view.getUint32(0, true);
	const channels = view.getUint16(4, true);
	// Web Audio only supports these ranges; an out-of-range value makes
	// createBuffer() throw, which would tear down the whole session.
	if (sampleRate < 8000 || sampleRate > 96000) return null;
	if (channels < 1 || channels > 8) return null;
	const samples = Math.floor((payload.length - 8) / 2);
	const pcm = new Int16Array(samples);
	for (let i = 0; i < samples; i += 1) {
		pcm[i] = view.getInt16(8 + i * 2, true);
	}
	return { sampleRate, channels, pcm };
}
