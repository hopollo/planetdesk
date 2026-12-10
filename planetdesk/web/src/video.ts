// H.264 Annex-B decoding with WebCodecs. The host sends access units with no
// container, so the decoder is configured for annexb and keyframes are marked
// by the frame flags, not by parsing SPS/PPS.
export interface VideoSinkOptions {
	canvas: HTMLCanvasElement;
	onKeyframeRequest: () => void;
	onError?: (error: Error) => void;
	onSize?: (width: number, height: number) => void;
}

const CODEC_CANDIDATES = ['avc1.42E01E', 'avc1.4D401F', 'avc1.64001F'];
/** Canvas dimensions come from the host; keep allocations bounded. */
const MAX_DIMENSION = 8192;
/**
 * Decoded frames can queue up faster than the host produces them. WebCodecs
 * runs the queue in order, so a deep queue is pure added latency.
 */
const MAX_DECODE_QUEUE = 8;

export class H264Sink {
	private readonly canvas: HTMLCanvasElement;
	private readonly ctx: CanvasRenderingContext2D;
	private readonly onKeyframeRequest: () => void;
	private readonly onError: (error: Error) => void;
	private readonly onSize: (width: number, height: number) => void;
	private decoder: VideoDecoder | null = null;
	private codec = 'avc1.42E01E';
	private configured = false;
	private fallbackTimestamp = 0;
	private lastWidth = 0;
	private lastHeight = 0;
	private framesDecoded = 0;
	/** Deltas are unsafe while we are skipping queued frames. */
	private dropping = false;

	constructor(options: VideoSinkOptions) {
		this.canvas = options.canvas;
		const ctx = options.canvas.getContext('2d', { alpha: false, desynchronized: true });
		if (!ctx) throw new Error('canvas 2d context unavailable');
		this.ctx = ctx;
		this.onKeyframeRequest = options.onKeyframeRequest;
		this.onError = options.onError ?? (() => {});
		this.onSize = options.onSize ?? (() => {});
	}

	get decodedFrames(): number {
		return this.framesDecoded;
	}

	/** Called once a CaptureState tells us the real stream codec. */
	setCodec(codec: string): void {
		// The endpoint requests H.264; software and hardware encoders both
		// advertise it as "h264". HEVC/AV1 are rejected in the UI because
		// WebCodecs configurations differ and the host's software path is H.264.
		const next = CODEC_CANDIDATES[0]!;
		if (next === this.codec) return;
		this.codec = next;
		this.reset();
	}

	setSize(width: number, height: number): void {
		if (!Number.isFinite(width) || !Number.isFinite(height)) return;
		const nextWidth = Math.min(MAX_DIMENSION, Math.floor(width));
		const nextHeight = Math.min(MAX_DIMENSION, Math.floor(height));
		if (nextWidth <= 0 || nextHeight <= 0) return;
		if (nextWidth !== this.lastWidth || nextHeight !== this.lastHeight) {
			this.lastWidth = nextWidth;
			this.lastHeight = nextHeight;
			this.canvas.width = nextWidth;
			this.canvas.height = nextHeight;
			this.onSize(nextWidth, nextHeight);
		}
	}

	push(data: Uint8Array, keyframe: boolean, timestampUs?: number): void {
		const decoder = this.ensureDecoder();
		if (!decoder) return;
		if (!this.configured) {
			if (!keyframe) {
				// Before the first IDR the stream is undecodable; ask for one
				// instead of feeding the codec a delta it cannot reference.
				this.onKeyframeRequest();
				return;
			}
			// `avc` is part of the WebCodecs AVC registration but is missing
			// from some TypeScript DOM releases.
			decoder.configure({
				codec: this.codec,
				optimizeForLatency: true,
				hardwareAcceleration: 'prefer-hardware',
				avc: { format: 'annexb' }
			} as VideoDecoderConfig);
			this.configured = true;
		}
		const timestamp = timestampUs ?? (this.fallbackTimestamp += 33_333);
		// A backlog means we are behind the host: skip frames instead of growing
		// the queue, and wait for a keyframe to resume a decodable chain.
		if (this.dropping) {
			if (!keyframe) {
				this.onKeyframeRequest();
				return;
			}
			this.dropping = false;
		} else if (decoder.decodeQueueSize > MAX_DECODE_QUEUE && !keyframe) {
			this.dropping = true;
			this.onKeyframeRequest();
			return;
		}
		try {
			decoder.decode(
				new EncodedVideoChunk({
					type: keyframe ? 'key' : 'delta',
					timestamp,
					data
				})
			);
		} catch (error) {
			this.fail(error);
		}
	}

	reset(): void {
		this.configured = false;
		this.dropping = false;
		if (this.decoder && this.decoder.state !== 'closed') {
			try {
				this.decoder.close();
			} catch {
				// already gone
			}
		}
		this.decoder = null;
		this.onKeyframeRequest();
	}

	close(): void {
		this.reset();
	}

	private ensureDecoder(): VideoDecoder | null {
		if (this.decoder && this.decoder.state !== 'closed') return this.decoder;
		if (typeof VideoDecoder === 'undefined') {
			this.onError(new Error('WebCodecs VideoDecoder is not available in this browser'));
			return null;
		}
		const decoder = new VideoDecoder({
			output: (frame) => {
				try {
					this.draw(frame);
					this.framesDecoded += 1;
				} finally {
					frame.close();
				}
			},
			error: (error) => this.fail(error)
		});
		this.decoder = decoder;
		return decoder;
	}

	private draw(frame: VideoFrame): void {
		const width = frame.displayWidth || frame.codedWidth;
		const height = frame.displayHeight || frame.codedHeight;
		if (width && height) this.setSize(width, height);
		this.ctx.drawImage(frame, 0, 0, this.canvas.width, this.canvas.height);
	}

	private fail(error: unknown): void {
		const wrapped = error instanceof Error ? error : new Error(String(error));
		this.onError(wrapped);
		this.reset();
	}
}

/** Feature probe used by the UI to disable Connect early. */
export async function pickSupportedAvcCodec(): Promise<string | null> {
	if (typeof VideoDecoder === 'undefined') return null;
	for (const codec of CODEC_CANDIDATES) {
		try {
			const support = await VideoDecoder.isConfigSupported({
				codec,
				optimizeForLatency: true,
				avc: { format: 'annexb' }
			} as VideoDecoderConfig);
			if (support.supported) return codec;
		} catch {
			// try the next profile
		}
	}
	return null;
}
