// =========================================================================
// 异地协同拓扑实况（规范 047 M3）
// livePollMs / liveFallback / liveMerge / liveEvents 是纯函数，可被 web-unit.js 单独抽取测试。
// 后面是拓扑动效叠层、节点活动行、右栏「正在同步」五段进度与底部 10 分钟时间轴渲染。
// =========================================================================

// 计算实况轮询间隔（毫秒）：页面隐藏或暂停时为 0，拓扑视图 2 秒，其余 10 秒
function livePollMs(opts, viewArg, pausedArg) {
  let hidden = false;
  let viewMode = 'list';
  let stage = 'status';
  let paused = false;
  if (opts && typeof opts === 'object') {
    hidden = !!opts.hidden;
    viewMode = String(opts.viewMode || opts.view || 'list');
    stage = opts.stage ? String(opts.stage) : 'status';
    paused = !!opts.paused;
  } else {
    hidden = !!opts;
    viewMode = String(viewArg || 'list');
    paused = !!pausedArg;
  }
  if (hidden || paused) return 0;
  if (stage !== 'status') return 0;
  return viewMode === 'topo' ? 2000 : 10000;
}

// 老代理或老后端不支持 collab.activity.v1 时，用已有的 status + inbox 拼出降级数据
function liveFallback(row, serverCaps) {
  function dbOf(name, rawDb) {
    if (rawDb != null && rawDb !== '') {
      const n = Number(rawDb);
      if (Number.isFinite(n) && n > 0) return n;
    }
    const m = String(name || '').match(/(\d{3,10})/);
    return m ? Number(m[1]) : null;
  }
  function stripUrlQuery(text) {
    return String(text == null ? '' : text).replace(/(https?:\/\/[^\s)?#]+)\?[^\s)#]*/gi, '$1');
  }
  const r = row || {};
  const caps = Array.isArray(serverCaps) ? serverCaps : (Array.isArray(r.caps) ? r.caps : null);
  const capMissing = Array.isArray(caps) && caps.indexOf('collab.activity.v1') < 0;
  if (r.activity && typeof r.activity === 'object' && !r.activityDegraded && !capMissing) {
    return Object.assign({ degraded: false, reason: '' }, r.activity);
  }
  const loc = r.location || (r.status && r.status.location) || null;
  const box = r.inbox;
  const items = !box ? [] : (Array.isArray(box) ? box : (Array.isArray(box.items) ? box.items : []));
  const statusBox = r.status && r.status.inbox;
  let queued = statusBox && statusBox.pending != null ? (Number(statusBox.pending) || 0) : 0;
  if (!statusBox) {
    for (let i = 0; i < items.length; i++) {
      if (items[i] && items[i].state === 'pending') queued += 1;
    }
  }
  let inFlight = null;
  const landed = [];
  for (let i = 0; i < items.length; i++) {
    const it = items[i];
    if (!it) continue;
    const from = String(it.location || it.from || '');
    const fileName = String(it.file_name || '');
    const dbnum = dbOf(fileName, it.dbnum);
    const sesno = it.declared_sesno != null ? Number(it.declared_sesno) : (it.sesno != null ? Number(it.sesno) : null);
    if (it.state === 'running' && !inFlight) {
      inFlight = {
        inbox_id: String(it.id || it.inbox_id || ''),
        from: from,
        file_name: fileName,
        dbnum: dbnum,
        sesno: sesno,
        stage: 'download',
        started_at: String(it.updated_at || it.created_at || ''),
        attempt: (Number(it.attempts) || 0) + 1,
        bytes_done: 0,
        bytes_total: null,
        degraded: true
      };
      continue;
    }
    if (it.state === 'done' || it.state === 'dead' || (it.state === 'pending' && Number(it.attempts) > 0)) {
      let outcome = 'landed';
      if (it.state === 'dead') outcome = 'dead';
      else if (it.state === 'pending') outcome = 'retrying';
      else if (it.last_status === 'skipped') outcome = 'skipped';
      landed.push({
        inbox_id: String(it.id || it.inbox_id || ''),
        from: from,
        file_name: fileName,
        dbnum: dbnum,
        sesno: sesno,
        received_at: String(it.created_at || ''),
        finished_at: String(it.updated_at || it.created_at || ''),
        outcome: outcome,
        error: it.last_error ? stripUrlQuery(it.last_error) : null,
        next_retry_at: it.state === 'pending' ? (it.next_retry_at || null) : null,
        increment: null,
        degraded: true
      });
    }
  }
  const why = capMissing
    ? '部分代理未报 collab.activity.v1，已改用收件箱摘要（不显示百分比、大小、变更数与增量状态）'
    : '部分后端不支持 /api/v1/collab/activity，已改用收件箱摘要（不显示百分比、大小、变更数与增量状态）';
  return {
    generated_at: String(r.at || ''),
    location: loc,
    queued: queued,
    in_flight: inFlight,
    published: [],
    landed: landed,
    degraded: true,
    reason: why
  };
}

// 把各成员的 activity 合并成同步批次、连线动效、节点活动行、底部摘要与 10 分钟时间轴
function liveMerge(group, snapRows, nowInput, prevState) {
  function toMs(v) {
    if (typeof v === 'number' && Number.isFinite(v)) return v;
    if (!v) return 0;
    const t = Date.parse(String(v));
    return isNaN(t) ? 0 : t;
  }
  function dbOf(name, rawDb) {
    if (rawDb != null && rawDb !== '') {
      const n = Number(rawDb);
      if (Number.isFinite(n) && n > 0) return n;
    }
    const m = String(name || '').match(/(\d{3,10})/);
    return m ? Number(m[1]) : null;
  }
  function stageRank(stage) {
    if (stage === 'publish') return 1;
    if (stage === 'broadcast') return 2;
    if (stage === 'judge') return 3;
    if (stage === 'download') return 4;
    if (stage === 'verify') return 5;
    if (stage === 'swap') return 6;
    if (stage === 'landed' || stage === 'skipped') return 7;
    return 0;
  }
  function rankStage(rank) {
    if (rank >= 7) return 'landed';
    if (rank === 6) return 'swap';
    if (rank === 5) return 'verify';
    if (rank === 4) return 'download';
    if (rank === 3) return 'judge';
    if (rank === 2) return 'broadcast';
    return 'publish';
  }
  function codeLabel(dbnum, sesno, fileName) {
    const head = dbnum != null ? String(dbnum) : (fileName || '文件');
    return sesno != null ? (head + '·s' + sesno) : head;
  }
  function buildFiveSteps(stage, outcome, incState) {
    const names = [
      { key: 'publish', label: '发布' },
      { key: 'broadcast', label: '广播' },
      { key: 'download', label: '下载' },
      { key: 'swap', label: '落盘' },
      { key: 'increment', label: '增量' }
    ];
    let idx = 1;
    let failedIdx = 0;
    if (outcome === 'dead' || outcome === 'retrying' || stage === 'dead' || stage === 'retrying') {
      idx = 3;
      failedIdx = 3;
    } else if (outcome === 'landed' || outcome === 'skipped' || stage === 'landed') {
      idx = 5;
      if (incState === 'failed') failedIdx = 5;
    } else if (stage === 'verify' || stage === 'swap') {
      idx = 4;
    } else if (stage === 'judge' || stage === 'download') {
      idx = 3;
    } else if (stage === 'broadcast') {
      idx = 2;
    }
    return names.map((s, i) => {
      const pos = i + 1;
      let st = 'todo';
      if (failedIdx === pos) st = 'bad';
      else if (pos < idx) st = 'done';
      else if (pos === idx) {
        if (pos === 5) {
          if (incState === 'done' || outcome === 'skipped') st = 'done';
          else if (incState === 'running' || incState === 'queued' || incState === 'waiting') st = 'active';
          else st = 'done';
        } else {
          st = 'active';
        }
      }
      return { key: s.key, label: s.label, state: st };
    });
  }
  function incWordOf(state) {
    if (state === 'waiting') return '等待触发';
    if (state === 'queued') return '排队中';
    if (state === 'running') return '运行中';
    if (state === 'done') return '已完成';
    if (state === 'failed') return '失败';
    return '未知';
  }

  const nowMs = toMs(nowInput) || Date.now();
  const members = Array.isArray(group && group.members) ? group.members : [];
  const memberLocs = [];
  for (let i = 0; i < members.length; i++) {
    const loc = String((members[i] && members[i].location) || '').trim();
    if (loc && memberLocs.indexOf(loc) < 0) memberLocs.push(loc);
  }
  const rows = Array.isArray(snapRows) ? snapRows : [];
  for (let i = 0; i < rows.length; i++) {
    const loc = String((rows[i] && (rows[i].location || (rows[i].activity && rows[i].activity.location))) || '').trim();
    if (loc && memberLocs.indexOf(loc) < 0) memberLocs.push(loc);
  }

  // 读取上一拍记忆，保证同一接收方同一批次阶段和百分比不回退
  const prevMap = {};
  if (prevState && prevState.memory && typeof prevState.memory === 'object') {
    Object.keys(prevState.memory).forEach(k => { prevMap[k] = prevState.memory[k]; });
  } else if (prevState && Array.isArray(prevState.items)) {
    for (let i = 0; i < prevState.items.length; i++) {
      const it = prevState.items[i];
      const recs = (it && it.receivers) || [];
      for (let j = 0; j < recs.length; j++) {
        const r = recs[j];
        if (r && r.to) prevMap[it.key + '->' + r.to] = { stage: r.stage, percent: r.percent };
      }
    }
  }
  const nextMemory = {};

  const actsByLoc = {};
  const degradedLocations = [];
  let degradedNote = '';
  let totalQueued = 0;
  let landedLastMin = 0;

  for (let i = 0; i < rows.length; i++) {
    const row = rows[i] || {};
    const act = typeof liveFallback === 'function'
      ? liveFallback(row, row.caps)
      : (row.activity || { queued: 0, in_flight: null, published: [], landed: [], degraded: true });
    const loc = String(row.location || act.location || '').trim();
    if (!loc) continue;
    actsByLoc[loc] = act;
    totalQueued += Number(act.queued) || 0;
    if (act.degraded) {
      if (degradedLocations.indexOf(loc) < 0) degradedLocations.push(loc);
      if (!degradedNote && act.reason) degradedNote = act.reason;
    }
  }

  const batches = {};
  const batchOrder = [];
  function ensureBatch(from, dbnum, sesno, fileName) {
    const f = String(from || 'unknown');
    const db = dbOf(fileName, dbnum);
    const ses = sesno != null && sesno !== '' && Number.isFinite(Number(sesno)) ? Number(sesno) : null;
    const idPart = db != null ? String(db) : String(fileName || 'unknown');
    const sesPart = ses != null ? String(ses) : 'na';
    const key = f + ':' + idPart + ':' + sesPart;
    if (!batches[key]) {
      batches[key] = {
        key: key,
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
        byReceiver: {}
      };
      batchOrder.push(key);
    }
    if (fileName && !batches[key].file_name) batches[key].file_name = String(fileName);
    return batches[key];
  }

  // 1. 汇入各成员的发布台账
  Object.keys(actsByLoc).forEach(loc => {
    const act = actsByLoc[loc];
    const pubList = Array.isArray(act.published) ? act.published : [];
    for (let i = 0; i < pubList.length; i++) {
      const p = pubList[i];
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
  });

  // 2. 汇入各成员的已落盘/死信/重试记录
  Object.keys(actsByLoc).forEach(toLoc => {
    const act = actsByLoc[toLoc];
    const landedList = Array.isArray(act.landed) ? act.landed : [];
    for (let i = 0; i < landedList.length; i++) {
      const l = landedList[i];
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
      const stage = l.outcome === 'dead' ? 'dead' : (l.outcome === 'retrying' ? 'retrying' : 'landed');
      b.byReceiver[toLoc] = {
        to: toLoc,
        inbox_id: String(l.inbox_id || ''),
        inFlight: false,
        stage: stage,
        percent: l.outcome === 'landed' || l.outcome === 'skipped' ? 100 : null,
        bytes_done: 0,
        bytes_total: null,
        outcome: String(l.outcome || 'landed'),
        error: l.error || null,
        next_retry_at: l.next_retry_at || null,
        increment: l.increment && typeof l.increment === 'object'
          ? { state: String(l.increment.state || 'unknown'), task_id: l.increment.task_id || null }
          : null,
        started_at: String(l.received_at || ''),
        finished_at: String(l.finished_at || ''),
        finishedMs: finMs,
        degraded: !!(act.degraded || l.degraded)
      };
    }
  });

  // 3. 汇入各成员正在处理的 in_flight（优先级高于历史 landed）
  Object.keys(actsByLoc).forEach(toLoc => {
    const act = actsByLoc[toLoc];
    const f = act && act.in_flight;
    if (!f || typeof f !== 'object') return;
    const b = ensureBatch(f.from || 'unknown', f.dbnum, f.sesno, f.file_name);
    if (act.degraded || f.degraded) b.degraded = true;
    const stMs = toMs(f.started_at) || nowMs;
    if (stMs > b.updatedMs) {
      b.updatedMs = stMs;
      b.updated_at = String(f.started_at || '');
    }
    const memKey = b.key + '->' + toLoc;
    const mem = prevMap[memKey];
    let stage = String(f.stage || 'download');
    if (mem && mem.stage && stageRank(mem.stage) > stageRank(stage) && stageRank(mem.stage) <= 6) {
      stage = rankStage(stageRank(mem.stage));
    }
    const done = Math.max(0, Number(f.bytes_done) || 0);
    const total = f.bytes_total != null && Number(f.bytes_total) > 0 ? Number(f.bytes_total) : null;
    let pct = total ? Math.min(100, Math.floor((done * 100) / total)) : null;
    if (mem && mem.percent != null && pct != null && pct < mem.percent) {
      pct = mem.percent;
    }
    nextMemory[memKey] = { stage: stage, percent: pct };
    b.byReceiver[toLoc] = {
      to: toLoc,
      inbox_id: String(f.inbox_id || ''),
      inFlight: true,
      stage: stage,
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
  });

  // 4. 组装批次列表与每个批次的接收方五段进度
  const items = [];
  let ongoingCount = 0;
  for (let i = 0; i < batchOrder.length; i++) {
    const b = batches[batchOrder[i]];
    const targets = [];
    for (let m = 0; m < memberLocs.length; m++) {
      if (memberLocs[m] !== b.from) targets.push(memberLocs[m]);
    }
    Object.keys(b.byReceiver).forEach(toLoc => {
      if (toLoc !== b.from && targets.indexOf(toLoc) < 0) targets.push(toLoc);
    });
    const pubMs = toMs(b.published_at);
    const recentPub = pubMs > 0 && nowMs - pubMs <= 4000;
    const receivers = [];
    let anyRunning = false;
    let anyFailed = false;
    let anyRetrying = false;
    let anyRecentDone = false;

    for (let t = 0; t < targets.length; t++) {
      const toLoc = targets[t];
      let rec = b.byReceiver[toLoc];
      if (!rec) {
        if (!b.published_at) continue;
        const initStage = recentPub ? 'broadcast' : 'publish';
        rec = {
          to: toLoc,
          inbox_id: '',
          inFlight: recentPub,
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
      const incState = rec.increment && rec.increment.state ? rec.increment.state : '';
      const steps = buildFiveSteps(rec.stage, rec.outcome, incState);
      const isFreshDone = (rec.outcome === 'landed' || rec.outcome === 'skipped') && rec.finishedMs > 0 && (nowMs - rec.finishedMs <= 10000);
      const isIncActive = incState === 'waiting' || incState === 'queued' || incState === 'running';
      if (rec.inFlight || isIncActive) anyRunning = true;
      if (rec.outcome === 'dead' || incState === 'failed') anyFailed = true;
      if (rec.outcome === 'retrying') anyRetrying = true;
      if (isFreshDone) anyRecentDone = true;
      nextMemory[b.key + '->' + toLoc] = { stage: rec.stage, percent: rec.percent };
      receivers.push(Object.assign({}, rec, {
        code: codeLabel(b.dbnum, b.sesno, b.file_name),
        steps: steps
      }));
    }

    let batchState = 'landed';
    if (anyRunning) batchState = 'running';
    else if (anyFailed) batchState = 'failed';
    else if (anyRetrying) batchState = 'retrying';
    const active = anyRunning || anyRetrying || anyRecentDone || recentPub;
    if (anyRunning || anyRetrying) ongoingCount += 1;

    items.push({
      key: b.key,
      from: b.from,
      dbnum: b.dbnum,
      sesno_from: b.sesno_from,
      sesno_to: b.sesno_to,
      sesno: b.sesno,
      file_name: b.file_name,
      code: codeLabel(b.dbnum, b.sesno, b.file_name),
      cba_bytes: b.cba_bytes,
      diff: b.diff,
      published_at: b.published_at,
      updated_at: b.updated_at || b.published_at,
      updatedMs: b.updatedMs || pubMs,
      active: active,
      state: batchState,
      degraded: b.degraded,
      receivers: receivers
    });
  }

  items.sort((a, b) => {
    if (a.active !== b.active) return a.active ? -1 : 1;
    return (b.updatedMs || 0) - (a.updatedMs || 0);
  });

  // 5. 计算每条拓扑连线的实况状态（并发多条自动合并为「6000·s113 等 N 项」）
  const edgeLive = {};
  const pairBuckets = {};
  for (let i = 0; i < items.length; i++) {
    const it = items[i];
    const pubMs = toMs(it.published_at);
    if (pubMs > 0 && nowMs - pubMs <= 4000) {
      const mKey = 'mqtt:' + it.from;
      if (!edgeLive[mKey]) {
        edgeLive[mKey] = {
          key: mKey,
          liveState: 'broadcast',
          flying: true,
          flowing: false,
          chip: '广播 ' + it.code,
          concurrentCount: 1,
          items: [it.code]
        };
      }
    }
    for (let j = 0; j < it.receivers.length; j++) {
      const rec = it.receivers[j];
      const dKey = 'dl:' + it.from + '->' + rec.to;
      const isFreshDone = (rec.outcome === 'landed' || rec.outcome === 'skipped') && rec.finishedMs > 0 && (nowMs - rec.finishedMs <= 10000);
      const isFailed = rec.outcome === 'dead' || rec.outcome === 'retrying';
      if (!rec.inFlight && !isFreshDone && !isFailed) continue;
      if (rec.inFlight && (rec.stage === 'broadcast' || rec.stage === 'judge') && (nowMs - rec.finishedMs <= 2000)) {
        const subMqtt = 'mqtt:' + rec.to;
        if (!edgeLive[subMqtt]) {
          edgeLive[subMqtt] = {
            key: subMqtt,
            liveState: 'broadcast',
            flying: true,
            flowing: false,
            chip: '投递 ' + it.code,
            concurrentCount: 1,
            items: [it.code]
          };
        }
      }
      if (!pairBuckets[dKey]) pairBuckets[dKey] = [];
      pairBuckets[dKey].push({ item: it, rec: rec, isFreshDone: isFreshDone, isFailed: isFailed });
    }
  }

  Object.keys(pairBuckets).forEach(dKey => {
    const list = pairBuckets[dKey];
    if (!list || !list.length) return;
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
    let percent = top.rec.percent;
    if (top.rec.inFlight) {
      if (top.rec.stage === 'verify' || top.rec.stage === 'swap') {
        liveState = 'landing';
        flowing = false;
        chip = code + ' 落盘中';
      } else {
        liveState = 'downloading';
        flowing = true;
        chip = code + (percent != null ? (' ' + percent + '%') : ' 下载中');
      }
    } else if (top.isFailed) {
      liveState = 'failed';
      flowing = false;
      chip = code + ' ' + (top.rec.outcome === 'retrying' ? '待重试' : (top.rec.error || '死信'));
    }
    if (list.length > 1) {
      chip = code + ' 等 ' + list.length + ' 项' + (liveState === 'downloading' && percent != null ? (' · ' + percent + '%') : '');
    }
    edgeLive[dKey] = {
      key: dKey,
      liveState: liveState,
      flying: false,
      flowing: flowing,
      percent: percent,
      chip: chip,
      concurrentCount: list.length,
      items: list.map(x => x.item.code)
    };
  });

  // 6. 计算每个成员节点的实况活动行
  const nodeLive = {};
  for (let i = 0; i < memberLocs.length; i++) {
    const loc = memberLocs[i];
    let picked = null;
    for (let k = 0; k < items.length; k++) {
      const it = items[k];
      for (let r = 0; r < it.receivers.length; r++) {
        const rec = it.receivers[r];
        if (rec.to !== loc) continue;
        if (rec.inFlight) {
          const isSwap = rec.stage === 'verify' || rec.stage === 'swap';
          picked = {
            location: loc,
            state: isSwap ? 'landing' : 'downloading',
            text: isSwap
              ? ('落盘中 · ' + it.code)
              : ('下载 ' + it.code + (rec.percent != null ? (' ' + rec.percent + '%') : '')),
            percent: isSwap ? 100 : rec.percent,
            flash: false,
            taskId: '',
            incrementState: ''
          };
          break;
        }
      }
      if (picked) break;
    }
    if (!picked) {
      for (let k = 0; k < items.length; k++) {
        const it = items[k];
        const pubMs = toMs(it.published_at);
        if (it.from === loc && pubMs > 0 && nowMs - pubMs <= 5000) {
          picked = {
            location: loc,
            state: 'publish',
            text: '发布 ' + it.code,
            percent: null,
            flash: nowMs - pubMs <= 2000,
            taskId: '',
            incrementState: ''
          };
          break;
        }
      }
    }
    if (!picked) {
      for (let k = 0; k < items.length; k++) {
        const it = items[k];
        for (let r = 0; r < it.receivers.length; r++) {
          const rec = it.receivers[r];
          if (rec.to !== loc) continue;
          if (rec.increment && rec.increment.state && rec.increment.state !== 'unknown') {
            const st = rec.increment.state;
            picked = {
              location: loc,
              state: st === 'failed' ? 'failed' : 'increment',
              text: '增量 · 收到 ' + (it.dbnum != null ? it.dbnum : it.code) + ' ' + incWordOf(st),
              percent: null,
              flash: false,
              taskId: rec.increment.task_id ? String(rec.increment.task_id) : '',
              incrementState: st
            };
            break;
          }
          if (rec.outcome === 'dead' || rec.outcome === 'retrying') {
            picked = {
              location: loc,
              state: 'failed',
              text: (rec.outcome === 'retrying' ? '重试中 · ' : '死信 · ') + it.code,
              percent: null,
              flash: false,
              taskId: '',
              incrementState: ''
            };
            break;
          }
        }
        if (picked) break;
      }
    }
    nodeLive[loc] = picked || {
      location: loc,
      state: 'idle',
      text: '空闲',
      percent: null,
      flash: false,
      taskId: '',
      incrementState: ''
    };
  }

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
    for (let i = 0; i < items.length; i++) {
      const it = items[i];
      for (let r = 0; r < it.receivers.length; r++) {
        const rec = it.receivers[r];
        const t = rec.finishedMs || it.updatedMs || 0;
        if (t > bStart && t <= bEnd) {
          count += 1;
          if (rec.outcome === 'dead' || rec.outcome === 'retrying') state = 'bad';
          else if (rec.inFlight && state !== 'bad') state = 'running';
          else if (state === 'idle') state = 'ok';
        }
      }
    }
    timeline.push({
      index: b,
      startMs: bStart,
      endMs: bEnd,
      state: state,
      count: count
    });
  }

  return {
    nowMs: nowMs,
    items: items,
    edgeLive: edgeLive,
    nodeLive: nodeLive,
    memory: nextMemory,
    summary: {
      ongoing: ongoingCount,
      queued: totalQueued,
      landedLastMin: landedLastMin,
      degraded: degradedLocations.length > 0,
      degradedLocations: degradedLocations,
      note: degradedLocations.length > 0
        ? (degradedNote || ('成员 ' + degradedLocations.join('、') + ' 未提供实况接口，已降级为收件箱摘要'))
        : ''
    },
    timeline: timeline
  };
}

// 比较前后两次快照生成动效事件；小文件没抓到在途时自动补齐四步重放（SC-2）
function liveEvents(prevSnap, nextSnap, nowInput) {
  function stageRank(stage) {
    if (stage === 'publish') return 1;
    if (stage === 'broadcast') return 2;
    if (stage === 'judge') return 3;
    if (stage === 'download') return 4;
    if (stage === 'verify') return 5;
    if (stage === 'swap') return 6;
    if (stage === 'landed' || stage === 'skipped') return 7;
    return 0;
  }
  function extractRecords(snap) {
    const map = {};
    if (!snap) return map;
    if (Array.isArray(snap.items)) {
      for (let i = 0; i < snap.items.length; i++) {
        const it = snap.items[i];
        const recs = (it && it.receivers) || [];
        for (let r = 0; r < recs.length; r++) {
          const rec = recs[r];
          const k = (rec.inbox_id ? ('id:' + rec.inbox_id) : (it.key + '->' + rec.to));
          map[k] = {
            key: k,
            batchKey: it.key,
            from: it.from,
            to: rec.to,
            dbnum: it.dbnum,
            sesno: it.sesno,
            stage: rec.stage,
            percent: rec.percent,
            outcome: rec.outcome
          };
        }
      }
      return map;
    }
    const rows = Array.isArray(snap) ? snap : (Array.isArray(snap.rows) ? snap.rows : []);
    for (let i = 0; i < rows.length; i++) {
      const row = rows[i] || {};
      const act = row.activity || row;
      const to = String(row.location || act.location || '');
      const f = act.in_flight;
      if (f && typeof f === 'object') {
        const k = f.inbox_id ? ('id:' + f.inbox_id) : (f.from + ':' + (f.dbnum || f.file_name || '') + ':' + (f.sesno || '') + '->' + to);
        const total = f.bytes_total != null && Number(f.bytes_total) > 0 ? Number(f.bytes_total) : null;
        const pct = total ? Math.min(100, Math.floor(((Number(f.bytes_done) || 0) * 100) / total)) : null;
        map[k] = {
          key: k,
          from: String(f.from || ''),
          to: to,
          dbnum: f.dbnum != null ? Number(f.dbnum) : null,
          sesno: f.sesno != null ? Number(f.sesno) : null,
          stage: String(f.stage || 'download'),
          percent: pct,
          outcome: null
        };
      }
      const landed = Array.isArray(act.landed) ? act.landed : [];
      for (let j = 0; j < landed.length; j++) {
        const l = landed[j];
        if (!l) continue;
        const k = l.inbox_id ? ('id:' + l.inbox_id) : (l.from + ':' + (l.dbnum || l.file_name || '') + ':' + (l.sesno || '') + '->' + to);
        if (map[k]) continue;
        map[k] = {
          key: k,
          from: String(l.from || ''),
          to: to,
          dbnum: l.dbnum != null ? Number(l.dbnum) : null,
          sesno: l.sesno != null ? Number(l.sesno) : null,
          stage: l.outcome === 'dead' ? 'dead' : (l.outcome === 'retrying' ? 'retrying' : 'landed'),
          percent: l.outcome === 'landed' || l.outcome === 'skipped' ? 100 : null,
          outcome: String(l.outcome || 'landed')
        };
      }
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
    if (!prev) {
      // 小文件在两次轮询间直接落盘，没抓到在途：补齐完整四步重放（SC-2）
      if (cur.stage === 'landed' || cur.outcome === 'landed' || cur.outcome === 'skipped') {
        const steps = [
          { stage: 'publish', offsetMs: 0 },
          { stage: 'broadcast', offsetMs: 400 },
          { stage: 'download', offsetMs: 800 },
          { stage: 'landed', offsetMs: 1400 }
        ];
        for (let s = 0; s < steps.length; s++) {
          events.push({
            key: cur.key,
            from: cur.from,
            to: cur.to,
            dbnum: cur.dbnum,
            sesno: cur.sesno,
            stage: steps[s].stage,
            rank: stageRank(steps[s].stage),
            offsetMs: steps[s].offsetMs,
            atMs: nowMs + steps[s].offsetMs,
            synthetic: true
          });
        }
      } else {
        events.push({
          key: cur.key,
          from: cur.from,
          to: cur.to,
          dbnum: cur.dbnum,
          sesno: cur.sesno,
          stage: cur.stage,
          rank: stageRank(cur.stage),
          percent: cur.percent,
          offsetMs: 0,
          atMs: nowMs,
          synthetic: false
        });
      }
      return;
    }
    const prevR = stageRank(prev.stage);
    const curR = stageRank(cur.stage);
    // 阶段只增不退
    if (curR > prevR) {
      events.push({
        key: cur.key,
        from: cur.from,
        to: cur.to,
        dbnum: cur.dbnum,
        sesno: cur.sesno,
        stage: cur.stage,
        rank: curR,
        percent: cur.percent,
        offsetMs: 0,
        atMs: nowMs,
        synthetic: false
      });
    } else if (curR === prevR && cur.percent != null && (prev.percent == null || cur.percent > prev.percent)) {
      events.push({
        key: cur.key,
        from: cur.from,
        to: cur.to,
        dbnum: cur.dbnum,
        sesno: cur.sesno,
        stage: cur.stage,
        rank: curR,
        percent: cur.percent,
        offsetMs: 0,
        atMs: nowMs,
        synthetic: false
      });
    } else if ((cur.stage === 'dead' || cur.stage === 'retrying') && prev.stage !== cur.stage) {
      events.push({
        key: cur.key,
        from: cur.from,
        to: cur.to,
        dbnum: cur.dbnum,
        sesno: cur.sesno,
        stage: cur.stage,
        rank: 0,
        offsetMs: 0,
        atMs: nowMs,
        synthetic: false
      });
    }
  });

  return events;
}

// -------------------------------------------------------------------------
// 实况状态与页面渲染辅助
// -------------------------------------------------------------------------
let collabLivePaused = false;
let collabLiveOnlyActive = false;
let collabLiveState = null;
let collabLiveEvents = [];

function collabReducedMotion() {
  try {
    return typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches;
  } catch (_) {
    return false;
  }
}

// 清理上一轮未执行完的小文件合成回放定时器
function collabClearReplayTimers() {
  if (typeof collabReplayTimers === 'undefined' || !Array.isArray(collabReplayTimers)) return;
  while (collabReplayTimers.length) {
    clearTimeout(collabReplayTimers.pop());
  }
}

// 将小文件在两次轮询间直接落盘的四步合成事件（0 / 400 / 800 / 1400ms）驱动到拓扑图过渡帧
function collabScheduleSyntheticReplay(events, latest, baseRows, baseNow) {
  collabClearReplayTimers();
  if (!Array.isArray(events) || !events.length || collabReducedMotion()) return;
  const syn = events.filter(ev => ev && ev.synthetic && ev.from && ev.to);
  if (!syn.length) return;
  const offsets = [0, 400, 800, 1400];
  offsets.forEach(offsetMs => {
    const frameEvs = syn.filter(ev => Number(ev.offsetMs) === offsetMs);
    if (!frameEvs.length) return;
    const applyFrame = () => {
      if (typeof collabStage !== 'undefined' && collabStage !== 'status') return;
      if (!collabLiveState || typeof collabPaintStatus !== 'function') return;
      for (let i = 0; i < frameEvs.length; i++) {
        const ev = frameEvs[i];
        const code = (ev.dbnum != null ? String(ev.dbnum) : '文件') + (ev.sesno != null ? ('·s' + ev.sesno) : '');
        const mKey = 'mqtt:' + ev.from;
        const subKey = 'mqtt:' + ev.to;
        const dKey = 'dl:' + ev.from + '->' + ev.to;
        if (ev.stage === 'publish') {
          collabLiveState.nodeLive[ev.from] = {
            location: ev.from, state: 'publish', text: '发布 ' + code, percent: null, flash: true, taskId: '', incrementState: ''
          };
          collabLiveState.edgeLive[mKey] = {
            key: mKey, liveState: 'broadcast', flying: true, flowing: false, chip: '广播 ' + code, concurrentCount: 1, items: [code]
          };
        } else if (ev.stage === 'broadcast') {
          collabLiveState.edgeLive[subKey] = {
            key: subKey, liveState: 'broadcast', flying: true, flowing: false, chip: '投递 ' + code, concurrentCount: 1, items: [code]
          };
        } else if (ev.stage === 'download') {
          delete collabLiveState.edgeLive[mKey];
          delete collabLiveState.edgeLive[subKey];
          collabLiveState.edgeLive[dKey] = {
            key: dKey, liveState: 'downloading', flying: false, flowing: true, percent: 65, chip: code + ' 下载中', concurrentCount: 1, items: [code]
          };
          collabLiveState.nodeLive[ev.to] = {
            location: ev.to, state: 'downloading', text: '下载 ' + code, percent: 65, flash: false, taskId: '', incrementState: ''
          };
        } else if (ev.stage === 'landed') {
          collabLiveState = liveMerge(latest, baseRows, (baseNow || Date.now()) + offsetMs, collabLiveState);
        }
      }
      collabPaintStatus();
    };
    if (offsetMs <= 0) {
      applyFrame();
    } else if (typeof collabReplayTimers !== 'undefined' && Array.isArray(collabReplayTimers)) {
      collabReplayTimers.push(setTimeout(applyFrame, offsetMs));
    }
  });
}

function collabFmtBytes(bytes) {
  const n = Number(bytes);
  if (!Number.isFinite(n) || n <= 0) return '';
  if (n < 1024) return n + ' B';
  if (n < 1024 * 1024) return (n / 1024).toFixed(1) + ' KB';
  return (n / (1024 * 1024)).toFixed(1) + ' MB';
}

// 渲染右栏「正在同步」与最近同步合并卡（对应 S24 右栏）
function collabLiveSideHtml(entries, live) {
  if (!live) return collabRecentHtml(entries);
  const allItems = live.items || [];
  const shown = collabLiveOnlyActive ? allItems.filter(it => it.active) : allItems.slice(0, 12);
  const filterBtn = collabLiveOnlyActive
    ? '<button type="button" class="btn-sm active" data-collab-act="live-filter" aria-pressed="true">只看进行中</button>'
    : '<button type="button" class="btn-sm" data-collab-act="live-filter" aria-pressed="false">只看进行中</button>';
  let body = '';
  if (!shown.length) {
    body = '<p class="empty-cell">' + (collabLiveOnlyActive ? '当前没有正在同步的批次' : '最近没有同步记录') + '</p>';
  } else {
    const cards = [];
    for (let i = 0; i < shown.length; i++) {
      const it = shown[i];
      const sesRange = it.sesno_from != null && it.sesno_to != null
        ? ('会话 ' + it.sesno_from + ' → ' + it.sesno_to)
        : (it.sesno != null ? ('会话 ' + it.sesno) : '');
      const sizeText = collabFmtBytes(it.cba_bytes);
      let diffText = '';
      if (it.diff) {
        diffText = '+' + it.diff.inserted + ' / -' + it.diff.deleted + ' / ~' + it.diff.modified;
      }
      const badgeTone = it.state === 'running' ? 'warn' : (it.state === 'failed' || it.state === 'retrying' ? 'bad' : 'ok');
      const badgeWord = it.state === 'running' ? '同步中' : (it.state === 'failed' ? '失败' : (it.state === 'retrying' ? '待重试' : '已落盘'));
      const metaBits = ['发布方 ' + it.from, sesRange, sizeText, diffText].filter(Boolean).join(' · ');
      const recRows = [];
      for (let r = 0; r < it.receivers.length; r++) {
        const rec = it.receivers[r];
        const stepPills = (rec.steps || []).map(st => {
          if (st.state === 'done') return '<span class="ct-step ct-step-done">' + esc(st.label) + '</span>';
          if (st.state === 'active') return '<span class="ct-step ct-step-active">' + esc(st.label) + '</span>';
          if (st.state === 'bad') return '<span class="ct-step ct-step-bad">' + esc(st.label) + '</span>';
          return '<span class="ct-step">' + esc(st.label) + '</span>';
        }).join('');
        let rightNote = '';
        if (rec.inFlight) {
          rightNote = rec.stage === 'verify' || rec.stage === 'swap'
            ? '落盘中'
            : (rec.percent != null ? ('下载 ' + rec.percent + '%') : '下载中');
        } else if (rec.outcome === 'dead') {
          rightNote = '死信：' + (rec.error || '失败');
        } else if (rec.outcome === 'retrying') {
          rightNote = '待重试';
        } else if (rec.increment && rec.increment.state && rec.increment.state !== 'unknown') {
          const taskBtn = rec.increment.task_id
            ? ' <button type="button" class="btn-link" data-collab-act="go-task" data-task-id="' + esc(rec.increment.task_id) + '">增量任务 →</button>'
            : '';
          rightNote = '增量 ' + esc(rec.increment.state) + taskBtn;
        } else {
          rightNote = rec.outcome === 'skipped' ? '已跳过' : '已落盘';
        }
        const bar = rec.inFlight && rec.percent != null
          ? '<div class="ct-prog"><div class="ct-prog-fill" style="width:' + Math.max(0, Math.min(100, rec.percent)) + '%"></div></div>'
          : '';
        recRows.push('<div class="ct-sync-rec"><div class="ct-sync-rec-top"><span class="cell-mono">' + esc(it.from + ' → ' + rec.to) + '</span><span class="ct-sync-note">' + rightNote + '</span></div>'
          + '<div class="ct-steps">' + stepPills + '</div>' + bar + '</div>');
      }
      cards.push('<div class="ct-sync-item"><div class="ct-sync-head"><b>' + esc(it.dbnum != null ? ('库 ' + it.dbnum) : it.code) + '</b>'
        + collabPill(badgeTone, badgeWord) + '</div>'
        + '<div class="card-note">' + esc(metaBits) + '</div>'
        + recRows.join('') + '</div>');
    }
    body = '<div class="ct-sync-list">' + cards.join('') + '</div>';
  }
  const sum = live.summary || { ongoing: 0, queued: 0, landedLastMin: 0 };
  return '<div class="ct-card-head"><h3 class="ct-card-title">正在同步</h3>' + filterBtn + '</div>'
    + body
    + '<p class="card-note ct-foot-note">进行中 ' + sum.ongoing + ' · 排队 ' + sum.queued + ' · 近 1 分钟落盘 ' + sum.landedLastMin + '</p>';
}

// 渲染拓扑底部的实况条与近 10 分钟时间轴（对应 S24 底部）
function collabLiveBarHtml(live) {
  if (!live) return '';
  const sum = live.summary || { ongoing: 0, queued: 0, landedLastMin: 0, degraded: false, note: '' };
  const pauseBtn = collabLivePaused
    ? '<button type="button" class="btn-sm active" data-collab-act="live-pause" aria-pressed="true">继续实况</button>'
    : '<button type="button" class="btn-sm" data-collab-act="live-pause" aria-pressed="false">暂停实况</button>';
  const dots = (live.timeline || []).map(slot => {
    if (slot.state === 'bad') return '<span class="ct-tl-dot ct-tl-bad"></span>';
    if (slot.state === 'running') return '<span class="ct-tl-dot ct-tl-run"></span>';
    if (slot.state === 'ok') return '<span class="ct-tl-dot ct-tl-ok"></span>';
    return '<span class="ct-tl-dot"></span>';
  }).join('');
  const degBanner = sum.degraded && sum.note
    ? '<div class="ct-live-degraded">' + esc(sum.note) + '</div>'
    : '';
  return '<div class="ct-live-bar"><div class="ct-live-top"><div class="ct-live-metrics">'
    + '<span class="ct-live-badge">' + (collabLivePaused ? '已暂停' : '实况 · 每 2 秒') + '</span>'
    + '<span>进行中 <b>' + sum.ongoing + '</b></span>'
    + '<span>排队 <b>' + sum.queued + '</b></span>'
    + '<span>近 1 分钟落盘 <b>' + sum.landedLastMin + '</b></span>'
    + '</div><div class="ct-live-Right">'
    + '<span class="card-note">近 10 分钟</span><div class="ct-tl">' + dots + '</div>' + pauseBtn
    + '</div></div>' + degBanner + '</div>';
}

// =========================================================================
// 异地协同 5 步交互式组网教学向导（纯函数 collabGuideModel + 界面渲染）
// =========================================================================

let collabGuideOpen = null;
let collabGuideStep = 0;

// 根据当前已连接服务器与工程列表，生成 5 步教学向导模型与实时环境诊断（纯函数，可单独单测）
function collabGuideModel(fleet, projects, activeStep) {
  const servers = Array.isArray(fleet) ? fleet : [];
  const projs = Array.isArray(projects) ? projects : [];
  const serverCount = servers.length;
  let brokerCount = 0;
  let runningBrokerCount = 0;
  for (let i = 0; i < servers.length; i++) {
    const s = servers[i];
    if (s && Array.isArray(s.caps) && s.caps.indexOf('broker.v1') >= 0 && s.broker && s.broker.installed) {
      brokerCount += 1;
      if (s.broker.running) runningBrokerCount += 1;
    }
  }
  let groupCount = 0;
  let readyProjectCount = 0;
  let firstReadyKey = '';
  let firstReadyCode = '';
  let firstGroupKey = '';
  let firstGroupId = '';
  for (let i = 0; i < projs.length; i++) {
    const p = projs[i];
    if (!p) continue;
    if (p.group && Array.isArray(p.group.buckets) && p.group.buckets.length) {
      groupCount += p.group.buckets.length;
      if (!firstGroupKey) {
        firstGroupKey = String(p.key || '');
        firstGroupId = String((p.group.buckets[0] && p.group.buckets[0].group_id) || p.code || '');
      }
    } else {
      const sites = Array.isArray(p.sites) ? p.sites : [];
      let avail = 0;
      for (let j = 0; j < sites.length; j++) {
        if (sites[j] && sites[j].backend === 'up') avail += 1;
      }
      if (avail >= 2) {
        readyProjectCount += 1;
        if (!firstReadyKey) {
          firstReadyKey = String(p.key || '');
          firstReadyCode = String(p.code || '');
        }
      }
    }
  }

  const totalSites = projs.reduce((acc, p) => acc + (Array.isArray(p && p.sites) ? p.sites.length : 0), 0);
  const step1Ok = serverCount >= 2 || totalSites >= 2;
  const step2Ok = brokerCount >= 1 && (readyProjectCount >= 1 || groupCount >= 1);

  const steps = [
    {
      index: 0,
      shortTitle: '连接异地站点',
      title: '第 1 步：把异地服务器的站点连接进面板',
      tone: step1Ok ? 'ok' : 'warn',
      badge: step1Ok ? ('已连接 ' + serverCount + ' 台服务器 / ' + totalSites + ' 个站点') : '待添加远端服务器',
      summary: '两台或多台服务器上的站点，只要「工程代号（project_code，如 AMS、SCB）」相同，面板会自动把它们归并到同一个工程行下。',
      points: [
        '在左侧边栏底部点「连接 / 导入站点…」，填入远端服务器的面板地址（如 http://10.0.0.19:8600）与访问令牌，或直接粘贴分享链接。',
        '确保参与组网的各站点「后端（aios-database）」服务处于「在跑」状态。',
        '同一个工程至少要有 2 个可用站点（可跨多台服务器，也可同机多站点）才能开始组网。'
      ],
      exampleTitle: '组网前提检查清单',
      exampleRows: [
        ['工程代号一致', '各站点的 project_code 相同（如都填 AMS 或 SCB，忽略大小写）'],
        ['后端服务在跑', '各站点后端已启动，且支持 collab.v1 异地协同能力'],
        ['网络可达', '成员之间能访问彼此的后端端口，且能连上 Broker 的 1883 端口']
      ],
      act: 'guide-import',
      actLabel: '打开「连接 / 导入站点…」',
      targetKey: ''
    },
    {
      index: 1,
      shortTitle: '选成员与 Broker',
      title: '第 2 步：勾选入组成员，选定一台 Broker（MQTT 中继）',
      tone: step2Ok ? 'ok' : 'warn',
      badge: brokerCount ? ('可用 Broker ' + brokerCount + ' 台（' + runningBrokerCount + ' 台在跑）') : '待准备 Broker 主机',
      summary: '在「可组网的工程」表点「组网」进入向导第 1 步：勾选要进组的站点（至少 2 个），并选一台装有 Mosquitto 的服务器作为 Broker。',
      points: [
        'Broker 只负责轻量级的 MQTT 广播通知和对账清单（不存模型库大文件），一台 Broker 可同时服务多个协同组。',
        '组标识（group_id）默认取工程代号小写（如 ams、scb），面板会自动在 Broker 上创建账号 collab-<group_id>。',
        '如果成员和 Broker 不在同一台机器，请复制向导右侧给出的防火墙命令，在 Broker 服务器上放行 1883 入站端口。'
      ],
      exampleTitle: '控制面（MQTT）与数据面（HTTP）分工',
      exampleRows: [
        ['Broker 控制面', '默认端口 1883，星形拓扑，只发「某库出了新会话」的签名通知'],
        ['CBA 数据面', '接收方收到通知后，直接通过 HTTP Range 从发布方后端拉取 .cba 增量包'],
        ['防火墙放行', 'Broker 机器放行 1883；发布方机器放行各自的后端 HTTP 端口']
      ],
      act: firstReadyKey ? 'guide-start-wizard' : '',
      actLabel: firstReadyKey ? ('立即为工程 ' + firstReadyCode + ' 开启组网向导 →') : '',
      targetKey: firstReadyKey
    },
    {
      index: 2,
      shortTitle: '划分自有库与地址',
      title: '第 3 步：按「单写多读、互不重叠」划分各站自有库',
      tone: 'ok',
      badge: '核心规则：自有库两两不重叠',
      summary: '在向导第 2 步为每个成员填写代号（location）、连接地址，并勾选归该站点写入的「自有库（location_dbs）」。',
      points: [
        '【自有库（location_dbs）】：只勾选在本站用 E3D 打开修改的设计库！没勾的库会自动作为外库副本从对端同步，并在本站设为只读属性防误改。',
        '【严禁重叠】：同一个库号只能由一个成员勾选。若两台都勾了同一个库，卡片会立刻标红提示，去掉一边即可。',
        '【只收不发站】：如果某台站点只用来汇总审阅或出图、不在本地改模型，自有库一个都不勾即可（显示为「只收不发」）。',
        '【地址填写】：跟 Broker 同机填 127.0.0.1，跨机填 Broker 服务器 IP；对外地址填对端能访问本站的 http://本站IP:后端端口。'
      ],
      exampleTitle: '典型三站点分库示例（工程 SCB）',
      exampleRows: [
        ['乙机房 · 主设站 (yi-scb)', '勾选自有库 6000、6001（本站可写，自动向全组广播增量）'],
        ['丁机房 · 分包站 (ding-scb)', '勾选自有库 7000（本站可写 7000，同时自动接收 6000、6001）'],
        ['丁机房 · 校对站 (ding-check)', '不勾任何自有库（只收不发，自动同步 6000、6001、7000 全套副本）']
      ],
      act: firstReadyKey ? 'guide-start-wizard' : '',
      actLabel: firstReadyKey ? ('去向导体验实时分库校验与拓扑预览 →') : '',
      targetKey: firstReadyKey
    },
    {
      index: 3,
      shortTitle: '预检与一键激活',
      title: '第 4 步：浏览器内存生成密钥，只读预检后一键下发激活',
      tone: 'ok',
      badge: '全自动编排 · 密钥不落浏览器存储',
      summary: '前置校验全绿后点「下一步：预检」，面板自动生成密钥并逐台做只读预检，通过后点「下发并激活」即可一键跑完全流程。',
      points: [
        '自动生成两把密钥：64 位共享密钥（用于 .cba 下载链接签名与消息防伪）+ 48 位 Broker 口令，仅保存在当前页面内存中。',
        '逐台预检：检查 Broker 端口是否就绪，并向每个成员发送 check_only=true 试写配置，确认工程代号与目录无误。',
        '下发流水线：自动依次完成「写 Broker 账号 → 启动 Broker → 并发写成员配置与组定义 → 探测 Broker → 激活中继 → 等待全组收敛」。',
        '单台容错重试：若某台成员因防火墙未通在「探测中继」停下，放行端口后直接点该行「重试这一台」，无需重跑其他已激活成员。'
      ],
      exampleTitle: '下发四步流水线顺序',
      exampleRows: [
        ['① Broker 准备', 'PUT /v1/broker/accounts → POST /v1/broker/start'],
        ['② 成员四步并发', '下发成员配置 → 写入组定义 → 探测中继 → 激活'],
        ['③ 自动等待收敛', '每 5 秒检查一次，直至所有成员发布/订阅双连上且对端数齐备']
      ],
      act: '',
      actLabel: '',
      targetKey: ''
    },
    {
      index: 4,
      shortTitle: '看拓扑实况与排障',
      title: '第 5 步：在拓扑视图实时观看同步进度与增量联动',
      tone: groupCount ? 'ok' : 'info',
      badge: groupCount ? ('已有 ' + groupCount + ' 个协同组可看实况') : '建组后即可开启每 2 秒实况',
      summary: '建组完成后点「查看」进入组状态页，切到「拓扑」视图，即可每 2 秒动态观看全网同步实况。',
      points: [
        '当工程师在 E3D 中执行 SAVEWORK 保存新会话后，5 秒内即可在拓扑连线上看到：紫色广播飞点 → 蓝色虚线流动与下载百分比 → 绿色已落盘。',
        '右栏「正在同步」实时展示库号、会话区间（如 193 → 194）、CBA 大小、元素变更数（+新增 / -删除 / ~修改）及五段进度条。',
        '落盘后自动触发对端后端的 data_batch 增量更新，节点底部活动行直接显示「增量 · 收到 7998 运行中/已完成」并支持一键跳转。',
        '日常排障：若某条连线因断网变红（死信），直接点击该连线即可在下方详情条点「重试死信」或「让对端推送」。'
      ],
      exampleTitle: '拓扑连线颜色与含义速查',
      exampleRows: [
        ['紫色实线 + 飞点', '发布方刚提交新会话，正在经 Broker 向各订阅方广播通知'],
        ['蓝色流动虚线 + %', '接收方正在从发布方直接下载 .cba 归档并按块校验落盘'],
        ['绿色实线 / 红色虚线', '绿色 = 刚落盘完成（保留 10 秒）；红色虚线 = 死信或失败（点连线可重试）']
      ],
      act: firstGroupKey ? 'guide-open-topo' : '',
      actLabel: firstGroupKey ? ('打开协同组 ' + firstGroupId + ' 的拓扑实况 →') : '',
      targetKey: firstGroupKey
    }
  ];

  let idx = Number(activeStep);
  if (!Number.isInteger(idx) || idx < 0 || idx >= steps.length) idx = 0;

  return {
    activeStep: idx,
    serverCount: serverCount,
    readyProjectCount: readyProjectCount,
    groupCount: groupCount,
    brokerCount: brokerCount,
    firstReadyKey: firstReadyKey,
    firstGroupKey: firstGroupKey,
    steps: steps,
    current: steps[idx]
  };
}

// 渲染入口页可切换的 5 步组网教学向导卡片
function collabGuideCardHtml(fleet, projects) {
  const model = collabGuideModel(fleet, projects, collabGuideStep);
  const autoOpen = model.groupCount === 0;
  const isOpen = collabGuideOpen == null ? autoOpen : !!collabGuideOpen;
  if (!isOpen) return '';
  const cur = model.current;
  const navTabs = model.steps.map(s => {
    const isCur = s.index === model.activeStep;
    const dot = s.tone === 'ok' ? '✓ ' : (s.tone === 'warn' ? '• ' : '');
    if (isCur) {
      return '<button type="button" class="ct-guide-tab ct-guide-tab-on" data-collab-act="guide-step" data-step="' + s.index + '">'
        + '<span class="ct-guide-num">' + (s.index + 1) + '</span>' + esc( dot + s.shortTitle) + '</button>';
    }
    return '<button type="button" class="ct-guide-tab" data-collab-act="guide-step" data-step="' + s.index + '">'
      + '<span class="ct-guide-num">' + (s.index + 1) + '</span>' + esc(dot + s.shortTitle) + '</button>';
  }).join('');
  const bulletHtml = cur.points.map(pt => '<li>' + esc(pt) + '</li>').join('');
  const exRowsHtml = cur.exampleRows.map(r => '<div class="ct-define-row"><span><b>' + esc(r[0]) + '</b></span><span>' + esc(r[1]) + '</span></div>').join('');
  const prevBtn = model.activeStep > 0
    ? '<button type="button" class="btn-sm" data-collab-act="guide-prev">← 上一步</button>'
    : '';
  const nextBtn = model.activeStep < model.steps.length - 1
    ? '<button type="button" class="btn-sm" data-collab-act="guide-next">下一步：' + esc(model.steps[model.activeStep + 1].shortTitle) + ' →</button>'
    : '';
  const actBtn = cur.act
    ? '<button type="button" class="primary btn-sm" data-collab-act="' + esc(cur.act) + '" data-collab-project="' + esc(cur.targetKey) + '">' + esc(cur.actLabel) + '</button>'
    : '';
  const badgeTone = cur.tone === 'ok' ? 'ok' : (cur.tone === 'warn' ? 'warn' : 'off');
  return '<section class="ct-card ct-guide-card" data-collab-guide>'
    + '<div class="ct-card-head"><div class="ct-top-left"><h3 class="ct-card-title">快速组网教学向导（5 步上手异地协同）</h3>'
    + collabPill(badgeTone, cur.badge) + '</div>'
    + '<button type="button" class="btn-sm" data-collab-act="toggle-guide">收起教程</button></div>'
    + '<div class="ct-guide-tabs">' + navTabs + '</div>'
    + '<div class="ct-guide-body"><div class="ct-guide-left">'
    + '<div class="ct-guide-title">' + esc(cur.title) + '</div>'
    + '<p class="card-note">' + esc(cur.summary) + '</p>'
    + '<ul class="ct-guide-points">' + bulletHtml + '</ul>'
    + '<div class="ct-guide-foot">' + prevBtn + nextBtn + actBtn + '</div>'
    + '</div><div class="ct-guide-right"><div class="ct-card-head"><h3 class="ct-card-title">' + esc(cur.exampleTitle) + '</h3></div>'
    + exRowsHtml + '</div></div></section>';
}

// 在 4 步组网向导的每一步顶部提供当前步骤的简明实操填写提示
function collabStepTipHtml(stage) {
  let title = '';
  let body = '';
  let stepIdx = 0;
  if (stage === 'members' || stage === 'broker') {
    stepIdx = 1;
    title = '第 1 步怎么选：';
    body = '在左表勾选至少 2 个后端「在跑」的同工程站点；在右栏选一台已安装中继程序的服务器作为 Broker（若跨机器通信，请复制右侧防火墙命令在 Broker 服务器上放行端口）。';
  } else if (stage === 'assign' || stage === 'check') {
    stepIdx = 2;
    title = '第 2 步怎么填：';
    body = '【自有库】只勾选由该站点本地用 E3D 修改保存的设计库（两台站点严禁勾同一个库；只收不发的校对站一个都不勾）。【连接中继的主机】与 Broker 同机填 127.0.0.1，异机填 Broker IP。【对外地址】填其他站点能访问到该站后端的 http://IP:后端端口。';
  } else if (stage === 'precheck') {
    stepIdx = 3;
    title = '第 3 步做什么：';
    body = '面板已在当前浏览器内存中自动生成共享密钥与 Broker 口令，并向各台发起了只读试写预检。确认「逐台预检」全部通过后，点右上角「下发并激活」。';
  } else if (stage === 'progress') {
    stepIdx = 3;
    title = '第 4 步说明：';
    body = '正在按顺序自动配置 Broker 并激活各成员中继。若某个成员因网络/防火墙超时失败，排障后直接点该行的「重试这一台」，已成功的成员不会重复执行。';
  } else {
    return '';
  }
  return '<div class="collab-banner ct-step-tip"><div><b>' + esc(title) + '</b>' + esc(body) + '</div>'
    + '<button type="button" class="btn-link" data-collab-act="open-guide-step" data-step="' + stepIdx + '">看完整图文教程 →</button></div>';
}

