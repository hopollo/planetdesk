// Browser input capture mapped to the host's protocol messages.
// Keyboard scancodes match the Flutter client (`app/lib/core/scancodes.dart`):
// Windows set-1 make codes, which `inject.rs` feeds to `keybd_event`.
import type { EnvelopeBody } from './protobuf.js';

declare global {
	interface Navigator {
		keyboard?: {
			lock(keys?: string[]): Promise<void>;
			unlock(): void;
		};
	}
}

const CODES: Record<string, number> = {
	Escape: 0x01,
	Digit1: 0x02,
	Digit2: 0x03,
	Digit3: 0x04,
	Digit4: 0x05,
	Digit5: 0x06,
	Digit6: 0x07,
	Digit7: 0x08,
	Digit8: 0x09,
	Digit9: 0x0a,
	Digit0: 0x0b,
	Minus: 0x0c,
	Equal: 0x0d,
	Backspace: 0x0e,
	Tab: 0x0f,
	KeyQ: 0x10,
	KeyW: 0x11,
	KeyE: 0x12,
	KeyR: 0x13,
	KeyT: 0x14,
	KeyY: 0x15,
	KeyU: 0x16,
	KeyI: 0x17,
	KeyO: 0x18,
	KeyP: 0x19,
	BracketLeft: 0x1a,
	BracketRight: 0x1b,
	Enter: 0x1c,
	ControlLeft: 0x1d,
	KeyA: 0x1e,
	KeyS: 0x1f,
	KeyD: 0x20,
	KeyF: 0x21,
	KeyG: 0x22,
	KeyH: 0x23,
	KeyJ: 0x24,
	KeyK: 0x25,
	KeyL: 0x26,
	Semicolon: 0x27,
	Quote: 0x28,
	Backquote: 0x29,
	ShiftLeft: 0x2a,
	Backslash: 0x2b,
	KeyZ: 0x2c,
	KeyX: 0x2d,
	KeyC: 0x2e,
	KeyV: 0x2f,
	KeyB: 0x30,
	KeyN: 0x31,
	KeyM: 0x32,
	Comma: 0x33,
	Period: 0x34,
	Slash: 0x35,
	ShiftRight: 0x36,
	NumpadMultiply: 0x37,
	AltLeft: 0x38,
	Space: 0x39,
	CapsLock: 0x3a,
	F1: 0x3b,
	F2: 0x3c,
	F3: 0x3d,
	F4: 0x3e,
	F5: 0x3f,
	F6: 0x40,
	F7: 0x41,
	F8: 0x42,
	F9: 0x43,
	F10: 0x44,
	NumLock: 0x45,
	ScrollLock: 0x46,
	Numpad7: 0x47,
	Numpad8: 0x48,
	Numpad9: 0x49,
	NumpadSubtract: 0x4a,
	Numpad4: 0x4b,
	Numpad5: 0x4c,
	Numpad6: 0x4d,
	NumpadAdd: 0x4e,
	Numpad1: 0x4f,
	Numpad2: 0x50,
	Numpad3: 0x51,
	Numpad0: 0x52,
	NumpadDecimal: 0x53,
	IntlBackslash: 0x56,
	F11: 0x57,
	F12: 0x58,
	NumpadEnter: 0x1c,
	ControlRight: 0x1d,
	NumpadDivide: 0x35,
	PrintScreen: 0x37,
	AltRight: 0x38,
	Home: 0x47,
	ArrowUp: 0x48,
	PageUp: 0x49,
	ArrowLeft: 0x4b,
	ArrowRight: 0x4d,
	End: 0x4f,
	ArrowDown: 0x50,
	PageDown: 0x51,
	Insert: 0x52,
	Delete: 0x53,
	MetaLeft: 0x5b,
	MetaRight: 0x5d,
	ContextMenu: 0x5d
};

export function scancodeForCode(code: string): number | undefined {
	return CODES[code];
}

// XInput button bits expected by the host (`vigem_client::XButtons`).
const PAD = {
	A: 0x1000,
	B: 0x2000,
	X: 0x4000,
	Y: 0x8000,
	LB: 0x0100,
	RB: 0x0200,
	Back: 0x0020,
	Start: 0x0010,
	LS: 0x0040,
	RS: 0x0080,
	Up: 0x0001,
	Down: 0x0002,
	Left: 0x0004,
	Right: 0x0008,
	Guide: 0x0400
};

function gamepadButtons(buttons: readonly GamepadButton[]): number {
	let mask = 0;
	if (buttons[0]?.pressed) mask |= PAD.A;
	if (buttons[1]?.pressed) mask |= PAD.B;
	if (buttons[2]?.pressed) mask |= PAD.X;
	if (buttons[3]?.pressed) mask |= PAD.Y;
	if (buttons[4]?.pressed) mask |= PAD.LB;
	if (buttons[5]?.pressed) mask |= PAD.RB;
	if (buttons[8]?.pressed) mask |= PAD.Back;
	if (buttons[9]?.pressed) mask |= PAD.Start;
	if (buttons[10]?.pressed) mask |= PAD.LS;
	if (buttons[11]?.pressed) mask |= PAD.RS;
	if (buttons[12]?.pressed) mask |= PAD.Up;
	if (buttons[13]?.pressed) mask |= PAD.Down;
	if (buttons[14]?.pressed) mask |= PAD.Left;
	if (buttons[15]?.pressed) mask |= PAD.Right;
	if (buttons[16]?.pressed) mask |= PAD.Guide;
	return mask;
}

function axis(value: number | undefined, invert = false): number {
	const v = Math.max(-1, Math.min(1, value ?? 0)) * (invert ? -1 : 1);
	return Math.round(v * 32767);
}

export interface InputControllerOptions {
	canvas: HTMLCanvasElement;
	send: (body: EnvelopeBody) => void;
	onGamepad?: (connected: boolean, id: string) => void;
}

export class InputController {
	private readonly canvas: HTMLCanvasElement;
	private readonly send: (body: EnvelopeBody) => void;
	private readonly onGamepad: (connected: boolean, id: string) => void;
	private attached = false;
	private buttons = 0;
	private moveDx = 0;
	private moveDy = 0;
	private moveScheduled = false;
	private absoluteScheduled = false;
	private relativeRaf = 0;
	private absoluteRaf = 0;
	private lastX = 0.5;
	private lastY = 0.5;
	private padIndex = -1;
	// Last values sent, compared field by field so the 60 Hz poll does not
	// allocate a snapshot object and a JSON string every frame.
	private padSentButtons = -1;
	private padSentLx = NaN;
	private padSentLy = NaN;
	private padSentRx = NaN;
	private padSentRy = NaN;
	private padSentLt = -1;
	private padSentRt = -1;
	private padLastSent = 0;
	private raf = 0;
	private heldKeys = new Set<number>();

	constructor(options: InputControllerOptions) {
		this.canvas = options.canvas;
		this.send = options.send;
		this.onGamepad = options.onGamepad ?? (() => {});
	}

	attach(): void {
		if (this.attached) return;
		this.attached = true;
		this.canvas.addEventListener('mousedown', this.onMouseDown);
		this.canvas.addEventListener('mouseup', this.onMouseUp);
		this.canvas.addEventListener('mousemove', this.onMouseMove);
		this.canvas.addEventListener('wheel', this.onWheel, { passive: false });
		this.canvas.addEventListener('contextmenu', this.onContextMenu);
		window.addEventListener('keydown', this.onKeyDown);
		window.addEventListener('keyup', this.onKeyUp);
		window.addEventListener('blur', this.releaseAll);
		this.raf = requestAnimationFrame(this.poll);
	}

	detach(): void {
		if (!this.attached) return;
		this.attached = false;
		this.canvas.removeEventListener('mousedown', this.onMouseDown);
		this.canvas.removeEventListener('mouseup', this.onMouseUp);
		this.canvas.removeEventListener('mousemove', this.onMouseMove);
		this.canvas.removeEventListener('wheel', this.onWheel);
		this.canvas.removeEventListener('contextmenu', this.onContextMenu);
		window.removeEventListener('keydown', this.onKeyDown);
		window.removeEventListener('keyup', this.onKeyUp);
		window.removeEventListener('blur', this.releaseAll);
		cancelAnimationFrame(this.raf);
		cancelAnimationFrame(this.relativeRaf);
		cancelAnimationFrame(this.absoluteRaf);
		this.moveScheduled = false;
		this.absoluteScheduled = false;
		this.moveDx = 0;
		this.moveDy = 0;
		this.releaseAll();
		try {
			navigator.keyboard?.unlock();
		} catch {
			// not supported
		}
	}

	/**
	 * Asks for fullscreen, pointer lock and Keyboard Lock. Browsers require a
	 * user gesture, so call it from a click.
	 */
	async requestControl(): Promise<void> {
		try {
			if (document.fullscreenElement !== this.canvas) {
				await this.canvas.requestFullscreen();
			}
		} catch {
			// Fullscreen refusal is not fatal: pointer lock still works.
		}
		try {
			if (document.pointerLockElement !== this.canvas) {
				await this.canvas.requestPointerLock();
			}
		} catch {
			// Absolute pointer injection remains available without lock.
		}
		try {
			await navigator.keyboard?.lock();
		} catch {
			// Keyboard Lock is Chromium-only and needs fullscreen; plain key
			// events still reach the page outside it.
		}
	}

	get pointerLocked(): boolean {
		return document.pointerLockElement === this.canvas;
	}

	private onContextMenu = (event: Event): void => {
		event.preventDefault();
	};

	private onMouseDown = (event: MouseEvent): void => {
		this.buttons |= 1 << event.button;
		this.sendPointer(this.pointerLocked);
	};

	private onMouseUp = (event: MouseEvent): void => {
		this.buttons &= ~(1 << event.button);
		this.sendPointer(this.pointerLocked);
	};

	private onMouseMove = (event: MouseEvent): void => {
		if (this.pointerLocked) {
			this.moveDx += event.movementX;
			this.moveDy += event.movementY;
			if (!this.moveScheduled) {
				this.moveScheduled = true;
				this.relativeRaf = requestAnimationFrame(() => this.flushRelative());
			}
			return;
		}
		const rect = this.canvas.getBoundingClientRect();
		if (rect.width <= 0 || rect.height <= 0) return;
		const x = (event.clientX - rect.left) / rect.width;
		const y = (event.clientY - rect.top) / rect.height;
		this.lastX = Math.max(0, Math.min(1, x));
		this.lastY = Math.max(0, Math.min(1, y));
		// One absolute move per animation frame: a high-polling mouse fires far
		// more events than the relay or the host can use.
		if (!this.absoluteScheduled) {
			this.absoluteScheduled = true;
			this.absoluteRaf = requestAnimationFrame(() => this.flushAbsolute());
		}
	};

	private flushRelative(): void {
		this.moveScheduled = false;
		this.sendRelative();
	}

	private flushAbsolute(): void {
		this.absoluteScheduled = false;
		this.sendPointer(false);
	}

	private sendRelative(): void {
		// sint32 on the wire: a paused tab can otherwise overflow the field.
		const dx = clampDelta(this.moveDx);
		const dy = clampDelta(this.moveDy);
		this.moveDx = 0;
		this.moveDy = 0;
		this.send({
			inputPointer: {
				x: 0,
				y: 0,
				buttons: this.buttons,
				absolute: false,
				relative: true,
				moveDx: dx,
				moveDy: dy
			}
		});
	}

	private sendPointer(relative: boolean): void {
		if (relative) {
			// Even a zero delta carries the button mask, which is how the host
			// learns about clicks while pointer-locked.
			this.sendRelative();
			return;
		}
		// Re-send the last absolute position: the host treats x/y as a move.
		this.send({
			inputPointer: {
				x: this.lastX,
				y: this.lastY,
				buttons: this.buttons,
				absolute: true,
				relative: false,
				moveDx: 0,
				moveDy: 0
			}
		});
	}

	private onWheel = (event: WheelEvent): void => {
		event.preventDefault();
		this.send({
			inputScroll: {
				dx: Math.round(-event.deltaX),
				dy: Math.round(-event.deltaY)
			}
		});
	};

	private onKeyDown = (event: KeyboardEvent): void => {
		if (event.repeat) return;
		const scancode = CODES[event.code];
		if (scancode === undefined) return;
		event.preventDefault();
		this.heldKeys.add(scancode);
		this.send({ inputKey: { scancode, down: true, modifiers: 0 } });
	};

	private onKeyUp = (event: KeyboardEvent): void => {
		const scancode = CODES[event.code];
		if (scancode === undefined) return;
		event.preventDefault();
		this.heldKeys.delete(scancode);
		this.send({ inputKey: { scancode, down: false, modifiers: 0 } });
	};

	private releaseAll = (): void => {
		for (const scancode of this.heldKeys) {
			this.send({ inputKey: { scancode, down: false, modifiers: 0 } });
		}
		this.heldKeys.clear();
		if (this.buttons !== 0) {
			this.buttons = 0;
			this.sendPointer(false);
		}
	};

	private poll = (timestamp: number): void => {
		if (!this.attached) return;
		const pads = navigator.getGamepads?.() ?? [];
		let pad: Gamepad | null = null;
		for (const candidate of pads) {
			if (candidate) {
				pad = candidate;
				break;
			}
		}
		if (!pad) {
			if (this.padIndex !== -1) {
				this.padIndex = -1;
				this.padSentButtons = -1;
				this.onGamepad(false, '');
			}
			this.raf = requestAnimationFrame(this.poll);
			return;
		}
		if (this.padIndex !== pad.index) {
			this.padIndex = pad.index;
			this.onGamepad(true, pad.id);
		}
		// Read the pad once, then compare the raw values against the last send.
		// Nothing is allocated on a frame where the pad did not move.
		const buttons = gamepadButtons(pad.buttons);
		const lx = axis(pad.axes[0]);
		const ly = axis(pad.axes[1], true);
		const rx = axis(pad.axes[2]);
		const ry = axis(pad.axes[3], true);
		const lt = Math.round((pad.buttons[6]?.value ?? 0) * 255);
		const rt = Math.round((pad.buttons[7]?.value ?? 0) * 255);
		const changed =
			buttons !== this.padSentButtons ||
			lx !== this.padSentLx ||
			ly !== this.padSentLy ||
			rx !== this.padSentRx ||
			ry !== this.padSentRy ||
			lt !== this.padSentLt ||
			rt !== this.padSentRt;
		// Send on change, plus a slow heartbeat so a lost message self-heals.
		if (changed || timestamp - this.padLastSent > 500) {
			this.padSentButtons = buttons;
			this.padSentLx = lx;
			this.padSentLy = ly;
			this.padSentRx = rx;
			this.padSentRy = ry;
			this.padSentLt = lt;
			this.padSentRt = rt;
			this.padLastSent = timestamp;
			this.send({
				inputGamepad: {
					index: pad.index,
					buttons,
					thumb_lx: lx,
					thumb_ly: ly,
					thumb_rx: rx,
					thumb_ry: ry,
					left_trigger: lt,
					right_trigger: rt
				}
			});
		}
		this.raf = requestAnimationFrame(this.poll);
	};
}

function clampDelta(value: number): number {
	if (!Number.isFinite(value)) return 0;
	return Math.max(-32767, Math.min(32767, Math.round(value)));
}
