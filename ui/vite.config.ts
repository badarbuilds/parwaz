import { defineConfig } from 'vite';
import { fileURLToPath } from 'node:url';

// The provider catalog lives outside the ui root (app/catalog/providers.json,
// owned by Lane B). fs.allow lets the dev server serve it, and the
// import.meta.glob in src/providers.ts bundles it when present while still
// building cleanly when it is absent (built-in fallback list is used then).
export default defineConfig({
  clearScreen: false,
  server: {
    port: 5173,
    strictPort: true,
    fs: { allow: [fileURLToPath(new URL('..', import.meta.url))] },
  },
  build: {
    target: 'es2022',
    outDir: 'dist',
    emptyOutDir: true,
  },
});
