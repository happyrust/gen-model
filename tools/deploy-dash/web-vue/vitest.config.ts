import { defineConfig } from 'vitest/config';
import vue from '@vitejs/plugin-vue';

process.env.TZ = 'Asia/Shanghai';

export default defineConfig({
  plugins: [vue()],
  test: {
    pool: 'forks',
    env: { TZ: 'Asia/Shanghai' },
    environment: 'happy-dom',
    // 和旧单测用同一个页面地址，期望值可以原样对上
    environmentOptions: { happyDOM: { url: 'http://10.0.0.5:8600/' } },
    include: ['tests/**/*.test.ts'],
    globals: false
  }
});
