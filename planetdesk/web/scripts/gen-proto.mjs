// Regenerates the embedded protobuf descriptor from the Rust protocol crate.
// Usage: npm run proto
import { execFileSync } from 'node:child_process';
import { createRequire } from 'node:module';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..');
const proto = resolve(root, '..', 'rust', 'crates', 'protocol', 'proto', 'planetdesk.proto');
const output = resolve(root, 'src', 'descriptor.ts');

const require = createRequire(import.meta.url);
let pbjs;
try {
	pbjs = require.resolve('protobufjs-cli/bin/pbjs', { paths: [root] });
} catch {
	console.error('protobufjs-cli is not installed. Run `npm install` first.');
	process.exit(1);
}

const temp = mkdtempSync(join(tmpdir(), 'planetdesk-proto-'));
const jsonPath = join(temp, 'planetdesk.json');
try {
	execFileSync(process.execPath, [pbjs, '-t', 'json', '-o', jsonPath, proto], {
		stdio: 'inherit'
	});
	const json = readFileSync(jsonPath, 'utf8').trim();
	writeFileSync(
		output,
		`// Generated from rust/crates/protocol/proto/planetdesk.proto by scripts/gen-proto.mjs. Do not edit.\nexport default ${json};\n`,
		'utf8'
	);
	console.log(`wrote ${output}`);
} finally {
	rmSync(temp, { recursive: true, force: true });
}
