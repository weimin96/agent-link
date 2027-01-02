import { defineConfig } from 'vitest/config';
import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';
import {readFileSync} from 'node:fs';
import {fileURLToPath} from 'node:url';

// Expose only the reviewed changelog, not the repository outside Vite's root.
const changelogPath=fileURLToPath(new URL('../CHANGELOG.md',import.meta.url));
const changelogPlugin={
  name:'agentlink-changelog',
  resolveId(id:string){if(id==='virtual:agentlink-changelog')return '\0'+id;},
  load(this:{addWatchFile(path:string):void},id:string){
    if(id!=='\0virtual:agentlink-changelog')return;
    this.addWatchFile(changelogPath);
    return 'export default '+JSON.stringify(readFileSync(changelogPath,'utf8'));
  },
};

export default defineConfig({
  plugins: [changelogPlugin,react(), tailwindcss()],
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
