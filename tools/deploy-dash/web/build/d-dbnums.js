let dbnumsErr = '';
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
function renderDbnums() {
  const body = byId('dbnums-body');
  if (dbnumsErr && !dbnumsList.length) {
    body.innerHTML = `<tr><td colspan="6" class="empty-cell bad">读不到设计库列表：${esc(dbnumsErr)}</td></tr>`;
    syncDbnumSel();
    return;
  }
  const q = (byId('dbnum-filter').value || '').trim().toLowerCase();
  const rows = dbnumsList.filter(d => !q || String(d.dbnum).includes(q) || String(d.name || '').toLowerCase().includes(q));
  body.innerHTML = rows.map(d => {
    const on = selectedDbnums.has(d.dbnum);
    const model = d.initialized ? `已生成 · ${esc(d.pieces || 0)} 构件` : '<span class="cell-muted">未生成</span>';
    return `<tr class="pick${on ? ' selected' : ''}" data-db="${esc(d.dbnum)}">`
      + `<td class="col-check"><input type="checkbox"${on ? ' checked' : ''} aria-label="选中库 ${esc(d.dbnum)}"></td>`
      + `<td class="cell-mono">${esc(d.dbnum)}</td><td>${esc(d.db_type || d.kind || '—')}</td><td>${esc(d.name || '—')}</td>`
      + `<td class="num">${d.file_size != null ? esc(fmtFileSize(d.file_size)) : '—'}</td><td>${model}</td></tr>`;
  }).join('') || `<tr><td colspan="6" class="empty-cell">${dbnumsList.length ? '没有符合的库' : '这个工程里没有设计库'}</td></tr>`;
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
    cntEl.textContent = n > 200 ? `已选 ${n} 个库（单次上限 200）` : (n ? `已选 ${n} 个库` : '');
    cntEl.className = 'card-note' + (n > 200 ? ' field-msg err' : '');
  }
  setOff('btn-dbnums-run', n === 0 || n > 200 || !!gate, n === 0 ? '先勾选至少一个库' : (n > 200 ? '单次最多 200 个库，请取消多余勾选' : gate));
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
async function triggerDbnums() {
  const arr = [...selectedDbnums];
  if (arr.length < 1) {
    toast('请先勾选至少 1 个设计库', 'bad');
    return;
  }
  if (arr.length > 200) {
    toast(`单次最多生成 200 个库的模型（当前已选 ${arr.length} 个），请取消部分勾选后再试`, 'bad');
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
