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
  },

  // ── M2 概览、增量任务、任务记录 ──
  {
    id: 'm2-01',
    what: '历史不满 1 分钟也给磁盘趋势',
    file: 'src/domain/status.js',
    find: '  if (spanMin < 1) return null;',
    replace: '  if (spanMin < 0) return null;',
    tests: ['tests/domain/overview.test.ts'],
    expect: '历史不满 1 分钟、或不足两个点：还说不出趋势'
  },
  {
    id: 'm2-02',
    what: 'rs-server 没起好时 plant-ui 的链接照样能点',
    file: 'src/domain/status.js',
    find: "  if (rs.state === 'ok') return { plantUi: urls.rs_server, why: '', backend };",
    replace: "  if (rs) return { plantUi: urls.rs_server, why: '', backend };",
    tests: ['tests/domain/overview.test.ts'],
    expect: 'plantUiLinks rs-server 没起好：plant-ui 置灰'
  },
  {
    id: 'm2-03',
    what: '启动任务做完以后，等着的 plant-ui 等待页不从名单里划掉',
    file: 'src/domain/status.js',
    find: '  pending.delete(String(j.id));\n',
    replace: '',
    tests: ['tests/domain/overview.test.ts'],
    expect: 'settlePlantUiOpen 只收一次'
  },
  {
    id: 'm2-04',
    what: '状态格子一格里不再取最差的，后来的盖掉前面的',
    file: 'src/domain/status.js',
    find: '    if (c && (!cells[i] || SEV[c] > SEV[cells[i]])) cells[i] = c;',
    replace: '    if (c) cells[i] = c;',
    tests: ['tests/domain/overview.test.ts'],
    expect: '状态格子：30 格、每格 30 秒、最右边是现在；一格里取最差的'
  },
  {
    id: 'm2-05',
    what: '明确选了「不对比」还是自动找一台来比',
    file: 'src/domain/upgrade.js',
    find: "  if (pref === '__none__') return null;\n",
    replace: '',
    tests: ['tests/domain/overview.test.ts'],
    expect: '显式选不对比时返回 null'
  },
  {
    id: 'm2-06',
    what: '守护开关发反了：开着点一下还是发开',
    file: 'src/stores/statusStore.ts',
    find: '    const on = !wd.enabled;',
    replace: '    const on = wd.enabled;',
    tests: ['tests/stores/statusStore.test.ts'],
    expect: '守护开关 开着点一下发关、关着点一下发开，发完刷新'
  },
  {
    id: 'm2-07',
    what: '点服务名打开网页时不再顺手换日志来源',
    file: 'src/stores/statusStore.ts',
    find: '    if (switchLog) useLogStore().setLogSource(svc);\n',
    replace: '',
    tests: ['tests/stores/statusStore.test.ts'],
    expect: 'openServiceWeb rs_server 正常：同步切到 rs_server 日志'
  },
  {
    id: 'm2-08',
    what: '历史曲线每收到一份状态就采一个点，不等满 5 秒',
    file: 'src/stores/statusStore.ts',
    find: ' || now - histLastAt < HIST_STEP - 250) return;',
    replace: ') return;',
    tests: ['tests/stores/statusStore.test.ts'],
    expect: '收到状态就采第一个点，之后满 5 秒才再采；连接不正常时不采'
  },
  {
    id: 'm2-09',
    what: '最近做完的任务没换，也当成有任务刚做完',
    file: 'src/stores/jobsStore.ts',
    find: '    } else if (id && id !== lastJobId) {',
    replace: '    } else if (id) {',
    tests: ['tests/stores/jobsStore.test.ts'],
    expect: '第一份状态只记起点（顺便看最近一次自检），不把以前做完的任务当成刚做完'
  },
  {
    id: 'm2-10',
    what: '又点了另一条任务，前一条迟到的答复不再作废',
    file: 'src/stores/jobsStore.ts',
    find: '    const seq = ++outSeq;',
    replace: '    const seq = outSeq;',
    tests: ['tests/stores/jobsStore.test.ts'],
    expect: '又点了另一条：前一条还在路上的答复作废'
  },
  {
    id: 'm2-11',
    what: '等人回答「要不要强行停止」的时候换了目标，照样去停',
    file: 'src/stores/jobsStore.ts',
    find: '      if (fleet.epoch !== ep || !ok) return;',
    replace: '      if (!ok) return;',
    tests: ['tests/stores/jobsStore.test.ts'],
    expect: '停止一个服务没执行：确认后强行停的还是那一个服务；不确认就不停；等人回答的时候换了目标也不停'
  },
  {
    id: 'm2-12',
    what: '人往上翻以后，不再记新来了几行日志',
    file: 'src/stores/logStore.ts',
    find: '      else logUnseen.value += appended;',
    replace: '      else logUnseen.value += 0;',
    tests: ['tests/stores/logStore.test.ts'],
    expect: '新来的行接在后面；人往上翻以后不再跟随，记着新来了几行'
  },
  {
    id: 'm2-13',
    what: '按级别或关键字筛日志时，「中间有几行没取」的占位行照样显示',
    file: 'src/stores/logStore.ts',
    find: "      if (ln.gap) return !q && logLevel.value === 'all';",
    replace: '      if (ln.gap) return true;',
    tests: ['tests/stores/logStore.test.ts'],
    expect: '页面里只留最近 800 行；中间没取的用一行占位（筛选时不显示占位）'
  },
  {
    id: 'm2-14',
    what: '清空日志的搜索词以后不马上恢复，也要等 180 毫秒',
    file: 'src/views/overview/LogCard.vue',
    find: '  if (!q) { log.renderLogs(); return; }\n',
    replace: '',
    tests: ['tests/components/logCard.test.ts'],
    expect: '搜索：输入停 180 毫秒再筛，命中的字标出来'
  },
  {
    id: 'm2-15',
    what: '做完但退出码不是 0 的任务也写成「完成」',
    file: 'src/views/jobs/JobStateCell.vue',
    find: "  if (j.state === 'done' && !j.exit_code) return plain('ok');",
    replace: "  if (j.state === 'done') return plain('ok');",
    tests: ['tests/components/jobs.test.ts'],
    expect: '做完但退出码不是 0：红底「失败」，后面写退出码'
  },
  {
    id: 'm2-16',
    what: '置灰的版本标签点了照样有反应',
    file: 'src/views/overview/ServiceVersionCell.vue',
    find: '  if (v.value.upOff) return;\n',
    replace: '',
    tests: ['tests/components/overview.test.ts'],
    expect: '置灰的版本标签（aria-disabled）点了不动'
  },
  {
    id: 'm2-17',
    what: '「增量任务」页签上的角标只数排队的，不数挂起的',
    file: 'src/components/layout/TopHeader.vue',
    find: '  return js ? (js.queued || 0) + (js.held || 0) : 0;',
    replace: '  return js ? (js.queued || 0) : 0;',
    tests: ['tests/components/queue.test.ts'],
    expect: '页签上的角标是排队加挂起的批数'
  },
  {
    id: 'm2-18',
    what: '守护没暂停这个服务，菜单里也出「恢复自动重启」',
    file: 'src/components/pops/ServiceRowMenu.vue',
    find: 'const showWdResume = !!(wdSvc && wdSvc.paused);',
    replace: 'const showWdResume = !!wdSvc;',
    tests: ['tests/components/overview.test.ts'],
    expect: '守护菜单 没暂停：没有'
  },
  {
    id: 'm2-19',
    what: '增量同步开关置灰时不再单说「后端连不上数据库」，当成后端没在跑',
    file: 'src/components/layout/HeroStatusRow.vue',
    find: "backendNoDb(st) ? '后端连不上数据库，现在改不了' : backendUnresponsive(st) ? ",
    replace: 'backendUnresponsive(st) ? ',
    tests: ['tests/components/overview.test.ts'],
    expect: '队列开关 连不上数据库优先'
  },
  {
    id: 'm2-20',
    what: '对比下拉框选「添加…」也当成换了对比对象',
    file: 'src/stores/upgradeStore.ts',
    find: "    if (val === '__add__') {",
    replace: "    if (val === '__never__') {",
    tests: ['tests/components/overview.test.ts'],
    expect: '换了对比对象：记进浏览器并去读对方的版本（不带站点）；选「添加…」不算换'
  },
  {
    id: 'm2-21',
    what: '解析保存还没有总数时，「正在跑」卡片不再说明不估剩余时间',
    file: 'src/views/queue/QueueRunningCard.vue',
    find: '  if ((b.data && b.data.pct === null && b.data.fill > 0) || (b.units && b.units.pct === null)) left.push(',
    replace: '  if (b.units && b.units.pct === null) left.push(',
    tests: ['tests/components/queue.test.ts'],
    expect: '增量任务 没有总数：卡片底下说不估剩余'
  },

  // ── M3 设计库、房间、设置 ──
  {
    id: 'm3-01',
    what: '房间模型有缺口、勾了「已知悉」，生成模型的请求里不带 allow_degraded_rooms',
    file: 'src/stores/dbnumsStore.ts',
    find: "if (b && b.room_status === 'degraded' && allowDegraded.value) args.allow_degraded_rooms = true;",
    replace: 'if (false) args.allow_degraded_rooms = true;',
    tests: ['tests/stores/dbnumsStore.test.ts'],
    expect: '有缺口、勾了「已知悉」：请求里带上 allow_degraded_rooms'
  },
  {
    id: 'm3-02',
    what: '重读设计库列表以后，已经不在列表里的库号还算勾选',
    file: 'src/stores/dbnumsStore.ts',
    find: 'for (const n of [...selected.value]) if (!have.has(n)) selected.value.delete(n);',
    replace: 'void have;',
    tests: ['tests/stores/dbnumsStore.test.ts'],
    expect: 'GET /v1/dbnums，读到就换上；列表里已经没有的库不再算勾选'
  },
  {
    id: 'm3-03',
    what: '状态里和房间页有关的几样没变，房间页也重画',
    file: 'src/stores/roomsStore.ts',
    find: 'if (syncKey === key) return;',
    replace: 'if (syncKey === key && false) return;',
    tests: ['tests/components/rooms.test.ts'],
    expect: 'syncRoomsView 和这一页有关的几样没变：不读、不动页面'
  },
  {
    id: 'm3-04',
    what: '连着读两次房间清单，先发的晚到会盖掉后发的',
    file: 'src/stores/roomsStore.ts',
    find: 'if (mine !== st.reads) return;',
    replace: 'if (mine !== st.reads && false) return;',
    tests: ['tests/components/rooms.test.ts'],
    expect: 'loadRooms 连着发两次：只认后发的那次，先发的晚到也不盖'
  },
  {
    id: 'm3-05',
    what: '面板服务的能力表里没有 rooms 也去读房间清单',
    file: 'src/stores/roomsStore.ts',
    find: "if (info && Array.isArray(info.caps) && !info.caps.includes('rooms')) {",
    replace: 'if (false) {',
    tests: ['tests/components/rooms.test.ts'],
    expect: 'loadRooms 能力表里没有 rooms：不发请求，直接写那句话'
  },
  {
    id: 'm3-06',
    what: '切换服务器时房间页「欠过」的记号不清',
    file: 'src/stores/roomsStore.ts',
    find: '    st.wasOwed = false;\n    syncKey = undefined;',
    replace: '    syncKey = undefined;',
    tests: ['tests/components/rooms.test.ts'],
    expect: '欠账清了 切换服务器：「欠过」的记号清掉'
  },
  {
    id: 'm3-07',
    what: '房间规则没热更新到后端，「保存并重新初始化」也往下做',
    file: 'src/stores/roomsStore.ts',
    find: 'if (res.applied_live === false) return;',
    replace: 'if (res.applied_live === "never") return;',
    tests: ['tests/stores/roomsStore.test.ts'],
    expect: '保存并重新初始化：规则没热更新到后端就到此为止'
  },
  {
    id: 'm3-08',
    what: '老代理（没读到房间配置）时，设置页那一套房间规则也并进保存的请求体',
    file: 'src/stores/roomsStore.ts',
    find: "if (!configRooms.value && prefix === 'cfg') return { body: {}, apiBody: {}, err: '', changed: false };",
    replace: '',
    tests: ['tests/stores/roomsStore.test.ts'],
    expect: '设置页那一套在没读到房间配置时不算（老代理）'
  },
  {
    id: 'm3-09',
    what: '分批画：补到一半又画了别的，旧的那一轮还往表里补',
    file: 'src/composables/useChunkedList.ts',
    find: 'if (mine !== seq) return;',
    replace: 'if (mine !== seq && false) return;',
    tests: ['tests/components/rooms.test.ts'],
    expect: '分批画 旧的那一轮轮到了：不再往表里补'
  },
  {
    id: 'm3-10',
    what: '分批画：条件没变、清单读了新的，头一批只写 300 行，滚到深处的人被顶走',
    file: 'src/composables/useChunkedList.ts',
    find: 'if (same) first = Math.max(first, opts.inView ? opts.inView() : 0);',
    replace: 'if (same) first = Math.max(first, 0);',
    tests: ['tests/components/rooms.test.ts'],
    expect: '分批画 条件没变、清单读了新的：滚动位置不动，头一批写到眼下看着的那一行'
  },
  {
    id: 'm3-11',
    what: '分批画：换了筛选或排序，表不滚回顶上',
    file: 'src/composables/useChunkedList.ts',
    find: 'else if (opts.onCondChange) opts.onCondChange();',
    replace: '',
    tests: ['tests/components/rooms.test.ts'],
    expect: '分批画 换了条件（清掉搜索词）：表滚回顶上，头一批还是 300 行'
  },
  {
    id: 'm3-12',
    what: '房间表的行缓存不跟着重画失效（表身换掉以后还拿旧行来用）',
    file: 'src/views/rooms/RoomsView.vue',
    find: 'v-memo="[r, v.counts, repaint]"',
    replace: 'v-memo="[r, v.counts]"',
    tests: ['tests/components/rooms.test.ts'],
    expect: '分批画 切换服务器：表清空'
  },
  {
    id: 'm3-13',
    what: '房间页的房间模型开关关掉以后，「预览房间号」还能点',
    file: 'src/views/rooms/RoomRulePanel.vue',
    find: 'id="rm-btn-room-preview" type="button" :disabled="off || p.previewing"',
    replace: 'id="rm-btn-room-preview" type="button" :disabled="p.previewing"',
    tests: ['tests/components/rooms.test.ts'],
    expect: '关掉开关：五栏和预览、重新初始化置灰'
  },
  {
    id: 'm3-14',
    what: '只有一个站点时保存前也去读站点清单',
    file: 'src/stores/configStore.ts',
    find: "if (!hasSitesCap(fleet.agentInfo) || !Array.isArray(rows) || rows.length < 2) return '';",
    replace: "if (!hasSitesCap(fleet.agentInfo) || !Array.isArray(rows) || rows.length < 1) return '';",
    tests: ['tests/stores/configStore.test.ts'],
    expect: '保存前对照 没有清单、或者只有一个站点：什么都不发'
  },
  {
    id: 'm3-15',
    what: '保存并重新部署被挡住时，不说服务已经被这次操作停了',
    file: 'src/stores/configStore.ts',
    find: 'saveClashNote(e, portsSaved, stopped)',
    replace: 'saveClashNote(e, portsSaved, false)',
    tests: ['tests/stores/configStore.test.ts'],
    expect: '保存并重新部署 停了服务以后写端口被拒绝'
  },
  {
    id: 'm3-16',
    what: '跳到设置页的某一组时等设置读完等太久',
    file: 'src/stores/configStore.ts',
    find: 'if (!done) setTimeout(go, 1500);',
    replace: 'if (!done) setTimeout(go, 15000);',
    tests: ['tests/stores/configStore.test.ts'],
    expect: 'gotoConfigGroup 等读取最多等 1.5 秒'
  },
  {
    id: 'm3-17',
    what: '前一次读设置读完就清掉「正在读」，不管后一次还在读',
    file: 'src/stores/configStore.ts',
    find: 'if (loading === mine) loading = null;',
    replace: 'loading = null;',
    tests: ['tests/stores/configStore.test.ts'],
    expect: 'loadConfig 前一次读完、后一次还在读：记着的是后一次，跳转接着等'
  },
  {
    id: 'm3-18',
    what: '只保存成功后紧接着的那次重新读取把「已保存」的提示清掉',
    file: 'src/stores/configStore.ts',
    find: "if (keepMsg !== true) msgText.value = '';",
    replace: "msgText.value = '';",
    tests: ['tests/stores/configStore.test.ts'],
    expect: '只保存成功、重新读取完以后，「已保存」的提示还在'
  },
  {
    id: 'm3-19',
    what: '工程名锁把不是 true 的值也当成锁着',
    file: 'src/stores/configStore.ts',
    find: 'nameLocked.value = res.project_name_locked === true;',
    replace: 'nameLocked.value = !!res.project_name_locked;',
    tests: ['tests/components/config.test.ts'],
    expect: '工程名锁 不是 true 的值不当锁'
  },
  {
    id: 'm3-20',
    what: '滚动时判断亮哪组的线不再比按钮条下沿低 12px',
    file: 'src/views/config/ConfigView.vue',
    find: 'const line = bar.getBoundingClientRect().bottom + 12;',
    replace: 'const line = bar.getBoundingClientRect().bottom;',
    tests: ['tests/components/config.test.ts'],
    expect: 'spyConfigGroups 刚跳到数据库（落点在线内）亮数据库'
  },
  {
    id: 'm3-21',
    what: '切到设置页那一下就量各组的位置（这一页还藏着）',
    file: 'src/views/config/ConfigView.vue',
    find: "if (view && view.classList.contains('hidden') && ui.curView === 'config') void nextTick(fn);",
    replace: 'if (false) void nextTick(fn);',
    tests: ['tests/components/config.test.ts'],
    expect: '切过来那一下这一页还藏着'
  },

  // ── M4 弹窗：版本与升级、创建站点、连接 / 分享 / 导入 ──
  {
    id: 'm4-01',
    what: '读本机装着的版本不再写明默认站点（看着别的站点时会去读那个站点读不到的版本）',
    file: 'src/stores/upgradeStore.ts',
    find: "const res = await api('/v1/services/versions', { site: '' });",
    replace: "const res = await api('/v1/services/versions', {});",
    tests: ['tests/stores/upgradeStore.test.ts'],
    expect: '读版本信息 看着默认站点：照常读，请求指明默认站点'
  },
  {
    id: 'm4-02',
    what: '推包签名只签路径不签查询参数（service、rel_path、offset 可以被换掉）',
    file: 'src/stores/upgradeStore.ts',
    find: 'return await buildUpgradeUseHeaders(bodyBytes, base, ep, svcPushUse(method, urlPath));',
    replace: "return await buildUpgradeUseHeaders(bodyBytes, base, ep, svcPushUse(method, urlPath.split('?')[0]));",
    tests: ['tests/stores/upgradeStore.test.ts'],
    expect: '仅推送暂存：先领 nonce，再把文件 PUT 上去'
  },
  {
    id: 'm4-03',
    what: '服务端没设密钥时也索要升级密钥',
    file: 'src/stores/upgradeStore.ts',
    find: 'if (!rawKey && invKnown && !srvId && !keyDisabledByPolicy) return {};',
    replace: 'if (false) return {};',
    tests: ['tests/stores/upgradeStore.test.ts'],
    expect: 'buildSvcPushHeaders 无 release.json 且免密钥时直接放行不索要密钥'
  },
  {
    id: 'm4-04',
    what: '升级密钥写进了浏览器存储',
    file: 'src/stores/upgradeStore.ts',
    find: "upgradeKeys[fleet.activeBase || ''] = (form.read().key || '').trim();",
    replace: "upgradeKeys[fleet.activeBase || ''] = (form.read().key || '').trim(); sessionStorage.setItem('aios_upgrade_key', upgradeKeys[fleet.activeBase || '']);",
    tests: ['tests/stores/upgradeStore.test.ts'],
    expect: '升级密钥只在内存里'
  },
  {
    id: 'm4-05',
    what: '移除服务器时不丢掉它的升级密钥',
    file: 'src/stores/upgradeStore.ts',
    find: 'delete upgradeKeys[base];',
    replace: 'void 0;',
    tests: ['tests/stores/upgradeStore.test.ts'],
    expect: '移除服务器：它的升级密钥、升级状态和历史一起丢掉'
  },
  {
    id: 'm4-06',
    what: '状态轮询每来一份就重画升级弹窗，不看运行状态变没变',
    file: 'src/stores/upgradeStore.ts',
    find: 'if (runStateSig(runSvcOf(upgradeModalSvc.value)) !== upgradeRunSig) renderUpgradeModal();',
    replace: 'renderUpgradeModal();',
    tests: ['tests/stores/upgradeStore.test.ts'],
    expect: 'syncUpgradeModalRunState 服务起来了重画一次'
  },
  {
    id: 'm4-07',
    what: '看着别的站点也能打开升级弹窗（只提示不拦）',
    file: 'src/stores/upgradeStore.ts',
    find: "      ui.toast(why, 'info');\n      return;\n    }\n    upgradeModalSvc.value = svc || 'backend';",
    replace: "      ui.toast(why, 'info');\n    }\n    upgradeModalSvc.value = svc || 'backend';",
    tests: ['tests/stores/upgradeStore.test.ts'],
    expect: '打开升级弹窗 看着别的站点：只说原因，不开窗，什么都不读'
  },
  {
    id: 'm4-08',
    what: '升级请求的请求体字段顺序和旧页面不一样（基线里的请求体逐字比）',
    file: 'src/stores/upgradeStore.ts',
    find: "postSvcFollowingJob('/v1/services/upgrade', { service: svc, force, auto_start: autoStart }, 'svc_upgrade', base, ep)",
    replace: "postSvcFollowingJob('/v1/services/upgrade', { service: svc, auto_start: autoStart, force }, 'svc_upgrade', base, ep)",
    tests: ['tests/stores/upgradeStore.test.ts'],
    expect: '推送并升级（已经暂存）'
  },
  {
    id: 'm4-09',
    what: '创建站点提交时不再按那一刻取到的状态拦（已有站点的服务器也会发写请求）',
    file: 'src/stores/siteStore.ts',
    find: '      if (!g.ok) {\n        siteGateSeq++;',
    replace: '      if (false) {\n        siteGateSeq++;',
    tests: ['tests/stores/siteStore.test.ts'],
    expect: '站点向导 已有站点 硬提交：只读一次状态和能力表，写请求 0 次'
  },
  {
    id: 'm4-10',
    what: '表单是按另一种情况摆的也照写（新建站点的表单写到要首次配置的服务器上）',
    file: 'src/stores/siteStore.ts',
    find: '      if (g.mode !== siteMode.value) {',
    replace: '      if (false) {',
    tests: ['tests/stores/siteStore.test.ts'],
    expect: '新建站点 表单和目标对不上（这边是新建，那台要首次配置）：写请求 0 次，按那一台重新读'
  },
  {
    id: 'm4-11',
    what: '新站点建好以后读它的配置，读成了默认站点的（完成页上的端口和防火墙命令就是错的）',
    file: 'src/stores/siteStore.ts',
    find: "const cfg = await call('/v1/config', { silentAuth: true, site: run.site }, run.base, run.tok);",
    replace: "const cfg = await call('/v1/config', { silentAuth: true, site: '' }, run.base, run.tok);",
    tests: ['tests/stores/siteStore.test.ts'],
    expect: '站点向导 发出去的每个请求都指明了站点'
  },
  {
    id: 'm4-12',
    what: '编辑服务器改了地址，不再通知各处把为旧地址记着的东西（升级密钥）挪过去',
    file: 'src/stores/fleetStore.ts',
    find: 'for (const h of editHooks) if (h.moved) h.moved(prevEdit, b);',
    replace: 'void 0;',
    tests: ['tests/stores/fleetShare.test.ts'],
    expect: '编辑时改了地址：旧的那条换成新的（令牌带过去），为旧地址记着的东西挪到新地址'
  },
  {
    id: 'm4-13',
    what: '取消「包含访问令牌」以后分享链接里还带着令牌',
    file: 'src/stores/fleetStore.ts',
    find: 'const enc = encodeSiteSharePayload(chosen, { withToken, clientOrigin',
    replace: 'const enc = encodeSiteSharePayload(chosen, { withToken: true, clientOrigin',
    tests: ['tests/stores/fleetShare.test.ts'],
    expect: '不带令牌：提醒换成一行普通说明，链接里没有令牌'
  },
  {
    id: 'm4-14',
    what: '关掉导入框以后，路上的探测结果还写进预览',
    file: 'src/stores/fleetStore.ts',
    find: '  function closeImportSitesModal(): void {\n    importProbeSeq++;',
    replace: '  function closeImportSitesModal(): void {',
    tests: ['tests/stores/fleetShare.test.ts'],
    expect: '重新解析或关掉导入框：之前在路上的探测结果不再采纳'
  },
  {
    id: 'm4-15',
    what: '「本站点有房间」的勾选框标记里不再带 checked',
    file: 'src/modals/CreateSiteModal.vue',
    find: 'v-checked-attr="true"',
    replace: '',
    tests: ['tests/components/createSite.test.ts'],
    expect: '「本站点有房间」的勾选框标记里带 checked'
  },
  {
    id: 'm4-16',
    what: '看着别的站点时「版本推送…」不再置灰',
    file: 'src/views/overview/ServicesCard.vue',
    find: ":aria-disabled=\"entry['btn-open-upgrade'].off ? 'true' : undefined\"",
    replace: '',
    tests: ['tests/components/upgrade.test.ts'],
    expect: '在别的站点上点灰着的「版本推送…」：弹窗不打开，只给出原因'
  },
  {
    id: 'm4-17',
    what: '密钥框输入以后不再现读核对（密钥只在推送时才读到）',
    file: 'src/modals/UpgradeModal.vue',
    find: '@input="up.onUpgradeKeyInput()"',
    replace: '',
    tests: ['tests/components/upgrade.test.ts'],
    expect: '密钥框：输入以后马上核对'
  },
  {
    id: 'm4-18',
    what: '别的站点上选「面板」日志只写「还没有日志」，不说记在默认站点上',
    file: 'src/stores/logStore.ts',
    find: "else if (logSource.value === 'agent' && fleet.curSite) msg =",
    replace: 'else if (false) msg =',
    tests: ['tests/stores/logStore.test.ts'],
    expect: '日志 别的站点上选「面板」：说明这份日志记在默认站点上'
  },
  // ── M5 异地协同 ──
  {
    id: 'm5-01',
    what: '列表探测时不再读报了 broker.v1 的服务器的中继状态',
    file: 'src/stores/collabStore.ts',
    find: "if (caps.indexOf('broker.v1') >= 0) {",
    replace: 'if (false) {',
    tests: ['tests/stores/collabStore.test.ts'],
    expect: '先读能力，有 broker.v1 的读中继状态'
  },
  {
    id: 'm5-02',
    what: '重画时不再记下那一刻的忙标记，「刷新」刷完马上恢复可点（和旧页面不一样，L11）',
    file: 'src/stores/collabStore.ts',
    find: 'painted.fleetBusy = s.fleetBusy;',
    replace: 'painted.fleetBusy = false;',
    tests: ['tests/stores/collabStore.test.ts'],
    expect: '刷新做完以后「刷新」按钮照旧灰到下一次重画'
  },
  {
    id: 'm5-03',
    what: '生成的共享密钥和 Broker 口令顺手存进 sessionStorage',
    file: 'src/stores/collabStore.ts',
    find: 'if (!secrets) secrets = collabGenerateSecrets();',
    replace: "if (!secrets) { secrets = collabGenerateSecrets(); sessionStorage.setItem('aios_collab_tmp', JSON.stringify(secrets)); }",
    tests: ['tests/stores/collabStore.test.ts'],
    expect: '共享密钥和 Broker 口令只在本页内存'
  },
  {
    id: 'm5-04',
    what: '拓扑的 2 秒实况刷新不再给在途的全量刷新让路',
    file: 'src/stores/collabStore.ts',
    find: "if (!open || s.busy || s.statusInFlight || s.stage !== 'status') return;",
    replace: "if (!open || s.busy || s.stage !== 'status') return;",
    tests: ['tests/stores/collabStore.test.ts'],
    expect: '拓扑视图下每 2 秒只读实况'
  },
  {
    id: 'm5-05',
    what: '解散弹窗不用输对组标识就能点「解散组」',
    file: 'src/stores/collabStore.ts',
    find: 'on = !!(open && collabDissolveMatch(dom.opForm().dissolve, open.bucket.group_id));',
    replace: 'on = !!open;',
    tests: ['tests/stores/collabStore.test.ts'],
    expect: '解散：弹窗要输对组标识才能点'
  },
  {
    id: 'm5-06',
    what: '移出弹窗里「移出后轮换全组密钥」默认不勾',
    file: 'src/stores/collabStore.ts',
    find: 'dom.setOpForm({ removeRotate: true });',
    replace: 'dom.setOpForm({ removeRotate: false });',
    tests: ['tests/stores/collabStore.test.ts'],
    expect: '移出成员：默认勾着「移出后轮换」'
  },
  {
    id: 'm5-07',
    what: '「停止全组」不先确认就发',
    file: 'src/stores/collabStore.ts',
    find: "if (act === 'stop') {\n      const ok = await ui.askConfirm(",
    replace: "if (false) {\n      const ok = await ui.askConfirm(",
    tests: ['tests/stores/collabStore.test.ts'],
    expect: '停止全组要先确认'
  },
  {
    id: 'm5-08',
    what: '标签页在后台时 10 秒巡检不再放慢',
    file: 'src/stores/collabStore.ts',
    find: 'if (!collabPollDue(hidden, s.tickN)) return;',
    replace: '',
    tests: ['tests/stores/collabStore.test.ts'],
    expect: '在看组状态但页面藏起来了：六次巡检才重读一次组状态'
  },
  {
    id: 'm5-09',
    what: '组状态看列表还是拓扑不再记进浏览器',
    file: 'src/stores/collabStore.ts',
    find: 'try { localStorage.setItem(COLLAB_VIEW_KEY, s.viewMode); }',
    replace: 'try { void COLLAB_VIEW_KEY; }',
    tests: ['tests/stores/collabStore.test.ts'],
    expect: '组状态上次看的是拓扑：再打开面板还是拓扑'
  },
  {
    id: 'm5-10',
    what: '组标识输入框改用 :value 绑定，重画会把人打的字改回草稿里的值（契约 C10）',
    file: 'src/views/collab/CollabBrokerCard.vue',
    find: '<input v-value-attr="gid" type="text" data-collab-field="group-id" :readonly="readonly">',
    replace: '<input :value="s.draft.group_id" type="text" data-collab-field="group-id" :readonly="readonly">',
    tests: ['tests/components/collabWizard.test.ts'],
    expect: '组标识改了只修补「撞了」的提示'
  },
  {
    id: 'm5-11',
    what: '选成员页脚一开始就写自动选上的中继（旧页面在第一次修补前写「未选」）',
    file: 'src/views/collab/CollabMembers.vue',
    find: 'return s.membersMetaSeq !== seq0 ? meta() : meta0;',
    replace: 'return meta();',
    tests: ['tests/components/collabWizard.test.ts'],
    expect: '新建第 1 步：成员表、自动选上的中继'
  },
  {
    id: 'm5-12',
    what: '顶栏「异地协同」页签不管各台有没有 collab.v1 都显示',
    file: 'src/components/layout/TopHeader.vue',
    find: ":class=\"{ hidden: !collab.tabVisible, active: ui.curView === 'collab' }\"",
    replace: ":class=\"{ active: ui.curView === 'collab' }\"",
    tests: ['tests/components/collabWizard.test.ts'],
    expect: '有一台报 collab.v1 就显示，一台都没有就藏着'
  },
  {
    id: 'm5-13',
    what: '协同页的点击委托不再拦带 aria-disabled 的按钮',
    file: 'src/views/collab/CollabView.vue',
    find: "if (!btn || btn.getAttribute('aria-disabled') === 'true') return;",
    replace: 'if (!btn) return;',
    tests: ['tests/components/collabWizard.test.ts'],
    expect: '刷新做完以后点灰着的「刷新」不起作用'
  },
  {
    id: 'm5-14',
    what: '自有库勾选框外面的高亮不再跟着勾选变',
    file: 'src/views/collab/CollabDbs.vue',
    find: ":class=\"{ 'ct-db-pill-on': have.has(p.n) }\"",
    replace: ":class=\"{ 'ct-db-pill-on': p.checked0 }\"",
    tests: ['tests/components/collabWizard.test.ts'],
    expect: '第 2 步：卡片里的输入框带着草稿里的值'
  },
  {
    id: 'm5-15',
    what: '拓扑每次重画都重建成员卡片（不再就地更新）',
    file: 'src/views/collab/topoMount.ts',
    find: 'if (el) return el;',
    replace: 'if (el) el.remove();',
    tests: ['tests/components/collabStatus.test.ts'],
    expect: '每 2 秒的实况刷新以后，卡片和连线还是原来那几个元素'
  },
  {
    id: 'm5-16',
    what: '拓扑不管系统要不要求减少动态效果，照样流动、显示飞点',
    file: 'src/views/collab/CollabStatus.vue',
    find: 'reducedMotion: collab.reducedMotion() || hidden',
    replace: 'reducedMotion: hidden',
    tests: ['tests/components/collabStatus.test.ts'],
    expect: '系统要求减少动态效果时'
  },
  // M6 收口（T602）：8 个弹窗逐个查焦点和 Esc、源码里不再调 notYet
  {
    id: 'm6-01',
    what: '分享框按 Esc 不再收起',
    file: 'src/stores/fleetStore.ts',
    find: "ui.hideModal('site-share-modal');",
    replace: 'void 0;',
    tests: ['tests/components/modalFocus.test.ts'],
    expect: 'site-share-modal（分享站点）'
  },
  {
    id: 'm6-02',
    what: '弹窗里第一个元素上按 Shift+Tab 不再绕到最后一个',
    file: 'src/stores/uiStore.ts',
    find: 'else if (e.shiftKey && a === first) { e.preventDefault(); last.focus(); }',
    replace: 'else if (e.shiftKey && a === first) { void 0; }',
    tests: ['tests/components/modalFocus.test.ts'],
    expect: 'collab-op-modal（协同组操作）'
  },
  {
    id: 'm6-03',
    what: '源码里又有入口接到 notYet',
    file: 'src/stores/fleetStore.ts',
    find: "ui.hideModal('site-share-modal');",
    replace: "ui.hideModal('site-share-modal'); if (shareSelected.size < 0) ui.notYet('M6', '分享');",
    tests: ['tests/components/overlays.test.ts'],
    expect: '切换以前占位入口都接上了'
  },
  // SC-7：日志追加和拓扑轮询期间输入框不丢焦点
  {
    id: 'm6-04',
    what: '日志搜索框随行数变化重建（来新行就丢焦点、丢字）',
    file: 'src/views/overview/LogCard.vue',
    find: '<input id="log-search" ref="searchEl"',
    replace: '<input id="log-search" :key="log.countText" ref="searchEl"',
    tests: ['tests/components/logCard.test.ts'],
    expect: '日志接连追加时输入框不丢焦点'
  },
  {
    id: 'm6-05',
    what: '拓扑每 2 秒的实况刷新顺手把焦点弄丢',
    file: 'src/stores/collabStore.ts',
    find: 'if (ms === 2000 && !s.busy) refreshLiveOnly();',
    replace: 'if (ms === 2000 && !s.busy) { refreshLiveOnly(); (document.activeElement as HTMLElement | null)?.blur(); }',
    tests: ['tests/components/collabStatus.test.ts'],
    expect: '拓扑实况轮询期间输入框不丢焦点'
  }
];
