import { collabBrokerChoices, collabDefaultGroupId, collabMemberBlock } from './collabPlan.js';

function dbOf(name, rawDb) {
  if (rawDb != null && rawDb !== '') {
    const n = Number(rawDb);
    if (Number.isFinite(n) && n > 0) return n;
  }
  const m = String(name || '').match(/(\d{3,10})/);
  return m ? Number(m[1]) : null;
}

const stages = ['publish', 'broadcast', 'judge', 'download', 'verify', 'swap', 'landed'];
function stageRank(stage) {
  return stage === 'skipped' ? stages.length : stages.indexOf(stage) + 1;
}

const listOf = value => Array.isArray(value) ? value : [];
const received = outcome => outcome === 'landed' || outcome === 'skipped';
const failed = outcome => ['dead', 'retrying', 'settlement_pending', 'quarantined'].includes(outcome);
const landedStage = outcome => failed(outcome) ? outcome : 'landed';
const landing = stage => stage === 'verify' || stage === 'swap';
const incrementActive = state => ['waiting', 'queued', 'running'].includes(state);
const progress = (done, total) => total > 0 ? Math.min(100, Math.floor(done * 100 / total)) : null;

// 计算实况轮询间隔（毫秒）：页面隐藏或暂停时为 0，拓扑视图 2 秒，其余 10 秒
export function livePollMs(opts, viewArg, pausedArg) {
  const optsObj = opts && typeof opts === 'object' ? opts : { hidden: opts, view: viewArg, paused: pausedArg };
  if (optsObj.hidden || optsObj.paused || String(optsObj.stage || 'status') !== 'status') return 0;
  return String(optsObj.viewMode || optsObj.view) === 'topo' ? 2000 : 10000;
}

// 老代理或老后端不支持 collab.activity.v1 时，用已有的 status + inbox 拼出降级数据
export function liveFallback(row, serverCaps) {
  function stripUrlQuery(text) {
    return String(text == null ? '' : text).replace(/(https?:\/\/[^\s)?#]+)\?[^\s)#]*/gi, '$1');
  }
  const r = row || {};
  const caps = Array.isArray(serverCaps) ? serverCaps : (Array.isArray(r.caps) ? r.caps : null);
  const capMissing = Array.isArray(caps) && caps.indexOf('collab.activity.v1') < 0;
  if (r.activity && typeof r.activity === 'object' && !r.activityDegraded && !capMissing) {
    return Object.assign({ degraded: false, reason: '' }, r.activity);
  }
  const loc = r.location || r.status?.location || null;
  const box = r.inbox;
  const items = Array.isArray(box) ? box : listOf(box?.items);
  // 两次完整刷新之间，旧状态里的收件箱计数不能证明本站的实况仍然可用。
  const statusBox = box && r.status?.inbox;
  const queued = statusBox ? Number(statusBox.pending) || 0 : items.filter(it => it?.state === 'pending').length;
  let inFlight = null;
  const landed = [];
  for (const it of items) {
    if (!it) continue;
    const from = String(it.location || it.from || '');
    const fileName = String(it.file_name || '');
    const dbnum = dbOf(fileName, it.dbnum);
    const sesno = it.declared_sesno != null ? Number(it.declared_sesno) : (it.sesno != null ? Number(it.sesno) : null);
    const entry = { inbox_id: String(it.id || it.inbox_id || ''), from, file_name: fileName, dbnum, sesno, degraded: true };
    const at = String(it.updated_at || it.created_at || '');
    if (it.state === 'running' && !inFlight) {
      inFlight = {
        ...entry,
        stage: 'download',
        started_at: at,
        attempt: (Number(it.attempts) || 0) + 1,
        bytes_done: 0,
        bytes_total: null
      };
      continue;
    }
    if (['done', 'dead', 'settlement_pending', 'quarantined'].includes(it.state) || (it.state === 'pending' && Number(it.attempts) > 0)) {
      let outcome = 'landed';
      if (['dead', 'settlement_pending', 'quarantined'].includes(it.state)) outcome = it.state;
      else if (it.state === 'pending') outcome = 'retrying';
      else if (it.last_status === 'skipped') outcome = 'skipped';
      landed.push({
        ...entry,
        received_at: String(it.created_at || ''),
        finished_at: at,
        outcome,
        error: it.last_error ? stripUrlQuery(it.last_error) : null,
        next_retry_at: it.state === 'pending' ? (it.next_retry_at || null) : null,
        increment: null
      });
    }
  }
  const why = capMissing ? '部分代理未报 collab.activity.v1' : '部分站点实况接口不可用';
  return {
    generated_at: String(r.at || ''),
    location: loc,
    unavailable: !box,
    queued,
    in_flight: inFlight,
    published: [],
    landed,
    degraded: true,
    reason: why + '，已改用收件箱摘要（不显示百分比、大小、变更数与增量状态）'
  };
}

// 把各成员的 activity 合并成同步批次、连线动效、节点活动行、底部摘要与 10 分钟时间轴
export function liveMerge(group, snapRows, nowInput, prevState) {
  function toMs(v) {
    if (typeof v === 'number' && Number.isFinite(v)) return v;
    if (!v) return 0;
    const t = Date.parse(String(v));
    return isNaN(t) ? 0 : t;
  }
  function codeLabel(dbnum, sesno, fileName) {
    const head = dbnum != null ? String(dbnum) : (fileName || '文件');
    return sesno != null ? (head + '·s' + sesno) : head;
  }
  function buildFiveSteps(stage, outcome, incState) {
    const names = [['publish', '发布'], ['broadcast', '广播'], ['download', '下载'], ['swap', '落盘'], ['increment', '增量']];
    const error = failed(outcome) || failed(stage);
    const complete = received(outcome) || stage === 'landed';
    let current = 0;
    if (outcome === 'settlement_pending') current = 3;
    else if (error) current = 2;
    else if (complete) current = 4;
    else if (landing(stage)) current = 3;
    else if (stage === 'judge' || stage === 'download') current = 2;
    else if (stage === 'broadcast') current = 1;
    return names.map(([key, label], index) => {
      let state = index < current ? 'done' : 'todo';
      if (index === current) {
        if (error || (complete && incState === 'failed')) state = 'bad';
        else if (!complete) state = 'active';
        else if (incState === 'done' || outcome === 'skipped') state = 'done';
        else if (incrementActive(incState)) state = 'active';
      }
      return { key, label, state };
    });
  }
  const incLabels = new Map([['waiting', '等待触发'], ['queued', '排队中'], ['running', '运行中'], ['done', '已完成'], ['failed', '失败']]);
  const incWordOf = state => incLabels.get(state) || '未知';

  const nowMs = toMs(nowInput) || Date.now();
  const rows = listOf(snapRows);
  const memberLocs = new Set();
  function addLocation(value) {
    const loc = String(value || '').trim();
    if (loc) memberLocs.add(loc);
  }
  for (const member of listOf(group?.members)) addLocation(member?.location);
  for (const row of rows) addLocation(row?.location || row?.activity?.location);

  // 兼容只带批次列表的旧快照。读上一拍进度时不修改原对象。
  let prevMap = prevState?.memory;
  if (!prevMap || typeof prevMap !== 'object') {
    prevMap = {};
    for (const item of listOf(prevState?.items)) {
      for (const rec of item?.receivers || []) {
        if (rec?.to) prevMap[item.key + '->' + rec.to] = rec;
      }
    }
  }
  const nextMemory = {};

  const actsByLoc = Object.create(null);
  const degradedLocations = [];
  const missing = [];
  let degradedNote = '';
  let totalQueued = 0;
  let landedLastMin = 0;

  for (const row of rows) {
    const act = liveFallback(row, row?.caps);
    const loc = String(row?.location || act.location || '').trim();
    if (!loc) continue;
    actsByLoc[loc] = act;
    totalQueued += Number(act.queued) || 0;
    if (act.unavailable) missing.push(loc);
    else if (act.degraded) {
      if (degradedLocations.indexOf(loc) < 0) degradedLocations.push(loc);
      if (!degradedNote && act.reason) degradedNote = act.reason;
    }
  }

  const batches = new Map();
  function ensureBatch(from, dbnum, sesno, fileName) {
    const f = String(from || 'unknown');
    const db = dbOf(fileName, dbnum);
    const ses = sesno != null && sesno !== '' && Number.isFinite(Number(sesno)) ? Number(sesno) : null;
    const idPart = db != null ? String(db) : String(fileName || 'unknown');
    const sesPart = ses != null ? String(ses) : 'na';
    const key = f + ':' + idPart + ':' + sesPart;
    let batch = batches.get(key);
    if (!batch) {
      batch = {
        key,
        from: f,
        dbnum: db,
        sesno_from: null,
        sesno_to: ses,
        sesno: ses,
        file_name: String(fileName || ''),
        cba_bytes: null,
        diff: null,
        published_at: '',
        updated_at: '',
        updatedMs: 0,
        degraded: false,
        byReceiver: Object.create(null)
      };
      batches.set(key, batch);
    }
    if (fileName && !batch.file_name) batch.file_name = String(fileName);
    return batch;
  }

  // 1. 汇入各成员的发布台账
  for (const [loc, act] of Object.entries(actsByLoc)) {
    for (const p of listOf(act.published)) {
      if (!p) continue;
      const sesTo = p.sesno_to != null ? Number(p.sesno_to) : (p.sesno != null ? Number(p.sesno) : null);
      const b = ensureBatch(loc, p.dbnum, sesTo, p.file_name);
      if (p.sesno_from != null) b.sesno_from = Number(p.sesno_from);
      if (sesTo != null) { b.sesno_to = sesTo; b.sesno = sesTo; }
      if (p.cba_bytes != null) b.cba_bytes = Number(p.cba_bytes);
      if (p.diff && typeof p.diff === 'object') {
        b.diff = {
          inserted: Number(p.diff.inserted) || 0,
          deleted: Number(p.diff.deleted) || 0,
          modified: Number(p.diff.modified) || 0
        };
      }
      if (p.at) {
        b.published_at = String(p.at);
        const ms = toMs(p.at);
        if (ms > b.updatedMs) { b.updatedMs = ms; b.updated_at = String(p.at); }
      }
    }
  }

  // 2. 汇入各成员的已落盘/死信/重试记录
  for (const [toLoc, act] of Object.entries(actsByLoc)) {
    for (const l of listOf(act.landed)) {
      if (!l) continue;
      const b = ensureBatch(l.from || 'unknown', l.dbnum, l.sesno, l.file_name);
      if (act.degraded || l.degraded) b.degraded = true;
      const finMs = toMs(l.finished_at || l.received_at);
      if (finMs > b.updatedMs) {
        b.updatedMs = finMs;
        b.updated_at = String(l.finished_at || l.received_at || '');
      }
      if (l.outcome === 'landed' && finMs > 0 && nowMs - finMs <= 60000 && nowMs >= finMs - 5000) {
        landedLastMin += 1;
      }
      const prevRec = b.byReceiver[toLoc];
      if (prevRec && prevRec.inFlight) continue;
      if (prevRec && prevRec.finishedMs > finMs) continue;
      const stage = landedStage(l.outcome);
      b.byReceiver[toLoc] = {
        to: toLoc,
        inbox_id: String(l.inbox_id || ''),
        inFlight: false,
        stage,
        percent: received(l.outcome) ? 100 : null,
        bytes_done: 0,
        bytes_total: null,
        outcome: String(l.outcome || 'landed'),
        water: l.water || null,
        error: l.error || null,
        next_retry_at: l.next_retry_at || null,
        increment: l.increment && typeof l.increment === 'object'
          ? { state: l.increment.basis === 'time_candidate' ? 'unknown' : String(l.increment.state || 'unknown'), task_id: l.increment.basis === 'time_candidate' ? null : l.increment.task_id || null, basis: l.increment.basis || 'legacy', candidate: l.increment.candidate_task_id || null }
          : null,
        started_at: String(l.received_at || ''),
        finished_at: String(l.finished_at || ''),
        finishedMs: finMs,
        degraded: !!(act.degraded || l.degraded)
      };
    }
  }

  // 3. 汇入各成员正在处理的 in_flight（优先级高于历史 landed）
  for (const [toLoc, act] of Object.entries(actsByLoc)) {
    const f = act.in_flight;
    if (!f || typeof f !== 'object') continue;
    const b = ensureBatch(f.from || 'unknown', f.dbnum, f.sesno, f.file_name);
    if (act.degraded || f.degraded) b.degraded = true;
    const stMs = toMs(f.started_at) || nowMs;
    if (stMs > b.updatedMs) {
      b.updatedMs = stMs;
      b.updated_at = String(f.started_at || '');
    }
    const memKey = b.key + '->' + toLoc;
    const prev = prevMap[memKey];
    const mem = prev && prev.id === String(f.inbox_id || '') && prev.attempt === (Number(f.attempt) || 1)
      && prev.start === String(f.started_at || '') ? prev : null;
    let stage = String(f.stage || 'download');
    const rank = stageRank(mem?.stage);
    if (rank > stageRank(stage) && rank < stages.length) stage = mem.stage;
    const done = Math.max(0, Number(f.bytes_done) || 0);
    const total = f.bytes_total != null && Number(f.bytes_total) > 0 ? Number(f.bytes_total) : null;
    let pct = progress(done, total);
    if (mem && mem.percent != null && pct != null && pct < mem.percent) {
      pct = mem.percent;
    }
    b.byReceiver[toLoc] = {
      to: toLoc,
      inbox_id: String(f.inbox_id || ''),
      inFlight: true,
      stage,
      percent: pct,
      bytes_done: done,
      bytes_total: total,
      attempt: Number(f.attempt) || 1,
      outcome: null,
      error: null,
      next_retry_at: null,
      increment: null,
      started_at: String(f.started_at || ''),
      finished_at: '',
      finishedMs: stMs,
      degraded: !!(act.degraded || f.degraded)
    };
  }

  // 4. 组装批次列表与每个批次的接收方五段进度
  const items = [];
  let ongoingCount = 0;
  const freshDone = rec => received(rec.outcome) && rec.finishedMs > 0 && nowMs - rec.finishedMs <= 10000;
  for (const { byReceiver, ...b } of batches.values()) {
    const targets = new Set([...memberLocs, ...Object.keys(byReceiver)]);
    targets.delete(b.from);
    const pubMs = toMs(b.published_at);
    const recentPub = pubMs > 0 && nowMs - pubMs <= 4000;
    const receivers = [];
    let anyRunning = false;
    let anyFailed = false;
    let anyRetrying = false;
    let anyRecentDone = false;
    let awaitingReceipt = false;

    for (const toLoc of targets) {
      let rec = byReceiver[toLoc];
      if (!rec) {
        if (!b.published_at) continue;
        awaitingReceipt = true;
        const initStage = recentPub ? 'broadcast' : 'publish';
        rec = {
          to: toLoc,
          inbox_id: '',
          inFlight: false,
          stage: initStage,
          percent: null,
          bytes_done: 0,
          bytes_total: null,
          outcome: null,
          error: null,
          next_retry_at: null,
          increment: null,
          started_at: b.published_at,
          finished_at: '',
          finishedMs: pubMs,
          degraded: b.degraded
        };
      }
      const incState = rec.increment?.state || '';
      const steps = buildFiveSteps(rec.stage, rec.outcome, incState);
      const isFreshDone = freshDone(rec);
      if (rec.inFlight || incrementActive(incState)) anyRunning = true;
      if (rec.outcome === 'dead' || incState === 'failed') anyFailed = true;
      if (['retrying', 'settlement_pending'].includes(rec.outcome)) anyRetrying = true;
      if (rec.outcome === 'quarantined') anyFailed = true;
      if (isFreshDone) anyRecentDone = true;
      if (rec.inFlight) nextMemory[b.key + '->' + toLoc] = { stage: rec.stage, percent: rec.percent, attempt: rec.attempt, start: rec.started_at, id: rec.inbox_id };
      receivers.push(Object.assign({}, rec, {
        code: codeLabel(b.dbnum, b.sesno, b.file_name),
        incrementText: incWordOf(incState),
        steps
      }));
    }

    let batchState = awaitingReceipt ? 'published' : 'landed';
    if (anyRunning) batchState = 'running';
    else if (anyFailed) batchState = 'failed';
    else if (anyRetrying) batchState = 'retrying';
    const active = anyRunning || anyRetrying || anyRecentDone || recentPub;
    if (anyRunning || anyRetrying) ongoingCount += 1;

    items.push({
      ...b,
      code: codeLabel(b.dbnum, b.sesno, b.file_name),
      updated_at: b.updated_at || b.published_at,
      updatedMs: b.updatedMs || pubMs,
      active,
      state: batchState,
      ongoing: anyRunning || anyRetrying,
      receivers
    });
  }

  items.sort((a, b) => {
    if (a.active !== b.active) return a.active ? -1 : 1;
    return (b.updatedMs || 0) - (a.updatedMs || 0);
  });

  // 5. 计算每条拓扑连线的实况状态（并发多条自动合并为「6000·s113 等 N 项」）
  const edgeLive = {};
  const pairBuckets = {};
  function broadcast(loc, label, code) {
    const key = 'mqtt:' + loc;
    edgeLive[key] ??= { key, liveState: 'broadcast', flying: true, flowing: false, chip: label + code, concurrentCount: 1, items: [code] };
  }
  for (const it of items) {
    const pubMs = toMs(it.published_at);
    if (pubMs > 0 && nowMs - pubMs <= 4000) broadcast(it.from, '广播 ', it.code);
    for (const rec of it.receivers) {
      const dKey = 'dl:' + it.from + '->' + rec.to;
      const isFailed = failed(rec.outcome);
      if (!rec.inFlight && !freshDone(rec) && !isFailed) continue;
      if (rec.inFlight && (rec.stage === 'broadcast' || rec.stage === 'judge') && nowMs - rec.finishedMs <= 2000) {
        broadcast(rec.to, '投递 ', it.code);
      }
      (pairBuckets[dKey] ??= []).push({ item: it, rec, isFailed });
    }
  }

  Object.keys(pairBuckets).forEach(dKey => {
    const list = pairBuckets[dKey];
    list.sort((a, b) => {
      const aRun = a.rec.inFlight ? 3 : (a.isFailed ? 2 : 1);
      const bRun = b.rec.inFlight ? 3 : (b.isFailed ? 2 : 1);
      if (aRun !== bRun) return bRun - aRun;
      return (b.rec.finishedMs || 0) - (a.rec.finishedMs || 0);
    });
    const top = list[0];
    const code = top.item.code;
    let liveState = 'done';
    let flowing = false;
    let chip = '✓ ' + code + ' 已落盘';
    const percent = top.rec.percent;
    if (top.rec.inFlight) {
      if (landing(top.rec.stage)) {
        liveState = 'landing';
        chip = code + ' 落盘中';
      } else {
        liveState = 'downloading';
        flowing = true;
        chip = code + (percent != null ? (' ' + percent + '%') : ' 下载中');
      }
    } else if (top.isFailed) {
      liveState = 'failed';
      chip = code + ' ' + (top.rec.outcome === 'retrying' ? '待重试' : top.rec.outcome === 'settlement_pending' ? '待结算' : top.rec.outcome === 'quarantined' ? '已隔离' : (top.rec.error || '死信'));
    }
    if (list.length > 1) {
      chip = code + ' 等 ' + list.length + ' 项' + (liveState === 'downloading' && percent != null ? (' · ' + percent + '%') : '');
    }
    edgeLive[dKey] = {
      key: dKey,
      liveState,
      flying: false,
      flowing,
      percent,
      chip,
      concurrentCount: list.length,
      items: list.map(x => x.item.code)
    };
  });

  // 6. 计算每个成员节点的实况活动行
  const nodeLive = Object.create(null);
  for (const loc of memberLocs) nodeLive[loc] = null;
  // 每次遍历只填尚未命中的站点，优先在途、最近发布，最后是增量或失败。
  function setNode(location, state, text, extra) {
    if (nodeLive[location] !== null) return;
    nodeLive[location] = { location, state, text, percent: null, flash: false, taskId: '', incrementState: '', ...extra };
  }
  for (const { code, receivers } of items) {
    for (const rec of receivers) {
      if (!rec.inFlight || nodeLive[rec.to]) continue;
      if (landing(rec.stage)) setNode(rec.to, 'landing', '落盘中 · ' + code, { percent: 100 });
      else setNode(rec.to, 'downloading', '下载 ' + code + (rec.percent != null ? ' ' + rec.percent + '%' : ''), { percent: rec.percent });
    }
  }
  for (const it of items) {
    const pubMs = toMs(it.published_at);
    if (pubMs > 0 && nowMs - pubMs <= 5000) {
      setNode(it.from, 'publish', '发布 ' + it.code, { flash: nowMs - pubMs <= 2000 });
    }
  }
  for (const it of items) {
    for (const rec of it.receivers) {
      if (nodeLive[rec.to]) continue;
      const state = rec.increment?.state;
      if (state && state !== 'unknown') {
        setNode(rec.to, state === 'failed' ? 'failed' : 'increment', '增量 · 收到 ' + (it.dbnum ?? it.code) + ' ' + incWordOf(state),
          { taskId: String(rec.increment.task_id || ''), incrementState: state });
      } else if (failed(rec.outcome)) {
        setNode(rec.to, 'failed', (rec.outcome === 'retrying' ? '重试中 · ' : rec.outcome === 'settlement_pending' ? '待结算 · ' : rec.outcome === 'quarantined' ? '已隔离 · ' : '死信 · ') + it.code);
      }
    }
  }
  for (const loc of memberLocs) setNode(loc, 'idle', missing.includes(loc) ? '实况未知' : '空闲');

  // 7. 构建近 10 分钟时间轴（20 格，每格 30 秒）
  const bucketCount = 20;
  const bucketSpan = 30000;
  const startWindow = nowMs - bucketCount * bucketSpan;
  const timeline = [];
  for (let b = 0; b < bucketCount; b++) {
    const bStart = startWindow + b * bucketSpan;
    const bEnd = bStart + bucketSpan;
    let state = 'idle';
    let count = 0;
    for (const it of items) {
      for (const rec of it.receivers) {
        const t = rec.finishedMs || it.updatedMs || 0;
        if (t > bStart && t <= bEnd) {
          count += 1;
          if (failed(rec.outcome)) state = 'bad';
          else if (rec.inFlight && state !== 'bad') state = 'running';
          else if (state === 'idle' && rec.outcome) state = 'ok';
        }
      }
    }
    timeline.push({
      index: b,
      startMs: bStart,
      endMs: bEnd,
      state,
      count
    });
  }

  return {
    nowMs,
    items,
    edgeLive,
    nodeLive,
    memory: nextMemory,
    summary: {
      ongoing: missing.length && !ongoingCount ? '—' : ongoingCount,
      queued: missing.length && !totalQueued ? '—' : totalQueued,
      landedLastMin: missing.length && !landedLastMin ? '—' : landedLastMin,
      unavailable: missing.length > 0,
      degraded: missing.length + degradedLocations.length > 0,
      degradedLocations,
      note: [missing.length ? missing.join('、') + ' 未读到实况，统计仅含可用数据。' : '', degradedNote].filter(Boolean).join(' ')
    },
    timeline
  };
}

// 比较前后两次快照生成动效事件；小文件没抓到在途时自动补齐四步重放（SC-2）
export function liveEvents(prevSnap, nextSnap, nowInput) {
  function extractRecords(snap) {
    const map = {};
    if (!snap) return map;
    if (Array.isArray(snap.items)) {
      for (const it of snap.items) {
        for (const { inbox_id, to, stage, percent } of it?.receivers || []) {
          const key = inbox_id ? 'id:' + to + ':' + inbox_id : it.key + '->' + to;
          map[key] = { key, from: it.from, to, dbnum: it.dbnum, sesno: it.sesno, stage, percent };
        }
      }
      return map;
    }
    for (const row of Array.isArray(snap) ? snap : listOf(snap.rows)) {
      if (!row) continue;
      const act = row.activity || row;
      const to = String(row.location || act.location || '');
      const add = (item, flying) => {
        if (!item || typeof item !== 'object') return;
        const { inbox_id, from, dbnum, file_name, sesno, outcome } = item;
        const key = inbox_id ? 'id:' + to + ':' + inbox_id : from + ':' + (dbnum || file_name || '') + ':' + (sesno || '') + '->' + to;
        if (!flying && map[key]) return;
        map[key] = {
          key, to, from: String(from || ''),
          dbnum: dbnum == null ? null : Number(dbnum),
          sesno: sesno == null ? null : Number(sesno),
          stage: flying ? String(item.stage || 'download') : landedStage(outcome),
          percent: flying ? progress(Number(item.bytes_done) || 0, Number(item.bytes_total)) : received(outcome) ? 100 : null
        };
      };
      add(act.in_flight, true);
      for (const item of listOf(act.landed)) add(item, false);
    }
    return map;
  }

  const nowMs = typeof nowInput === 'number' && Number.isFinite(nowInput) ? nowInput : Date.now();
  const prevMap = extractRecords(prevSnap);
  const nextMap = extractRecords(nextSnap);
  const events = [];

  Object.keys(nextMap).forEach(k => {
    const cur = nextMap[k];
    const prev = prevMap[k];
    const { key, from, to, dbnum, sesno, stage, percent } = cur;
    const event = { key, from, to, dbnum, sesno };
    // 两次轮询间已经落盘的小文件，补齐四步回放（SC-2）。
    if (!prev && stage === 'landed') {
      for (const [step, offsetMs] of [['publish', 0], ['broadcast', 400], ['download', 800], ['landed', 1400]]) {
        events.push({ ...event, stage: step, rank: stageRank(step), offsetMs, atMs: nowMs + offsetMs, synthetic: true });
      }
      return;
    }
    const rank = stageRank(stage);
    const before = stageRank(prev?.stage);
    const advanced = rank > before || (rank === before && percent != null && (prev?.percent == null || percent > prev.percent));
    const failed = (stage === 'dead' || stage === 'retrying') && prev?.stage !== stage;
    if (!prev || advanced || failed) {
      events.push({ ...event, stage, rank, percent, offsetMs: 0, atMs: nowMs, synthetic: false });
    }
  });

  return events;
}

export function collabFmtBytes(bytes) {
  const n = Number(bytes);
  if (!Number.isFinite(n) || n <= 0) return '';
  if (n < 1024) return n + ' B';
  if (n < 1024 * 1024) return (n / 1024).toFixed(1) + ' KB';
  return (n / (1024 * 1024)).toFixed(1) + ' MB';
}

// 根据当前已连接服务器与工程列表，生成 5 步教学向导模型与实时环境诊断（纯函数，可单独单测）
export function collabGuideModel(fleet, projects, activeStep) {
  const servers = Array.isArray(fleet) ? fleet : [];
  const projs = Array.isArray(projects) ? projects.filter(Boolean) : [];
  const serverCount = servers.filter(s => s && !s.error && s.caps?.includes('collab.v1')).length;
  const brokerCount = collabBrokerChoices(servers).filter(b => b.selectable).length;
  const totalSites = projs.reduce((n, p) => n + (p.sites?.length || 0), 0);
  const groupCount = projs.reduce((n, p) => n + (p.group?.buckets?.length || 0), 0);
  const firstGroup = projs.find(p => p.group?.buckets?.length);
  const firstGroupKey = firstGroup?.key || '';
  const ready = projs.filter(p => !p.group?.buckets?.length &&
    p.sites?.filter(s => s && !collabMemberBlock(s, collabDefaultGroupId(p.code))).length >= 2);
  const firstReadyKey = ready[0]?.key || '';
  const wizard = firstReadyKey ? {
    act: 'guide-start-wizard', actLabel: '为 ' + ready[0].code + ' 组网', targetKey: firstReadyKey
  } : {};
  const steps = [
    {
      index: 0, shortTitle: '连接异地站点', title: '连接同一工程的站点',
      tone: totalSites >= 2 ? 'ok' : 'warn',
      badge: serverCount + ' 台服务器 · ' + totalSites + ' 个站点',
      summary: '通过分享链接或面板地址和令牌导入站点。工程代号相同的站点会自动归到一起。',
      points: ['同一工程至少需要两个可用站点，可以在同一台服务器上。', '在「工程与站点」查看哪些工程可以组网。'],
      exampleTitle: '组网前检查',
      exampleRows: [
        ['工程代号', '各站点一致，忽略大小写'],
        ['后端', '已启动并支持异地协同'],
        ['网络', '成员间能互访后端，且能连接中继']
      ],
      act: 'guide-import', actLabel: '连接 / 导入站点…', targetKey: ''
    },
    {
      index: 1, shortTitle: '选成员与 Broker', title: '选择成员和中继主机',
      tone: brokerCount && (ready.length || groupCount) ? 'ok' : 'warn',
      badge: brokerCount ? '已安装中继 ' + brokerCount + ' 台' : '请先安装中继',
      summary: '在「工程与站点」选择「组网」，勾选成员，再选择安装了 Mosquitto 的服务器。',
      points: ['组标识默认为小写工程代号。不同工程应使用不同的组标识。', '跨机器组网时，按向导提示在中继主机放行所选端口。'],
      exampleTitle: '需要互通的端口',
      exampleRows: [
        ['中继端口', '默认 1883，用于 MQTT 通知和对账清单'],
        ['后端端口', '接收方直接从发布方下载 CBA 增量包']
      ],
      ...wizard
    },
    {
      index: 2, shortTitle: '划分自有库与地址', title: '为每个库指定唯一写入站点',
      tone: 'info', badge: '自有库不能重叠',
      summary: '只勾选本站要修改的设计库。其他成员的库通过同步生成只读副本。',
      points: ['库号冲突时，只保留负责写入的成员。只收不发的站点不勾选自有库。', '成员代号不能重复。填写本站可连的中继地址和对端可访问的本站后端地址。'],
      exampleTitle: '三站分库示例',
      exampleRows: [
        ['主设站', '写入 6000 和 6001'],
        ['分包站', '写入 7000，接收主设站的两个库'],
        ['校对站', '只收不发，接收全部三个库']
      ],
      ...wizard
    },
    {
      index: 3, shortTitle: '预检与激活', title: '核对预检结果，再下发配置',
      tone: 'info', badge: '预检不写入配置',
      summary: '面板在当前页内存生成密钥，检查中继端口，并向各站点提交只读配置检查。',
      points: ['所有检查通过后，确认成员和分库信息，选择「下发并激活」。', '如果单个成员失败，按提示修复后单独重试。'],
      exampleTitle: '确认后的执行顺序',
      exampleRows: [
        ['准备中继', '写入账号并启动中继'],
        ['配置成员', '写入配置和组定义，探测中继后激活'],
        ['检查连接', '核对发布、订阅和对端数量']
      ]
    },
    {
      index: 4, shortTitle: '看拓扑实况与排障', title: '从成员或连线排查同步异常',
      tone: groupCount ? 'ok' : 'info', badge: groupCount ? '已有 ' + groupCount + ' 个协同组' : '建组后可查看',
      summary: '点击协同组的「查看」，切换到「拓扑」。页面可见时每 2 秒更新同步实况。',
      points: ['选择成员查看发布和订阅状态、预检结果及同步记录。', '选择下载连线查看库号和错误原因，修复问题后再重试死信。'],
      exampleTitle: '读懂同步实况',
      exampleRows: [
        ['广播', '中继转发新会话通知'],
        ['下载', '接收方拉取增量包，已知大小时显示进度'],
        ['落盘', '接收方已保存文件，可继续查看增量任务']
      ],
      act: firstGroupKey ? 'guide-open-topo' : '', actLabel: '查看 ' + (firstGroup?.group.buckets[0].group_id || '') + ' 拓扑', targetKey: firstGroupKey
    }
  ];
  const n = Number(activeStep);
  const idx = Number.isInteger(n) && n >= 0 && n < steps.length ? n : 0;
  return { activeStep: idx, serverCount, readyProjectCount: ready.length, groupCount, brokerCount,
    firstReadyKey, firstGroupKey, steps, current: steps[idx] };
}
