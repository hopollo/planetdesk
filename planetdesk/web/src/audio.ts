// PCM playback for host system audio. The host sends 16-bit interleaved PCM in
// small chunks, so each chunk becomes an AudioBuffer scheduled back to back.
export class PcmPlayer {
	private context: AudioContext | null = null;
	private nextStart = 0;
	private gain: GainNode | null = null;
	private muted = false;

	/** Web Audio's accepted ranges; keep the same limits as the frame decoder. */
	private static readonly MIN_RATE = 8000;
	private static readonly MAX_RATE = 96000;
	private static readonly MAX_CHANNELS = 8;
	/** Never build a buffer longer than five seconds, even if a frame is huge. */
	private static readonly MAX_SECONDS = 5;

	constructor(private readonly targetLatency = 0.08) {}

	/** Must be called from a user gesture (browser autoplay policy). */
	async resume(): Promise<void> {
		const context = this.ensureContext();
		if (context.state === 'suspended') await context.resume();
	}

	push(sampleRate: number, channels: number, pcm: Int16Array): void {
		if (pcm.length === 0 || channels <= 0) return;
		if (
			!Number.isFinite(sampleRate) ||
			sampleRate < PcmPlayer.MIN_RATE ||
			sampleRate > PcmPlayer.MAX_RATE ||
			channels > PcmPlayer.MAX_CHANNELS
		) {
			return;
		}
		const context = this.ensureContext();
		if (context.state === 'suspended') {
			// Autoplay policy blocks output until a gesture; dropping now is
			// better than queueing minutes of stale audio.
			return;
		}
		const frames = Math.min(
			Math.ceil(sampleRate * PcmPlayer.MAX_SECONDS),
			Math.floor(pcm.length / channels)
		);
		if (frames === 0) return;
		let buffer: AudioBuffer;
		try {
			buffer = context.createBuffer(channels, frames, sampleRate);
		} catch {
			// Invalid combination for this browser: drop the chunk, keep the
			// session alive.
			return;
		}
		for (let channel = 0; channel < channels; channel += 1) {
			const out = buffer.getChannelData(channel);
			for (let frame = 0; frame < frames; frame += 1) {
				out[frame] = pcm[frame * channels + channel]! / 32768;
			}
		}
		const source = context.createBufferSource();
		source.buffer = buffer;
		source.connect(this.gain ?? context.destination);

		const now = context.currentTime;
		const underrun = this.nextStart < now + 0.01;
		// After a stall, restart at the target latency instead of replaying a
		// backlog: audio is disposable and being late is worse than a small gap.
		if (underrun || this.nextStart - now > 0.5) {
			this.nextStart = now + this.targetLatency;
		}
		source.start(this.nextStart);
		this.nextStart += buffer.duration;
	}

	setMuted(muted: boolean): void {
		this.muted = muted;
		if (this.gain) this.gain.gain.value = muted ? 0 : 1;
	}

	get isMuted(): boolean {
		return this.muted;
	}

	close(): void {
		void this.context?.close();
		this.context = null;
		this.gain = null;
	}

	private ensureContext(): AudioContext {
		if (!this.context) {
			this.context = new AudioContext({ latencyHint: 'interactive' });
			this.gain = this.context.createGain();
			this.gain.gain.value = this.muted ? 0 : 1;
			this.gain.connect(this.context.destination);
			this.nextStart = this.context.currentTime + this.targetLatency;
		}
		return this.context;
	}
}
