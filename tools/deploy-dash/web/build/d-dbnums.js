let dbnumsErr = '';
const dbnumsSort = { key: 'dbnum', desc: false };
function dbnumModelRank(d) {
  return d && d.initialized ? (Number(d.pieces) || 0) : -1;
}
function compareDbnums(a, b, key, desc) {
  let c = 0;
  if (key === 'type') {
    c = String(a.db_type || a.kind || '').toLowerCase().localeCompare(String(b.db_type || b.kind || '').toLowerCase());
  } else if (key === 'name') {
    c = String(a.name || '').toLowerCase().localeCompare(String(b.name || '').toLowerCase());
  } else if (key === 'size') {
    const sa = a.file_size != null ? Number(a.file_size) : -1;
    const sb = b.file_size != null ? Number(b.file_size) : -1;
    c = sa - sb;
  } else if (key === 'model') {
    c = dbnumModelRank(a) - dbnumModelRank(b);
  } else {
    c = (Number(a.dbnum) || 0) - (Number(b.dbnum) || 0);
  }
  if (c !== 0) return desc ? -c : c;
  return (Number(a.dbnum) || 0) - (Number(b.dbnum) || 0);
}
function sortDbnums(key) {
  if (dbnumsSort.key === key) {
    dbnumsSort.desc = !dbnumsSort.desc;
  } else {
    dbnumsSort.key = key;
    dbnumsSort.desc = false;
  }
  renderDbnums();
}
function syncDbnumsSortHead() {
  const head = byId('dbnums-head');
  if (!head) return;
  for (const btn of head.querySelectorAll('.th-sort')) {
    const on = btn.dataset.sort === dbnumsSort.key;
    btn.classList.toggle('active', on);
    if (on) btn.setAttribute('data-dir', dbnumsSort.desc ? 'desc' : 'asc');
    else btn.removeAttribute('data-dir');
    if (btn.parentNode) btn.parentNode.setAttribute('aria-sort', !on ? 'none' : dbnumsSort.desc ? 'descending' : 'ascending');
  }
}
async function loadDbnums() {
  const base = activeBase, ep = switchEpoch;
  if (!dbnumsList.length) byId('dbnums-body').innerHTML = '<tr><td colspan="6" class="empty-cell">正在读取…</td></tr>';
  try {
    const res = await api('/v1/dbnums', {}, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    dbnumsList = res.dbnums || [];
    dbnumsErr = '';
    const have = new Set(dbnumsList.map(d => d.dbnum));
    for (const n of [...selectedDbnums]) if (!have.has(n)) selectedDbnums.delete(n);
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    if (e && e.status === 401) return;
    dbnumsErr = errWhy(e);
  }
  renderDbnums();
}
function isDesignDb(d) {
  const t = String((d && (d.db_type || d.kind)) || '').trim().toUpperCase();
  return !t || t === 'DESI' || t === 'ISOD';
}
function renderDbnums() {
  const body = byId('dbnums-body');
  if (dbnumsErr && !dbnumsList.length) {
    body.innerHTML = `<tr><td colspan="6" class="empty-cell bad">读不到设计库列表：${esc(dbnumsErr)}</td></tr>`;
    syncDbnumSel();
    return;
  }
  const q = (byId('dbnum-filter').value || '').trim().toLowerCase();
  const design = dbnumsList.filter(isDesignDb);
  const rows = design
    .filter(d => !q || String(d.dbnum).includes(q) || String(d.name || '').toLowerCase().includes(q))
    .slice()
    .sort((a, b) => compareDbnums(a, b, dbnumsSort.key, dbnumsSort.desc));
  syncDbnumsSortHead();
  body.innerHTML = rows.map(d => {
    const on = selectedDbnums.has(d.dbnum);
    const model = d.initialized ? `已生成 · ${esc(d.pieces || 0)} 构件` : '<span class="cell-muted">未生成</span>';
    return `<tr class="pick${on ? ' selected' : ''}" data-db="${esc(d.dbnum)}">`
      + `<td class="col-check"><input type="checkbox"${on ? ' checked' : ''} aria-label="选中库 ${esc(d.dbnum)}"></td>`
      + `<td class="cell-mono">${esc(d.dbnum)}</td><td>${esc(d.db_type || d.kind || '—')}</td><td>${esc(d.name || '—')}</td>`
      + `<td class="num">${d.file_size != null ? esc(fmtFileSize(d.file_size)) : '—'}</td><td>${model}</td></tr>`;
  }).join('') || `<tr><td colspan="6" class="empty-cell">${design.length ? '没有符合的库' : '这个工程里没有设计库'}</td></tr>`;
  syncDbnumSel();
}
function dbnumRows() { return [...byId('dbnums-body').querySelectorAll('tr.pick')]; }
function markDbRow(tr, on) {
  tr.classList.toggle('selected', on);
  const cb = tr.querySelector('input');
  if (cb) cb.checked = on;
}
function toggleDb(key, on) {
  const d = dbnumsList.find(x => String(x.dbnum) === String(key));
  if (!d) return;
  if (on === undefined) on = !selectedDbnums.has(d.dbnum);
  if (on) selectedDbnums.add(d.dbnum); else selectedDbnums.delete(d.dbnum);
  const tr = dbnumRows().find(r => r.dataset.db === String(key));
  if (tr) markDbRow(tr, on);
  syncDbnumSel();
}
function toggleAllDbnums(on) {
  for (const tr of dbnumRows()) {
    const d = dbnumsList.find(x => String(x.dbnum) === tr.dataset.db);
    if (!d) continue;
    if (on) selectedDbnums.add(d.dbnum); else selectedDbnums.delete(d.dbnum);
    markDbRow(tr, on);
  }
  syncDbnumSel();
}
function roomGateText() {
  const b = lastStatus && lastStatus.backend;
  const status = (b && b.room_status) || '';
  const allow = !!(byId('room-allow-degraded') && byId('room-allow-degraded').checked);
  if (roomBusy(b)) return '房间参照模型正在初始化中，请等待完成后再生成模型';
  if (status === 'blocked') return '房间参照模型初始化未通过，请先执行「重新初始化房间模型」';
  if (status === 'degraded' && !allow) return '房间参照模型存在缺口，请先重新初始化房间模型或勾选确认忽略缺口继续';
  return '';
}
function syncDbnumSel() {
  const n = selectedDbnums.size;
  const b = lastStatus && lastStatus.backend;
  const status = (b && b.room_status) || '';
  // 在忙（含一趟重新初始化还没收尾）时只说「正在初始化」：不标红、也不给「忽略缺口」的勾
  const busy = roomBusy(b);
  const degraded = status === 'degraded' && !busy;
  const hard = busy || status === 'blocked';
  const gate = roomGateText();
  setHidden('dbnum-room-gate', !(hard || degraded));
  const gateEl = byId('dbnum-room-gate');
  gateEl.classList.toggle('bad', status === 'blocked' && !busy);
  gateEl.classList.toggle('warn', degraded);
  setText('dbnum-room-gate-text', gate || (degraded ? '房间参照模型存在缺口。勾选确认后可以继续生成。' : ''));
  setHidden('room-allow-wrap', !degraded);
  setText('dbnum-room-note', status === 'disabled' ? '本站点没有启用房间计算，生成模型时不算房间关系。' : '生成模型时会自动计算房间关系。');
  // 一趟重新初始化正在做：再点后端也不收，按钮先收起来（房间卡片上那个同样置灰）
  setHidden('btn-dbnum-rebuild', !!(b && b.room_reinit && b.room_reinit.state === 'running'));
  const cntEl = byId('dbnum-sel-count');
  if (cntEl) {
    cntEl.textContent = n > 2000 ? `已选 ${n} 个库（单次上限 2000）` : (n ? `已选 ${n} 个库` : '');
    cntEl.className = 'card-note' + (n > 2000 ? ' field-msg err' : '');
  }
  setOff('btn-dbnums-run', n === 0 || n > 2000 || !!gate, n === 0 ? '先勾选至少一个库' : (n > 2000 ? '单次最多 2000 个库，请取消多余勾选' : gate));
  const initAllBtn = byId('btn-dbnums-init-all');
  if (initAllBtn) {
    const list = (typeof dbnumsList !== 'undefined' && Array.isArray(dbnumsList) ? dbnumsList : []).filter(isDesignDb);
    const targets = list.filter(d => !d.initialized);
    const total = list.length;
    initAllBtn.textContent = targets.length ? `一键初始化全部 (${targets.length})…` : '一键初始化全部…';
    const why = !total
      ? '暂无可初始化的设计库'
      : !targets.length
        ? '全部设计库均已初始化'
        : targets.length > 2000
          ? '单次最多 2000 个库，请分批勾选初始化'
          : gate;
    setOff('btn-dbnums-init-all', !targets.length || targets.length > 2000 || !!gate, why || '无需勾选，将全部未初始化的设计库排入初始化队列');
  }
  const rows = dbnumRows();
  const sel = rows.filter(r => r.classList.contains('selected')).length;
  const all = byId('dbnum-all');
  all.checked = rows.length > 0 && sel === rows.length;
  all.indeterminate = sel > 0 && sel < rows.length;
  all.disabled = rows.length === 0;
}
// 房间门禁跟着状态走：停在这一页等初始化做完时，提示要自己消失、「生成」按钮要自己恢复。
// 每次拿到状态都会调，只有房间这几样变了才动页面。
function syncRoomGate() {
  const b = lastStatus && lastStatus.backend;
  const key = [(b && b.room_status) || '', roomBusy(b), (b && b.room_reinit && b.room_reinit.state) || ''].join('|');
  if (syncRoomGate.key === key) return;
  syncRoomGate.key = key;
  syncDbnumSel();
}
function uninitializedDbnums() {
  return dbnumsList.filter(d => isDesignDb(d) && !d.initialized).map(d => d.dbnum).sort((a, b) => a - b);
}
async function triggerInitAllDbnums() {
  const design = dbnumsList.filter(isDesignDb);
  const arr = uninitializedDbnums();
  if (!design.length) {
    toast('当前没有可初始化的设计库', 'bad');
    return;
  }
  if (!arr.length) {
    toast('全部设计库均已初始化，无需重复入队', 'ok');
    return;
  }
  if (arr.length > 2000) {
    toast(`单次最多初始化 2000 个库（当前待初始化 ${arr.length} 个），请分批勾选`, 'bad');
    return;
  }
  const gate = roomGateText();
  if (gate) { toast(gate, gate.indexOf('未通过') >= 0 ? 'bad' : 'warn'); return; }
  const b = lastStatus && lastStatus.backend;
  const degraded = b && b.room_status === 'degraded';
  const allow = !!(byId('room-allow-degraded') && byId('room-allow-degraded').checked);
  const doneCount = design.length - arr.length;
  const skipNote = doneCount > 0 ? `（已跳过 ${doneCount} 个已生成的库）` : '';
  const ok = await askConfirm({
    title: `一键初始化全部 ${arr.length} 个设计库？`,
    body: `将以下全部未初始化设计库排入初始化队列${skipNote}：\n库号：` + arr.slice(0, 40).join('、') + (arr.length > 40 ? ` 等 ${arr.length} 个` : '') + '\n生成模型时会自动计算房间关系。',
    okLabel: '全部入队初始化'
  });
  if (!ok) return;
  const args = { dbnums: arr };
  if (degraded && allow) args.allow_degraded_rooms = true;
  const res = await runJob('init', args, true);
  if (res) switchView('queue');
}
async function triggerDbnums() {
  const arr = [...selectedDbnums];
  if (arr.length < 1) {
    toast('请先勾选至少 1 个设计库', 'bad');
    return;
  }
  if (arr.length > 2000) {
    toast(`单次最多生成 2000 个库的模型（当前已选 ${arr.length} 个），请取消部分勾选后再试`, 'bad');
    return;
  }
  const gate = roomGateText();
  if (gate) { toast(gate, gate.indexOf('未通过') >= 0 ? 'bad' : 'warn'); return; }
  const b = lastStatus && lastStatus.backend;
  const degraded = b && b.room_status === 'degraded';
  const allow = !!(byId('room-allow-degraded') && byId('room-allow-degraded').checked);
  const shown = arr.slice().sort((a, b) => a - b);
  const ok = await askConfirm({
    title: `生成 ${arr.length} 个库的模型？`,
    body: '库号：' + shown.slice(0, 40).join('、') + (shown.length > 40 ? ` 等 ${shown.length} 个` : '') + '\n生成模型时会自动计算房间关系。',
    okLabel: '开始生成'
  });
  if (!ok) return;
  const args = { dbnums: arr };
  if (degraded && allow) args.allow_degraded_rooms = true;
  const res = await runJob('init', args, true);
  if (res) switchView('overview');
}
