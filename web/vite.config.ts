import { defineConfig } from 'vitest/config';
import { svelte } from '@sveltejs/vite-plugin-svelte';

// `npm run dev` proxies the API to a device: DEVICE=https://192.168.1.102
const device = process.env.DEVICE ?? 'https://libretouch.local';

// The app with a simulated speaker, at any address: see src/demo/main.ts.
const demo = {
  name: 'demo',
  transformIndexHtml: {
    order: 'pre' as const,
    handler: (html: string) => html.replace('/src/main.ts', '/src/demo/main.ts'),
  },
};

export default defineConfig(({ mode }) => ({
  plugins: [svelte(), mode === 'demo' && demo],
  base: mode === 'demo' ? './' : '/',
  build: {
    outDir: mode === 'demo' ? 'dist-demo' : 'dist',
    target: 'es2022',
    // The device serves the app under a strict Content-Security-Policy:
    // no inline scripts or styles, so everything goes into files.
    assetsInlineLimit: 0,
    cssCodeSplit: false,
    // The notices of what is bundled, linked from the settings. As .txt
    // because the device serves that as text.
    license: { fileName: 'licenses.txt' },
  },
  server: {
    proxy: {
      '/api': { target: device, changeOrigin: true, secure: false },
    },
  },
  test: {
    environment: 'node',
  },
}));
