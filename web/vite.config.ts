import react from '@vitejs/plugin-react';
import { defineConfig } from 'vitest/config';

const daemonUrl = process.env.GRAFR_DAEMON_URL ?? 'http://127.0.0.1:7878';

export default defineConfig({
  plugins: [react()],
  server: {
    proxy: {
      '/api': {
        target: daemonUrl,
        changeOrigin: true,
        ws: true,
      },
      '/mcp': {
        target: daemonUrl,
        changeOrigin: true,
      },
      '/health': {
        target: daemonUrl,
        changeOrigin: true,
      },
    },
  },
  worker: {
    format: 'es',
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    sourcemap: false,
    chunkSizeWarningLimit: 2500,
    rolldownOptions: {
      output: {
        manualChunks(id) {
          if (
            id.includes('/node_modules/react/') ||
            id.includes('/node_modules/react-dom/') ||
            id.includes('/node_modules/scheduler/')
          ) {
            return 'vendor-react';
          }
          if (
            id.includes('/node_modules/@xyflow/') ||
            id.includes('/node_modules/d3-') ||
            id.includes('/node_modules/zustand/')
          ) {
            return 'vendor-xyflow';
          }
          return undefined;
        },
      },
      onwarn(warning, warn) {
        if (warning.code === 'MODULE_LEVEL_DIRECTIVE') {
          return;
        }
        warn(warning);
      },
    },
  },
  test: {
    globals: true,
    environment: 'jsdom',
    setupFiles: ['./src/test-setup.ts'],
    css: true,
  },
});
