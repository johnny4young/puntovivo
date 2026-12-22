import { defineConfig } from 'vite';

// https://vitejs.dev/config
export default defineConfig(({ mode }) => ({
  define: {
    __PUNTOVIVO_E2E_BUILD__: JSON.stringify(process.env.PUNTOVIVO_E2E_BUILD === '1'),
  },
  build: {
    // sourcemaps only outside production (dev debugging); prod
    // builds ship without maps to shrink the packaged payload.
    sourcemap: mode !== 'production',
    minify: mode === 'production',
    outDir: '.vite/preload',
    rollupOptions: {
      external: ['electron'],
      output: {
        entryFileNames: '[name].cjs',
      },
    },
  },
}));
