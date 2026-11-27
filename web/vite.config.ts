import { defineConfig, loadEnv } from 'vite';
import react from '@vitejs/plugin-react';

export default defineConfig(({ mode }) => {
  const env = loadEnv(mode, '.', 'LUMEN_');
  const proxy = { '/api': env.LUMEN_API_TARGET || 'http://127.0.0.1:7787' };
  return {
    plugins: [react()],
    base: './',
    build: { outDir: 'dist' },
    server: { proxy },
    preview: { proxy },
  };
});
