// 源码层门禁，接替旧 build.js 的检查（对照表见 specs/048-deploy-dash-vue/plan.md §4.1）。
// 只写方案要的规则，不引成套的推荐规则集，每条规则都能在对照表里找到出处。
import pluginVue from 'eslint-plugin-vue';
import tseslint from 'typescript-eslint';
import globals from 'globals';

const TIMER_GLOBALS = ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval'];
const RUNTIME_GLOBALS = [
  'console', 'URL', 'URLSearchParams', 'TextEncoder', 'TextDecoder', 'crypto', 'performance',
  'AbortController', 'AbortSignal', 'structuredClone', 'atob', 'btoa', 'queueMicrotask',
  'Blob', 'File', 'Headers',
];

// 不用原生 title 提示：禁止给 .title 赋值（旧门禁查的是 /\.title\s*=/）
const NO_TITLE_ASSIGN = {
  selector: "AssignmentExpression > MemberExpression.left[property.name='title']",
  message: '不用原生 title 提示，用 data-tip'
};
// 不往 window 上挂东西：走查要用的 12 个全局名只在 src/compat/ 里定义
const WINDOW_MSG = '不往 window 上挂东西；走查用的全局名只在 src/compat/ 里定义';
const NO_WINDOW_ASSIGN = [
  // window.x = …、globalThis.x = …
  { selector: "AssignmentExpression > MemberExpression.left[object.name=/^(window|globalThis|self)$/]", message: WINDOW_MSG },
  // (window as any).x = …，包括套了几层 as 的写法
  { selector: "AssignmentExpression > MemberExpression.left > TSAsExpression.object Identifier[name=/^(window|globalThis|self)$/]", message: WINDOW_MSG },
  // Object.defineProperty(window, …)、Object.assign(window, …)
  {
    selector:
      "CallExpression[callee.object.name='Object'][callee.property.name=/^(defineProperty|defineProperties|assign)$/][arguments.0.name=/^(window|globalThis|self)$/]",
    message: WINDOW_MSG
  }
];

// 不用原生弹窗，不直接写 HTML
const noNativeUi = {
  'no-alert': 'error',
  'no-restricted-properties': [
    'error',
    { property: 'innerHTML', message: '不直接写 HTML，用模板' },
    { property: 'outerHTML', message: '不直接写 HTML，用模板' },
    { property: 'insertAdjacentHTML', message: '不直接写 HTML，用模板' }
  ]
};

// 编辑器的包是运行时依赖里唯一的例外（ADR-109），只许在这一个文件里引
const EDITOR_FILE = 'src/views/data/sqlEditor.ts';
const EDITOR_ONLY = { group: ['@codemirror/*', '@lezer/*', '@surrealdb/*'], message: '编辑器的包只许在 ' + EDITOR_FILE + ' 里引（ADR-109）' };

// 分层：某个目录下的文件不得引用的模块（方案 §3.3）。同一个文件只有最后匹配的那条规则生效，所以编辑器那条每层都带上
const layer = (files, banned, why, extra = [EDITOR_ONLY]) => ({
  files,
  rules: { 'no-restricted-imports': ['error', { patterns: [{ group: banned, message: why }, ...extra] }] }
});

// domain/ 里允许用的全局名：和分类用的是同一份名单（scripts/lib/legacy.mjs），只有浏览器和 Node 都有的运行时全局和定时器。
// document、window、localStorage、fetch、location 这些不在名单里，用到就报 no-undef。ES 内建对象不用列。
const DOMAIN_GLOBALS = Object.fromEntries([...RUNTIME_GLOBALS, ...TIMER_GLOBALS].map((name) => [name, 'readonly']));

export default [
  { ignores: ['dist/**', 'node_modules/**'] },

  // .vue：解析器和处理器用插件自带的基础配置，<script lang="ts"> 交给 TS 解析器
  ...pluginVue.configs['flat/base'],
  {
    files: ['**/*.vue'],
    languageOptions: {
      parserOptions: { parser: tseslint.parser, ecmaVersion: 'latest', sourceType: 'module' },
      globals: globals.browser
    },
    rules: {
      ...noNativeUi,
      'no-restricted-syntax': ['error', NO_TITLE_ASSIGN, ...NO_WINDOW_ASSIGN],
      'vue/no-v-html': 'error',
      'vue/no-restricted-static-attribute': [
        'error',
        { key: 'title', message: '不用原生 title 提示，用 data-tip' },
        { key: '/^on[a-z]+$/', message: '不写内联事件处理，用 @事件 绑定' }
      ],
      'vue/no-restricted-v-bind': ['error', { argument: 'title', message: '不用原生 title 提示，用 data-tip' }]
    }
  },

  // .ts：源码和测试
  {
    files: ['src/**/*.ts', 'tests/**/*.ts', '*.config.ts'],
    languageOptions: {
      parser: tseslint.parser,
      parserOptions: { ecmaVersion: 'latest', sourceType: 'module' },
      globals: { ...globals.browser, ...globals.node }
    },
    rules: {
      ...noNativeUi,
      'no-restricted-syntax': ['error', NO_TITLE_ASSIGN, ...NO_WINDOW_ASSIGN]
    }
  },

  // compat/：唯一允许往 window 上挂东西的地方
  {
    files: ['src/compat/**/*.ts'],
    rules: { 'no-restricted-syntax': ['error', NO_TITLE_ASSIGN] }
  },

  // domain/：纯 JS 的 ES 模块，从旧分片逐字节照搬（方案 §3.4）
  {
    files: ['src/domain/**/*.js'],
    languageOptions: { ecmaVersion: 'latest', sourceType: 'module', globals: DOMAIN_GLOBALS },
    rules: {
      // 接替旧门禁的「未定义名字」检查，同时保证 domain 不碰浏览器全局
      'no-undef': 'error',
      // ES 模块按严格模式执行，旧分片是普通脚本：这两条找出行为可能不同的写法
      'no-invalid-this': 'error',
      'prefer-rest-params': 'error',
      'no-restricted-imports': ['error', { patterns: [{ regex: '^(?!\\./[^/]+$)', message: 'domain 只能引同目录文件' }] }],
      'no-restricted-syntax': [
        'error',
        { selector: 'ExportDefaultDeclaration', message: 'domain 只用 export function 和 export const' },
        { selector: 'ExportAllDeclaration', message: 'domain 不做重新导出' },
        { selector: 'ExportNamedDeclaration[source]', message: 'domain 不做重新导出' },
        { selector: 'ExportNamedDeclaration[declaration=null]', message: 'domain 不用 export { } 列表' }
      ]
    }
  },

  // 分层规则
  layer(
    ['src/services/**'],
    ['vue', 'pinia', '**/stores/**', '**/composables/**', '**/components/**', '**/views/**', '**/modals/**', '**/compat/**'],
    'services 只能依赖 domain'
  ),
  layer(
    ['src/composables/**'],
    ['pinia', '**/stores/**', '**/services/**', '**/components/**', '**/views/**', '**/modals/**', '**/compat/**'],
    'composables 只能依赖 vue'
  ),
  layer(
    ['src/stores/**'],
    ['**/components/**', '**/views/**', '**/modals/**', '**/compat/**'],
    'stores 不能依赖组件层'
  ),
  layer(
    ['src/components/**', 'src/views/**', 'src/modals/**'],
    ['**/services/**', '**/compat/**'],
    '组件层通过 store 访问接口，不直接引 services'
  ),
  // 入口、App.vue、compat/ 也不许引编辑器的包
  { files: ['src/*.ts', 'src/*.vue', 'src/compat/**'], rules: { 'no-restricted-imports': ['error', { patterns: [EDITOR_ONLY] }] } },
  // 编辑器的包只在这一个文件里引；组件层的其它规矩照旧
  layer([EDITOR_FILE], ['**/services/**', '**/compat/**'], '组件层通过 store 访问接口，不直接引 services', []),

  // 构建脚本和配置文件：Node 环境
  {
    files: ['scripts/**/*.mjs', 'eslint.config.js'],
    languageOptions: { ecmaVersion: 'latest', sourceType: 'module', globals: globals.node },
    rules: { 'no-undef': 'error' }
  }
];
