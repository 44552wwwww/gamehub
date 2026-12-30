import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'
import packageJson from './package.json'

export default defineConfig({
  define: {
    __APP_VERSION__: JSON.stringify(packageJson.version),
    __APP_RELEASE_TAG__: JSON.stringify(packageJson.releaseTag ?? ''),
  },
  plugins: [vue()],
  clearScreen: false,
  server: {
    host: '127.0.0.1',
    port: 1420,
    strictPort: true,
    watch: {
      // Rust 构建会锁住 target 内 DLL；不能把编译产物交给 Vite 文件监听器。
      ignored: ['**/src-tauri/**', '**/.dev-data/**', '**/coverage/**'],
    },
  },
  envPrefix: ['VITE_', 'TAURI_'],
  build: {
    target: 'es2022',
    sourcemap: true,
  },
  test: {
    environment: 'node',
    include: ['src/**/*.test.ts'],
    coverage: {
      provider: 'v8',
      reporter: ['text', 'json-summary'],
      include: ['src/ipc/client.ts', 'src/state/library.ts', 'src/state/tasks.ts', 'src/state/submission.ts'],
    },
  },
})
