// =========================================================================
// 增量任务页（设计稿 S12 / S13）与概览「后端任务」卡片里的迷你进度条（S14）
// 数都来自 /v1/status 的 jobs_summary；格子缺席就不画那一块，不猜、不估剩余时间。
// =========================================================================
// 百分比向下取整、封顶 100；没有总数给 null（不画百分比）。
function qPct(done, total) {
  if (!(typeof total === 'number' && total > 0) || !(typeof done === 'number' && done >= 0)) return null;
  return Math.min(100, Math.floor(done * 100 / total));
}
function qNum(n) {
  return String(Math.round(Number(n) || 0)).replace(/\B(?=(\d{3})+(?!\d))/g, ',');
}
// 已用、已等：4:12、1:02:03
function qClock(ms) {
  const s = Math.max(0, Math.floor(ms / 1000)), h = Math.floor(s / 3600), m = Math.floor(s / 60) % 60;
  return h > 0 ? `${h}:${pad2(m)}:${pad2(s % 60)}` : `${m}:${pad2(s % 60)}`;
}
// 代理给的是面板的中文叫法（初始化 / 增量 / 重新解析 / 补模型），这一页用设计稿的叫法。
function qIntentWord(intent) {
  return ({ 初始化: '首次导入', 重新解析: '整库重建', 补模型: '只生成模型' })[intent] || intent || '';
}
function qIntentTone(intent) {
  return ({ 初始化: 'accent', 增量: 'accent', 重新解析: 'warn' })[intent] || '';
}
function qSourceWord(source) {
  return ({ node_generate: '节点带出', manual: '人工', rollback: '重启恢复', rescan: '巡检', trigger: '文件变更' })[source] || source || '';
}
function qTypeWord(dbType) {
  const w = ({ DESI: '设计库', CATA: '系统库', DICT: '字典库', SYST: '系统库', ISOD: '轴测图库' })[dbType];
  return dbType ? (w ? `${dbType} ${w}` : dbType) : '—';
}
// 会话区间：只生成模型写「到 N」，其余写「起 → 止」。
function qRange(r) {
  const has = v => typeof v === 'number';
  if (r.intent === '补模型') {
    const to = has(r.end_sesno) ? r.end_sesno : r.model_start_sesno;
    return has(to) ? `到 ${to}` : '—';
  }
  if (has(r.start_sesno) && has(r.end_sesno)) return `${r.start_sesno} → ${r.end_sesno}`;
  return has(r.end_sesno) ? `到 ${r.end_sesno}` : '—';
}
// 后端的步骤名（任务登记表的 current_stage）。
function qStageWord(stage) {
  return ({
    data_parse: '开始', write_marker: '开始', model_plan: '排模型', identity_check: '复核', wipe_reinit: '清库',
    initial_load: '解析保存与模型生成', ingest_and_generate: '解析保存与模型生成',
    dependency_index: '目录依赖', dependency_closure: '目录依赖', dependency_write: '目录依赖',
    drain_lanes: '等待写入完成', durable_pending: '等待写入完成', verify: '核对', task_end: '收尾提交',
    rooms: '算房间', rooms_after: '算房间', room_reference: '算房间', room_calculator: '算房间', room_alignment: '算房间',
    resolve_window: '定会话窗口', collect_window: '收集变更', stage_apply: '暂存应用', commit_reconcile: '提交对账',
    model_increment: '模型增量', model_generate: '生成模型',
    side_actions: '位姿 / 删除 / 级联', units: '生成模型', pre_generation: '准备生成模型', generation: '生成模型',
    post_generation_aabb: '更新包围盒', equip_derived: '算设备派生量', mdb_reload: '重读 MDB 声明', commit: '写回'
  })[stage] || stage || '';
}
// 步骤条：按这个意图实际会走的步骤排，当前这步之前的算做完。
// 认不出的意图、或这一路没收录的步骤，给 null（只写步骤名，不画条），不借用别的意图的步骤条。
// 首次导入的「解析保存」「生成模型」在同一步里并行，画成两格一起走；过了这一步两边都可能还在写（写成才算），
// 哪一边的数没满就不给哪一格打勾。
// 带解析保存数字的增量任务走的是首次导入那条双 lane（增量那一路的数据部分不报数），按首次导入画。
function qSteps(intent, stage, p) {
  const init = ['identity_check', 'ingest_and_generate', 'dependency_closure', 'drain_lanes', 'verify', 'task_end'];
  const flows = {
    初始化: init,
    重新解析: ['identity_check', 'wipe_reinit', ...init.slice(1)],
    增量: ['identity_check', 'resolve_window', 'collect_window', 'stage_apply', 'dependency_closure', 'commit_reconcile', 'model_increment', 'drain_lanes', 'task_end'],
    补模型: ['model_plan', 'model_generate', 'drain_lanes', 'task_end']
  };
  const num = v => typeof v === 'number';
  const loading = !!p && (num(p.data_done) || num(p.data_total));
  const modelStep = intent === '补模型' ? 'model_generate' : intent === '增量' ? 'model_increment' : 'ingest_and_generate';
  const startStep = intent === '补模型' ? 'model_plan' : 'identity_check';
  const commitStep = intent === '增量' && !loading ? 'commit_reconcile' : 'task_end';
  const roomStep = intent === '增量' && !loading ? 'model_increment' : intent === '补模型' ? 'model_generate' : 'task_end';
  const s = ({
    data_parse: startStep, write_marker: startStep, initial_load: 'ingest_and_generate',
    dependency_index: 'dependency_closure', dependency_write: 'dependency_closure',
    durable_pending: 'drain_lanes', commit: commitStep,
    pre_generation: modelStep, generation: modelStep, post_generation_aabb: modelStep,
    side_actions: modelStep, units: modelStep, equip_derived: modelStep,
    rooms: roomStep, rooms_after: roomStep, room_reference: roomStep, room_calculator: roomStep, room_alignment: roomStep, mdb_reload: roomStep
  })[stage] || stage;
  const flow = loading && intent === '增量' ? init : flows[intent];
  if (!flow || !flow.includes(s)) return null;
  const left = (done, total) => !!p && num(p[total]) && p[total] > 0 && (num(p[done]) ? p[done] : 0) < p[total];
  const at = flow.indexOf(s), out = [];
  flow.forEach((k, i) => {
    const state = i < at ? 'done' : i === at ? 'now' : 'todo';
    if (k === 'ingest_and_generate') out.push(
      { label: '解析保存', state: state === 'done' && left('data_done', 'data_total') ? 'now' : state },
      { label: '生成模型', state: state === 'done' && left('units_done', 'units_total') ? 'now' : state });
    else out.push({ label: qStageWord(k), state });
  });
  return out;
}
// 在跑那一行的进度条：解析保存（元素）、目录依赖（事务笔数，Spec 043，后端只在总数定下后报）与生成模型（根）。
// 没有的那条给 null；有已完成没有总数时 pct 为 null。
function qBars(p) {
  if (!p) return { data: null, dep: null, units: null };
  const n = v => typeof v === 'number';
  let data = null, dep = null, units = null;
  if (n(p.dependency_total) && p.dependency_total > 0) {
    const total = p.dependency_total, done = Math.min(n(p.dependency_done) ? p.dependency_done : 0, total), pct = qPct(done, total);
    dep = { text: `${qNum(done)} / ${qNum(total)} 笔`, pct, fill: pct, vague: false, failed: 0, note: '' };
  }
  if (n(p.data_done) || n(p.data_total) || p.stage === 'ingest_and_generate') {
    const done = n(p.data_done) ? p.data_done : 0, pct = qPct(done, p.data_total);
    data = {
      text: pct !== null ? `${qNum(done)} / ${qNum(p.data_total)} 元素` : done > 0 ? `已存 ${qNum(done)} 元素 · 总数统计中` : '—',
      pct, fill: pct !== null ? pct : done > 0 ? 35 : 0, vague: pct === null, failed: 0,
      note: done > 0 || p.stage !== 'ingest_and_generate' ? '' : '解析中，解析完才开始写库'
    };
  }
  if (n(p.units_done) || n(p.units_total) || n(p.units_failed)) {
    const done = n(p.units_done) ? p.units_done : 0, pct = qPct(done, p.units_total);
    units = {
      text: pct !== null ? `${qNum(done)} / ${qNum(p.units_total)} 根` : `已完成 ${qNum(done)} 根 · 总数统计中`,
      pct, fill: pct !== null ? pct : done > 0 ? 35 : 0, vague: pct === null,
      failed: n(p.units_failed) && p.units_failed > 0 ? p.units_failed : 0, note: ''
    };
  }
  return { data, dep, units };
}
// 排着的行在等库连接（Spec 043）：断着写从几点断的，刚恢复写几点落定；时刻读不出来就不写时刻。
function qLinkWait(w) {
  if (!w) return '';
  const at = parseTs(w.reason === 'settling' ? w.until : w.since);
  if (w.reason === 'down') return isNaN(at) ? '等库连接恢复' : `等库连接恢复（自 ${fmtClock(at)}）`;
  if (w.reason === 'settling') return isNaN(at) ? '库连接刚恢复，等落定' : `库连接刚恢复，${fmtClock(at)} 落定后开工`;
  return '等库连接（还没探到）';
}
// 队列表「状态」一格：挂起 / 等库连接 / 放行 / 暂停中 / 排队，后面跟在等谁，或者放行的头一个写「下一个跑」。
// 被暂停挡着的行后端不报 waiting_on_link，所以「等库连接」只落在没暂停、或暂停中放行的行上。
function qStatus(r, paused, next) {
  const w = (r.waiting_on || []).join('、');
  const sub = w ? `等系统库 ${w}` : '';
  if (r.state === 'held') return { word: '挂起', tone: 'warn', sub, tip: '巡检发现的变更：这个库来一次真实变更、或者后端空闲时才跑' };
  if (Array.isArray(r.waiting_on_blocked) && r.waiting_on_blocked.length > 0) {
    return { word: '前置已停', tone: 'bad', sub: '前置库 ' + r.waiting_on_blocked.join('、') + ' 失败停跑', tip: '它依赖的前置库入库失败已停止自动重跑，需先处理前置库才能继续' };
  }
  if (r.waiting_on_link) {
    return { word: '等库连接', tone: 'warn', sub: qLinkWait(r.waiting_on_link), tip: '后端连不上数据库时不开新批次：排着的行留在队里、不记失败，连上并稳定后按原顺序出队' };
  }
  if (paused && r.pause_release) {
    const tip = r.pause_release === 'prerequisite' ? '节点带出的库要用到它：增量同步暂停时照样出队'
      : r.pause_release === 'essential' ? '系统库、字典库还没入过库：增量同步暂停时也先把它们放进库里'
      : r.pause_release === 'manual_reinit' ? '在「项目管理」里点的重新初始化必备数据：增量同步暂停时照样执行'
      : r.pause_release === 'startup' ? '启动时把必备数据库追到文件的最新会话：增量同步暂停时也照做'
      : r.pause_release === 'startup_room' ? '配置了房间：启动时将含房设计库的 pe、属性与三维模型落库，增量同步暂停时也照做'
      : '有人在模型里点了缺数据的节点：增量同步暂停时照样出队';
    return { word: '放行', tone: 'accent', sub: sub || (next ? '下一个跑' : ''), tip };
  }
  if (paused) return { word: '暂停中', tone: '', sub, tip: '增量同步暂停中，恢复后按原顺序出队' };
  return { word: '排队', tone: '', sub, tip: '' };
}
// 队列表的行：在跑的那行不进表。暂停时放行的排最前、编位次，其余写「—」；挂起的排最后。
function qTableRows(js, now) {
  const rows = (js && js.rows) || [], paused = !!(js && js.paused);
  const waiting = rows.filter(r => r.state === 'queued');
  const go = paused ? waiting.filter(r => r.pause_release) : waiting;
  const stay = paused ? waiting.filter(r => !r.pause_release) : [];
  const one = (r, pos, next) => {
    const t = parseTs(r.since), pq = r.prerequisites;
    return {
      pos, dbnum: r.dbnum, type: qTypeWord(r.db_type), intent: qIntentWord(r.intent) || '—', intentTone: qIntentTone(r.intent),
      range: qRange(r), source: qSourceWord(r.source), prereq: pq && pq.total > 0 ? `系统库 ${pq.done} / ${pq.total}` : '',
      status: qStatus(r, paused, next), wait: isNaN(t) ? '—' : qClock(now - t),
      tone: r.state === 'held' ? 'held' : paused && r.pause_release ? 'release' : ''
    };
  };
  return [
    ...go.map((r, i) => one(r, String(i + 1), i === 0)),
    ...stay.map(r => one(r, '—', false)),
    ...rows.filter(r => r.state === 'held').map(r => one(r, '—', false))
  ];
}
function qRowHtml(x) {
  const st = x.status;
  const tip = st.tip ? ` tabindex="0" data-tip="${esc(st.tip)}"` : '';
  return `<tr${x.tone ? ` class="${x.tone}"` : ''}><td class="num">${esc(x.pos)}</td><td class="num"><b>${esc(x.dbnum)}</b></td><td>${esc(x.type)}</td>`
    + `<td><span class="chip${x.intentTone ? ' ' + x.intentTone : ''}">${esc(x.intent)}</span></td><td class="num">${esc(x.range)}</td>`
    + `<td>${esc(x.source || '—')}${x.prereq ? `<span class="q-sub-text">${esc(x.prereq)}</span>` : ''}</td>`
    + `<td><span class="chip${st.tone ? ' ' + st.tone : ''}"${tip}>${esc(st.word)}</span>${st.sub ? `<span class="q-sub-text${st.tone ? ' ' + st.tone : ''}">${esc(st.sub)}</span>` : ''}</td>`
    + `<td class="num">${esc(x.wait)}</td></tr>`;
}
function qBarHtml(label, x, cls) {
  if (!x) return '';
  return `<div class="q-bar-row"><span class="q-bar-label">${label}</span>`
    + `<span class="q-bar"><span class="q-bar-fill${cls}${x.vague ? ' vague' : ''}" style="width:${x.fill}%"></span></span>`
    + `<span class="q-bar-text">${esc(x.text)}${x.failed ? `<span class="chip bad">失败 ${qNum(x.failed)}</span>` : ''}</span>`
    + `<span class="q-bar-pct">${x.pct === null ? '—' : x.pct + '%'}</span>`
    + (x.note ? `<span class="q-bar-note">${esc(x.note)}</span>` : '') + '</div>';
}
// /api/v1/queue 的 phase 是库阶段（system / catalog / design），不是执行步骤名。模拟驱动里 phase 才是中文步骤。
function isDataPhase(p) { return p === 'system' || p === 'catalog' || p === 'design'; }
// 「正在跑」卡片：库号与标签、进度条（目录依赖那条有总数才有）、步骤条、开始与已用时间、节点带出的系统库进度。
function qRunHtml(r, paused, now) {
  if (!r) return '<div class="q-run-head"><span class="q-dot"></span><span class="q-run-title">现在没有在跑的库</span></div><div class="q-note">排到的库会出现在这里</div>';
  const p = r.progress || null, range = qRange(r);
  const chips = [];
  if (r.db_type) chips.push(`<span class="chip">${esc(qTypeWord(r.db_type))}</span>`);
  if (r.intent) chips.push(`<span class="chip accent">${esc(qIntentWord(r.intent))}${range !== '—' ? ' ' + esc(range) : ''}</span>`);
  if (r.origin_refno) chips.push(`<span class="chip accent">节点 ${esc(r.origin_refno)} 带出</span>`);
  if (paused && r.pause_release) chips.push('<span class="chip warn">暂停中放行</span>');
  let html = `<div class="q-run-head"><span class="q-dot accent"></span><span class="q-run-title">正在跑　库 ${esc(r.dbnum)}</span>${chips.join('')}`
    + (r.task_id ? `<span class="q-run-id">${esc(r.task_id)}</span>` : '') + '</div>';
  const b = qBars(p);
  html += qBarHtml('解析保存', b.data, '') + qBarHtml('目录依赖', b.dep, '') + qBarHtml('生成模型', b.units, ' ok');
  const steps = p ? qSteps(r.intent, p.stage, p) : null;
  if (steps) {
    html += '<div class="q-steps">' + steps.map(s => `<span class="q-step ${s.state}"><span class="q-step-dot"></span>${esc(s.label)}</span>`).join('') + '</div>';
  }
  const t0 = parseTs((p && p.started_at) || r.since);
  const left = [];
  if (p && p.stage) left.push('步骤：' + qStageWord(p.stage));
  else if (r.phase && !isDataPhase(r.phase)) left.push(r.phase);
  if (!isNaN(t0)) left.push(`开始 ${fmtClock(t0)}`, `已用 ${qClock(now - t0)}`);
  if ((b.data && b.data.pct === null && b.data.fill > 0) || (b.units && b.units.pct === null)) left.push('总数出来前只显示已完成的数和已用时间，不估剩余');
  const pq = r.prerequisites;
  const right = pq && pq.total > 0 ? `节点带出：系统库 ${pq.done} / ${pq.total} 已完成${pq.failed > 0 ? `，失败 ${pq.failed}` : ''} → 库 ${r.dbnum} 在跑` : '';
  return html + `<div class="q-run-foot"><span>${esc(left.join(' · '))}</span><span>${esc(right)}</span></div>`;
}
// 单次完成耗时：不到 1 分钟按 0.1 s，满 1 分钟走 qClock；没有耗时数字给空串。
function qTookLabel(ms) {
  if (!(typeof ms === 'number' && isFinite(ms) && ms >= 0)) return '';
  return ms < 60000 ? (ms / 1000).toFixed(1) + ' s' : qClock(ms);
}
// 最近完成顶部的耗时对比条：有真实耗时才画，汇总平均耗时、最慢批次与按完成顺序排列的迷你柱。
function qRecentSummaryHtml(list) {
  if (!list || !list.length) return '';
  const timed = list.filter(d => typeof d.ms === 'number' && isFinite(d.ms) && d.ms >= 0);
  if (!timed.length) return '';
  const maxMs = Math.max(...timed.map(d => d.ms), 1);
  const avgMs = Math.round(timed.reduce((s, d) => s + d.ms, 0) / timed.length);
  const slowest = timed.reduce((a, b) => (b.ms > a.ms ? b : a), timed[0]);
  const stat = `平均 ${qTookLabel(avgMs)}` + (timed.length > 1 ? ` · 最慢 库 ${esc(slowest.dbnum)}（${qTookLabel(slowest.ms)}）` : '');
  const ticks = list.slice(0, 12).map(d => {
    const hasMs = typeof d.ms === 'number' && isFinite(d.ms) && d.ms >= 0;
    const h = hasMs ? Math.max(18, Math.min(100, Math.round(d.ms * 100 / maxMs))) : 25;
    const range = qRange(d), what = [qIntentWord(d.intent), range === '—' ? '' : range].filter(Boolean).join(' ');
    const tip = [`库 ${d.dbnum}`, what, d.ok ? (qTookLabel(d.ms) || '完成') : '失败'].filter(Boolean).join(' · ');
    return `<span class="q-recent-tick ${d.ok ? 'ok' : 'bad'}" style="height:${h}%" tabindex="0" data-tip="${esc(tip)}"></span>`;
  }).join('');
  return `<div class="q-recent-summary"><span class="q-recent-stat">${stat}</span><span class="q-recent-bars" aria-label="最近批次耗时对比">${ticks}</span></div>`;
}
// 右栏「最近完成」：新的在前。done 为假（代理没报近 24 小时件数）且列表空时，说没读到而不是说没有。
function qRecentHtml(list, counted) {
  if (!list || !list.length) return `<div class="q-empty">${counted ? '近 24 小时没有做完的任务' : '还没读到后端的任务列表'}</div>`;
  const timed = list.filter(d => typeof d.ms === 'number' && isFinite(d.ms) && d.ms > 0);
  const maxMs = timed.length ? Math.max(...timed.map(d => d.ms), 1) : 0;
  return qRecentSummaryHtml(list) + list.map(d => {
    const range = qRange(d), what = [qIntentWord(d.intent), range === '—' ? '' : range].filter(Boolean).join(' ');
    const took = qTookLabel(d.ms);
    const meta = [d.ok ? took : '失败', fmtShortTime(d.at)].filter(Boolean).join('　');
    const barPct = maxMs > 0 && typeof d.ms === 'number' && d.ms > 0 ? Math.max(4, Math.min(100, Math.round(d.ms * 100 / maxMs))) : 0;
    const bar = barPct > 0 ? `<span class="q-recent-bar"><span class="q-recent-bar-fill" style="width:${barPct}%"></span></span>` : '';
    return `<div class="q-recent-row ${d.ok ? 'ok' : 'bad'}">${icon(d.ok ? 'check' : 'x', 'sm')}`
      + `<span class="q-recent-main"><b>${esc(d.dbnum)}</b>${what ? '　' + esc(what) : ''}</span><span class="q-recent-meta">${esc(meta)}</span>`
      + (d.note ? `<span class="q-recent-note">${esc(d.note)}</span>` : '') + bar + '</div>';
  }).join('');
}
// 概览卡片里的两根小条；在跑的那行没有进度格子时给空串（卡片照旧画近 15 分钟的曲线）。
function qMiniBars(p) {
  const b = qBars(p);
  const one = (label, x, cls) => !x ? '' : `<span class="kpi-bar">${label}<span class="q-bar"><span class="q-bar-fill${cls}${x.vague ? ' vague' : ''}" style="width:${x.fill}%"></span></span>`
    + `<b>${x.pct === null ? '—' : x.pct + '%'}</b></span>`;
  const html = one('解析', b.data, '') + one('模型', b.units, ' ok');
  return html ? `<span class="kpi-bars">${html}</span>` : '';
}

function renderQueue(st, ctx) {
  const js = st && !ctx.down ? st.jobs_summary || null : null;
  const now = srvNow(), paused = !!(js && js.paused), noDb = !ctx.down && backendNoDb(st), unresponsive = backendUnresponsive(st);
  const why = ctx.down ? '现在拿不到状态' : !st ? '正在读取…' : noDb ? '后端连不上数据库' : unresponsive ? '后端健康检查未响应' : '后端没在跑';
  const badge = js ? (js.queued || 0) + (js.held || 0) : 0;
  setText('q-tab-badge', badge ? String(badge) : '');
  setHidden('q-tab-badge', !badge);
  setHidden('q-paused', !paused);
  setOff('q-resume', !(st && st.backend), noDb ? '后端连不上数据库，现在改不了' : unresponsive ? '后端健康检查未响应，现在改不了' : '后端没在跑，现在改不了');

  const rows = (js && js.rows) || [];
  const run = rows.find(r => r.state === 'running') || null;
  const waiting = rows.filter(r => r.state === 'queued'), held = rows.filter(r => r.state === 'held');
  const nGo = paused ? waiting.filter(r => r.pause_release).length : waiting.length;

  setText('q-k-run-val', js ? String(js.running || 0) : '—');
  setText('q-k-run-f1', !js ? '' : run
    ? [`库 ${run.dbnum}`, qIntentWord(run.intent), qSourceWord(run.source), paused && run.pause_release ? '暂停中放行' : ''].filter(Boolean).join(' · ')
    : '空闲');
  const t0 = run ? parseTs((run.progress && run.progress.started_at) || run.since) : NaN;
  setText('q-k-run-f2', isNaN(t0) ? '' : '已用 ' + qClock(now - t0));

  setText('q-k-wait-hint', paused ? `放行 ${nGo} · 暂停中 ${waiting.length - nGo}` : '按出队顺序');
  setText('q-k-wait-val', js ? String(js.queued || 0) : '—');
  const oldest = Math.min(...(paused ? waiting.filter(r => !r.pause_release) : waiting).map(r => parseTs(r.since)).filter(t => !isNaN(t)));
  const link = waiting.map(r => r.waiting_on_link).find(Boolean);
  setText('q-k-wait-f1', !js ? '' : !waiting.length ? '没有排队的' : link ? qLinkWait(link)
    : isFinite(oldest) ? `${paused ? '暂停中最早' : '最早'}一批已等 ${qClock(now - oldest)}` : '');

  setText('q-k-held-val', js ? String(js.held || 0) : '—');
  const h0 = held[0];
  const hBlocked = h0 && Array.isArray(h0.waiting_on_blocked) && h0.waiting_on_blocked.length ? h0.waiting_on_blocked : null;
  setText('q-k-held-f1', !js ? '' : h0
    ? (hBlocked ? `${h0.dbnum} 前置库 ${hBlocked.join('、')} 失败停跑`
      : (h0.waiting_on && h0.waiting_on.length ? `${h0.dbnum} 等系统库 ${h0.waiting_on.join('、')} 跑完` : `${h0.dbnum} 等这个库来一次真实变更`))
    : js.held > 0 ? '' : '没有挂起的');

  const dc = (js && js.done_24h) || null, fails = recentFails(js);
  const lf = fails[0];
  const hasFail = !!(lf || (dc && dc.failed > 0));
  setText('q-k-day-val', dc ? String(dc.ok) : '—');
  setText('q-k-day-unit', dc ? `完成 · ${Math.max(dc.failed, fails.length)} 失败` : '');
  setHtml('q-k-day-f1', lf ? flagHtml([`库 ${lf.dbnum} 失败`, fmtShortTime(lf.at)].filter(Boolean).join(' · '), 'bad')
    : dc && dc.failed > 0 ? flagHtml(`近 24 小时有 ${dc.failed} 次失败`, 'bad')
    : esc(!js ? '' : dc ? '没有失败的' : '还没读到后端的任务列表'));
  setHidden('q-k-day-go', !fails.length);
  kpiTone('q-k-day', hasFail ? 'bad' : '');

  setHtml('q-run', js ? qRunHtml(run, paused, now) : `<div class="q-note">${why}</div>`);
  byId('q-run').classList.toggle('on', !!run);

  const list = qTableRows(js, now);
  const chips = paused ? [`<span class="chip accent">放行 ${nGo}</span>`, `<span class="chip">暂停中 ${waiting.length - nGo}</span>`] : [`<span class="chip">排队 ${waiting.length}</span>`];
  if (held.length) chips.push(`<span class="chip warn">挂起 ${held.length}</span>`);
  setHtml('q-chips', js ? chips.join('') : '');
  setText('q-rule', noDb ? '后端连不上数据库：不开新批次，排着的库留在队里、不记失败，连上并稳定后按原顺序出队'
    : paused ? '暂停中只有节点带出的库出队，其余原样留在队里' : '同一个库只有一行，新的变更会并进去；系统库先于设计库');
  setHtml('q-body', !js ? `<tr><td colspan="8" class="empty-cell">${why}</td></tr>`
    : list.length ? list.map(qRowHtml).join('') : '<tr><td colspan="8" class="empty-cell">队里没有等着的库</td></tr>');
  setText('q-foot-l', paused ? '恢复增量同步后，暂停中的批次按原顺序出队；暂停期间新来的变更会并进各库那一行'
    : '排到的库会跳到「正在跑」；挂起的等这个库来一次真实变更、或者后端空闲时再跑');
  setText('q-foot-r', js ? `每库一行 · 共 ${list.length} 行` : '');

  setText('q-recent-n', dc ? `近 24 小时 ${dc.ok} / ${dc.failed}` : '');
  setHtml('q-recent', js ? qRecentHtml(js.recent, !!dc) : '<div class="q-empty">—</div>');
}
