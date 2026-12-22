import { defineConfig } from 'vite';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';

const serverRequire = createRequire(new URL('../../packages/server/package.json', import.meta.url));
const pdfWorkerPath = serverRequire.resolve('pdfjs-dist/legacy/build/pdf.worker.mjs');

// https://vitejs.dev/config
export default defineConfig(({ mode }) => ({
  plugins: [
    {
      name: 'pdfjs-node-worker-asset',
      generateBundle() {
        // PDF.js uses a fake worker under Node and imports this exact sibling
        // filename from its bundled chunk. A server-only dependency is not
        // available under node_modules in the packaged Electron application.
        this.emitFile({
          type: 'asset',
          fileName: 'pdf.worker.mjs',
          source: readFileSync(pdfWorkerPath),
        });
      },
    },
  ],
  // The output is CommonJS, so preserve the standard ESM module URL with the
  // equivalent Node value instead of allowing import.meta to degrade to {}.
  define: {
    'import.meta.url': 'require("node:url").pathToFileURL(__filename).href',
    __PUNTOVIVO_E2E_BUILD__: JSON.stringify(process.env.PUNTOVIVO_E2E_BUILD === '1'),
  },
  build: {
    // sourcemaps only outside production (dev debugging); prod
    // builds ship without maps to shrink the packaged payload.
    sourcemap: mode !== 'production',
    // Keep development readable; shipping and qualification use the same
    // compact main-process artifact instead of retaining all source text.
    minify: mode === 'production',
    // Forge's library build otherwise defaults Rolldown to the neutral
    // platform. The embedded server and Sentry contain Node-only module paths,
    // so make the main-process runtime explicit as well as defining its URL.
    rolldownOptions: {
      platform: 'node',
      // electron-updater is externalized (not bundled): it lazy-requires its
      // provider modules + reads app-update.yml at runtime, which a bundler can
      // break. It ships via electron-builder's production-dependency collection
      // into app.asar/node_modules, alongside the native addons. The serial
      // binding resolves its Node-API prebuild relative to its own package.
      external: [
        'better-sqlite3',
        'argon2',
        'electron',
        'electron-updater',
        '@serialport/bindings-cpp',
      ],
      output: {
        entryFileNames: '[name].cjs',
        // Preserve diagnostic and framework-visible function/class names.
        keepNames: true,
      },
    },
  },
  resolve: {
    // Some libs that can run in both Web and Node.js, such as `axios`, we need to tell Vite to build them in Node.js.
    mainFields: ['module', 'jsnext:main', 'jsnext'],
  },
}));
