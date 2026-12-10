import { defineConfig } from 'vite';

// Library build. `npm run bundle` produces bundle/planetdesk-web.js: one ESM file
// with protobufjs inlined, which is what the website copies into its route so
// deployment does not depend on this sibling folder.
export default defineConfig({
	build: {
		outDir: 'bundle',
		lib: {
			entry: 'src/index.ts',
			formats: ['es'],
			fileName: () => 'planetdesk-web.js'
		},
		sourcemap: true,
		minify: false,
		target: 'es2022'
	}
});
