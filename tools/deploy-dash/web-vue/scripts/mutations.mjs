// 改坏抽查的清单，给 mutation-check.mjs 用。每条：把 file 里的 find 换成 replace（find 必须正好出现一次），
// 跑 tests 里的测试文件，名字含 expect 的那条用例应该失败。what 说明这一处改坏了什么。
// 每个里程碑加自己的几条，编号以里程碑开头。
export default [
  // ── M1 外壳与基础设施 ──
  {
    id: 'm1-01',
    what: 'apiClient 不再判断答复是否过期',
    file: 'src/services/apiClient.ts',
    find: 'const stale = () => bound && h.epoch() !== epoch;',
    replace: 'const stale = () => false;',
    tests: ['tests/services/apiClient.test.ts'],
    expect: '发往当前目标的请求：等答复的时候换了服务器或站点，抛 StaleResponse'
  },
  {
    id: 'm1-02',
    what: '发往别的服务器的请求也按当前站点改写路径',
    file: 'src/services/apiClient.ts',
    find: "(base === h.activeBase() ? h.curSite() : '')",
    replace: 'h.curSite()',
    tests: ['tests/services/apiClient.test.ts'],
    expect: 'api 发往别的服务器：不改写'
  },
  {
    id: 'm1-03',
    what: 'silentAuth 的请求被 401 拒绝时也弹登录框',
    file: 'src/services/apiClient.ts',
    find: 'if (!opts.silentAuth && base === h.activeBase())',
    replace: 'if (base === h.activeBase())',
    tests: ['tests/services/apiClient.test.ts'],
    expect: 'api 401、silentAuth：不弹框，错误照样带着'
  },
  {
    id: 'm1-04',
    what: '读站点清单不再丢弃先发后到的答复',
    file: 'src/stores/fleetStore.ts',
    find: '      if (seq !== sitesSeq) return;\n',
    replace: '',
    tests: ['tests/stores/fleetStore.test.ts'],
    expect: '读站点清单 先发的后到：以后发的那次为准'
  },
  {
    id: 'm1-05',
    what: '升级弹窗开着时换服务器，不再固定看默认站点',
    file: 'src/stores/fleetStore.ts',
    find: "    if (site === undefined && ui.isModalOpen('svc-upgrade-modal')) site = '';\n",
    replace: '',
    tests: ['tests/stores/fleetStore.test.ts'],
    expect: '换服务器 升级弹窗开着：看那台的默认站点，不看它上次看的那个'
  },
  {
    id: 'm1-06',
    what: '记着的站点名和清单对的时候区分大小写',
    file: 'src/stores/fleetStore.ts',
    find: "String(r.name || '').toLowerCase() === want",
    replace: "String(r.name || '') === want",
    tests: ['tests/stores/fleetStore.test.ts'],
    expect: '读站点清单 记着的名字大小写不同：照清单里的写法，不算换站点'
  },
  {
    id: 'm1-07',
    what: '状态轮询遇到「没有这个站点」不再回到默认站点',
    file: 'src/stores/statusStore.ts',
    find: '        if (siteGone(err, fleet.curSite)) { fleet.leaveLostSite(siteGoneWhy(err)); return; }\n',
    replace: '',
    tests: ['tests/stores/statusStore.test.ts'],
    expect: '正看着的站点不在了：说明原因，回到默认站点，轮询对着默认站点重起'
  },
  {
    id: 'm1-08',
    what: '「几秒前」不再跟着每秒的时刻重算',
    file: 'src/stores/statusStore.ts',
    find: '    void ui.now;\n    const cs = connNow.value;',
    replace: '    const cs = connNow.value;',
    tests: ['tests/stores/statusStore.test.ts'],
    expect: '15 秒没有收到回应：算过期，写「几秒前」，整页标成过期；这些随每秒的时刻重算'
  },
  {
    id: 'm1-09',
    what: '文件夹不在了的站点不再置灰',
    file: 'src/components/layout/FleetSidebar.vue',
    find: " :aria-disabled=\"k.gone ? 'true' : undefined\"",
    replace: '',
    tests: ['tests/components/shell.test.ts'],
    expect: '侧栏站点行 文件夹不在了的：置灰、点不了，提示里说怎么办'
  },
  {
    id: 'm1-10',
    what: '关闭弹窗后不再把焦点还回去',
    file: 'src/stores/uiStore.ts',
    find: "    if (back && document.contains(back) && typeof back.focus === 'function') back.focus();\n",
    replace: '',
    tests: ['tests/components/overlays.test.ts'],
    expect: '关闭后焦点回到打开它之前的那个元素'
  },
  {
    id: 'm1-11',
    what: '登录框的提示文字一变就清空密码框',
    file: 'src/modals/TokenLoginModal.vue',
    find: 'watch(() => ui.tokenOpenSeq, () => {',
    replace: 'watch(() => [ui.tokenOpenSeq, ui.tokenErr], () => {',
    tests: ['tests/components/overlays.test.ts'],
    expect: '打开时账号填上次用的、密码清空；已经开着时再要求打开只换提示文字，不清掉正在输的密码'
  },
  {
    id: 'm1-12',
    what: '站点行不再优先用眼前这份状态',
    file: 'src/domain/servers.js',
    find: '  if (key === ctx.curSite && ctx.activeSiteInfo) return ctx.activeSiteInfo;\n',
    replace: '',
    tests: ['tests/domain/shell.test.ts'],
    expect: '站点行 当前站点用眼前这份状态'
  },
  {
    id: 'm1-13',
    what: '下任务被 401 拒绝时，带没带令牌的两种说法写反了',
    file: 'src/stores/jobsStore.ts',
    find: '(err.hadToken',
    replace: '(!err.hadToken',
    tests: ['tests/stores/jobsStore.test.ts'],
    expect: '下任务 401、带了令牌：说令牌不对，不说没带令牌'
  }
];
