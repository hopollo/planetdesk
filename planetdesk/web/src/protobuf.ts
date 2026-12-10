// Thin typed facade over protobufjs and the checked-in descriptor generated
// from rust/crates/protocol/proto/planetdesk.proto. Keeping one descriptor
// means the browser and the QUIC host agree on field numbers and oneof tags.
import protobuf from 'protobufjs';
import descriptor from './descriptor.js';

const root = protobuf.Root.fromJSON(descriptor as unknown as protobuf.INamespace);

export const Envelope = root.lookupType('planetdesk.v1.Envelope');

/** Body field names of the Envelope oneof, matching the proto. */
export type EnvelopeField =
	| 'hello'
	| 'capabilities'
	| 'ping'
	| 'pong'
	| 'captureDescribe'
	| 'captureSelect'
	| 'captureUpdate'
	| 'captureState'
	| 'inputTouch'
	| 'inputPointer'
	| 'inputKey'
	| 'inputScroll'
	| 'inputGamepad'
	| 'clipboardSet'
	| 'clipboardNotify'
	| 'fileList'
	| 'fileStat'
	| 'fileRequest'
	| 'fileChunk'
	| 'fileUpload'
	| 'systemAction'
	| 'systemMetrics'
	| 'processList'
	| 'privacyScreenSet'
	| 'drawStroke'
	| 'drawClear'
	| 'drawToggle'
	| 'qosReport'
	| 'errorReport'
	| 'audioControl'
	| 'virtualDisplay';

export type EnvelopeBody = Partial<Record<EnvelopeField, Record<string, unknown>>>;

export interface EnvelopeMessage extends EnvelopeBody {
	seq?: number | string;
}

/** Encodes an Envelope. protobufjs accepts the oneof field directly. */
export function encodeEnvelope(message: EnvelopeMessage): Uint8Array {
	// The descriptor uses camelCase names; callers may write proto snake_case.
	const camel = camelize(message) as EnvelopeMessage;
	const err = Envelope.verify(camel);
	if (err) throw new Error(`invalid envelope: ${err}`);
	return Envelope.encode(Envelope.fromObject(camel)).finish();
}

function camelize(value: unknown): unknown {
	if (Array.isArray(value)) return value.map(camelize);
	if (!value || typeof value !== 'object' || value instanceof Uint8Array) return value;
	const out: Record<string, unknown> = {};
	for (const [k, v] of Object.entries(value)) {
		out[k.replace(/_([a-z0-9])/g, (_, c: string) => c.toUpperCase())] = camelize(v);
	}
	return out;
}

/** Adds a snake_case alias next to every camelCase key so both spellings read. */
function aliasSnake(value: unknown): unknown {
	if (Array.isArray(value)) return value.map(aliasSnake);
	if (!value || typeof value !== 'object' || value instanceof Uint8Array) return value;
	const out: Record<string, unknown> = {};
	for (const [k, v] of Object.entries(value)) {
		const val = aliasSnake(v);
		out[k] = val;
		const snake = k.replace(/[A-Z]/g, (c) => '_' + c.toLowerCase());
		if (snake !== k) out[snake] = val;
	}
	return out;
}

export interface DecodedEnvelope extends EnvelopeBody {
	seq?: number;
}

export function decodeEnvelope(data: Uint8Array): DecodedEnvelope {
	return aliasSnake(
		Envelope.toObject(Envelope.decode(data), {
			oneofs: true,
			defaults: false,
			longs: Number
		})
	) as DecodedEnvelope;
}
