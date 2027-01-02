import { defineConfig } from 'vite';
import { minifySync } from 'rolldown/experimental';
import vue from '@vitejs/plugin-vue';
import { viteSingleFile } from 'vite-plugin-singlefile';

// 开发和预览时把 /v1 代理到本机的面板代理；走查脚本缺省连 18691 端口。
const agentUrl = process.env.AGENT_URL || 'http://127.0.0.1:18691';

export default defineConfig({
  plugins: [vue(), {
    // 只压缩第三方编辑器和 Vue 核心运行时模块。保留许可证、应用代码和样式的可读性。
    name: 'compact-vendor',
    apply: 'build',
    transform(code, id) {
      const runtime = id.endsWith('/node_modules/@vue/runtime-core/dist/runtime-core.esm-bundler.js');
      if (!runtime && !/\/node_modules\/@(?:codemirror|lezer)\/[^/]+\/dist\/index\.js$/.test(id)) return;
      // Vue 仅缩短局部变量名，不改写逻辑或模块级符号，避免波及应用层的编译结果。
      const result = minifySync(id, code, runtime
        ? { mangle: { toplevel: false }, compress: false }
        : { mangle: true, compress: true });
      if (result.errors.length) throw new Error(String(result.errors[0]));
      const banner = code.match(/^\/\*[\s\S]*?\*\//)?.[0];
      return banner?.includes('@license') ? banner + '\n' + result.code : result.code;
    }
  }, viteSingleFile({ removeViteModuleLoader: true })],
  // 工作树可能通过目录联接共用依赖，保留相对模块名，避免单文件注释带入机器路径。
  resolve: { preserveSymlinks: true },
  define: {
    // 只用 <script setup>，不带选项式 API 和线上调试工具
    __VUE_OPTIONS_API__: false,
    __VUE_PROD_DEVTOOLS__: false,
    __VUE_PROD_HYDRATION_MISMATCH_DETAILS__: false
  },
  build: {
    // 产物先落在 dist/，由 scripts/gate.mjs 校验后再拷进 deploy-agent/src/dashboard.html。
    // 不要把 outDir 指到 deploy-agent/src：那是 Rust 源码目录，带上 emptyOutDir 会被清空。
    outDir: 'dist',
    emptyOutDir: true,
    target: 'es2022',
    // 不压缩：提交进库的 dashboard.html 要能看 diff、能自动合并（方案 D3）
    minify: false,
    cssMinify: false,
    // 产物里不带 JS 注释，许可证注释留着；源码里的注释照旧。代码仍按原样分行缩进，照样能看 diff，体积守住 scripts/gate.mjs 的预算
    rolldownOptions: { output: { comments: { legal: true, annotation: false, jsdoc: false } } },
    sourcemap: false,
    modulePreload: false,
    reportCompressedSize: false
  },
  server: { proxy: { '/v1': agentUrl } },
  preview: { proxy: { '/v1': agentUrl } }
});
