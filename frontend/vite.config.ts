import { defineConfig } from 'vitest/config';
import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';

export default defineConfig({
  plugins: [react(), tailwindcss()],
  // Use one React instance across the app and WiUI.
  resolve: { dedupe: ["react", "react-dom"] },
  test: {
    environment: 'jsdom',
    globals: true,
    setupFiles: ['./src/test-setup.ts'],
    // Interaction-heavy React tests exceed the 5s default on loaded Windows runners.
    testTimeout: 15000,
  },
});
