// =========================================================================
// 「房间」页（Spec 038）：房间清单按需读（GET /v1/rooms），只读，不进状态轮询。
// 前一半是纯函数，后一半是页面状态、取数和渲染。tests/web-unit.js 把整份文件载进去测，所以顶层不碰页面。
// =========================================================================
const ROOMS_LIB_UNKNOWN = '?';
const ROOMS_STATES = ['ok', 'backend_down', 'initializing', 'blocked', 'unsupported', 'disabled', 'backend_too_old', 'not_provided', 'error'];
const ROOMS_COUNTS = ['ready', 'unknown', 'failed', 'unsupported'];
const ROOMS_SORT_FIELD = { lib: 'dbnum', panels: 'panel_count', members: 'member_count' };
const ROOMS_COUNTS_OFF = '这个版本的后端不提供构件数';
// 比较器只建这一对、反复用（plan.md D7）。
const roomsNumOrder = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' });
const roomsTextOrder = new Intl.Collator();

// 与两个前端的房间树同一排法：房间号自然序（R2 < R10，不分大小写）→ 名称 → 编号。
function roomsCompare(a, b) {
  return roomsNumOrder.compare(a.room_num, b.room_num) || roomsTextOrder.compare(a.name, b.name) || roomsTextOrder.compare(a.refno, b.refno);
}
// 非负整数照收，其余（null、缺、小数、负数、不是数）一律当读不出。
function roomsInt(v) {
  return Number.isInteger(v) && v >= 0 ? v : null;
}
// 收到清单时过一遍：字段规整好（名称没有是空串；库号、面板数、构件数读不出是 null，不拿 0 顶），
// 备好搜索用的小写文本，再按自然序排一次、把名次记在行上。行的次序不动，还是后端给的次序。
function roomsRows(list) {
  const rows = (Array.isArray(list) ? list : []).map(r => {
    const row = {
      refno: String(r.refno == null ? '' : r.refno),
      room_num: String(r.room_num == null ? '' : r.room_num),
      name: String(r.name == null ? '' : r.name),
      dbnum: roomsInt(r.dbnum),
      panel_count: roomsInt(r.panel_count),
      member_count: roomsInt(r.member_count),
      rank: 0,
      keys: []
    };
    row.keys = [row.room_num, row.name, row.refno, row.dbnum == null ? '' : String(row.dbnum)].map(s => s.toLowerCase());
    return row;
  });
  rows.slice().sort(roomsCompare).forEach((row, i) => { row.rank = i; });
  return rows;
}
// 搜索词：去掉两头空白、转小写。
function roomsTerm(text) {
  return String(text == null ? '' : text).trim().toLowerCase();
}
// 房间号 / 名称 / 编号 / 库号里有一个含这个词就算中，不分大小写；空词全中。
function roomsMatch(row, term) {
  return !term || row.keys.some(k => k.includes(term));
}
// 按库筛用的键：库号，读不出库号的归「未知」一项。
function roomsLibKey(row) {
  return row.dbnum == null ? ROOMS_LIB_UNKNOWN : String(row.dbnum);
}
// 三样条件叠加：搜索词、按库（libs 是选中的键，空的就是不筛）、只看无构件（构件数恰好是 0；读不出的不算）。
function roomsFilter(rows, cond) {
  const term = roomsTerm(cond.term);
  const libs = cond.libs && cond.libs.size ? cond.libs : null;
  const onlyEmpty = !!cond.onlyEmpty;
  return rows.filter(r => roomsMatch(r, term) && (!libs || libs.has(roomsLibKey(r))) && (!onlyEmpty || r.member_count === 0));
}
// 四种排法：num 房间号（自然序名次）、lib 所在库、panels 面板数、members 构件数。后三种按数值排，
// 读不出的值不论正反都排在最后，相等的按自然序名次（恒为正向）。返回新数组。
function roomsSort(rows, key, desc) {
  const out = rows.slice();
  const f = ROOMS_SORT_FIELD[key];
  if (!f) {
    out.sort((a, b) => (desc ? b.rank - a.rank : a.rank - b.rank));
    return out;
  }
  out.sort((a, b) => {
    const x = a[f], y = b[f];
    if (x == null || y == null) return x == null && y == null ? a.rank - b.rank : x == null ? 1 : -1;
    return x === y ? a.rank - b.rank : desc ? y - x : x - y;
  });
  return out;
}
// 摘要里的四个数：共 n 间、有构件 has 间、无构件 none 间、构件数读不出 unknown 间。
function roomsSummary(rows) {
  let has = 0, none = 0, unknown = 0;
  for (const r of rows) {
    if (r.member_count == null) unknown++;
    else if (r.member_count > 0) has++;
    else none++;
  }
  return { n: rows.length, has, none, unknown };
}
// 「共 215 间 · 有构件 173 间 · 无构件 42 间 · 读取于 10:15:42」；有读不出的再加「构件数未知 U 间」。
// 一间的构件数都读不出时不写「有构件 0 间 · 无构件 0 间」——那等于把读不出说成 0。
function roomsSummaryText(sum, clock) {
  const parts = [`共 ${sum.n} 间`];
  if (sum.has + sum.none > 0) parts.push(`有构件 ${sum.has} 间`, `无构件 ${sum.none} 间`);
  if (sum.unknown > 0) parts.push(`构件数未知 ${sum.unknown} 间`);
  if (clock) parts.push(`读取于 ${clock}`);
  return parts.join(' · ');
}
// 按库筛的选项：清单里实际出现的库，去重、库号升序，读不出库号的归「未知」一项、放最后。每项带间数。
function roomsLibOptions(rows) {
  const count = new Map();
  for (const r of rows) {
    const k = roomsLibKey(r);
    count.set(k, (count.get(k) || 0) + 1);
  }
  const keys = [...count.keys()].filter(k => k !== ROOMS_LIB_UNKNOWN).sort((a, b) => Number(a) - Number(b));
  if (count.has(ROOMS_LIB_UNKNOWN)) keys.push(ROOMS_LIB_UNKNOWN);
  return keys.map(k => ({ key: k, label: k === ROOMS_LIB_UNKNOWN ? '未知' : k, n: count.get(k) }));
}
// 构件数一格：后端不给构件数写「—」；这一间读不出写「未知」；否则写数（0 就是 0）。
function roomsCountCell(row, counts) {
  if (counts === 'unsupported') return '—';
  return row.member_count == null ? '未知' : String(row.member_count);
}
// 把 /v1/rooms 的答复规整成页面用的样子。不认识的 state 记成 other（按「读不到房间清单：原因」处理），
// 不认识的 counts 当 unknown；owed 是还欠着重算的库号，null 是「不知道」（不是「没有」）；
// at 是面板服务拿到这份结果的时刻（毫秒），答复里没有就用网页收到答复的时刻 gotAt。
function roomsNorm(res, gotAt) {
  res = res || {};
  const state = ROOMS_STATES.includes(res.state) ? res.state : 'other';
  const ok = state === 'ok';
  const at = Date.parse(res.at || '');
  return {
    state,
    reason: String(res.reason || ''),
    generation: ok ? String(res.generation || '') : '',
    counts: ok && ROOMS_COUNTS.includes(res.counts) ? res.counts : 'unknown',
    countsReason: ok ? String(res.counts_reason || '') : '',
    owed: ok && Array.isArray(res.owed_dbnums) ? res.owed_dbnums.slice().sort((a, b) => a - b) : null,
    rows: ok ? roomsRows(res.rooms) : [],
    at: isNaN(at) ? gotAt : at
  };
}
// 读回来的不是一份清单时，手里那份旧清单留不留：读取出错（fetch 是请求没成，other 是不认识的结果）、
// 后端没有运行、初始化中——留着，页面上写明是什么时候读的；未通过、不支持、没启用、版本太旧、
// 数据来源不提供——那时已经没有有效的房间模型，只写原因。
function roomsKeepOld(state) {
  return state === 'error' || state === 'fetch' || state === 'other' || state === 'backend_down' || state === 'initializing';
}
// 手里的清单是不是过期了：清单的代号和状态里的代号都有、又不一样。有一个是空的就当不知道，不算过期。
function roomsStale(listGen, statusGen) {
  return !!listGen && !!statusGen && listGen !== statusGen;
}
// 当前状态里和这一页有关的几样：known 有没有状态；up 后端在不在跑（和面板服务同一个判据：有进程，或检查通过）；
// busy 房间在不在忙；reinit 是不是一趟重新初始化（含后端重启后的补齐）在跑；gen 房间模型的代号，没报是空串；
// room 后端报的房间状态，没报是空串（刚起来、健康信息还没到时没有）；owed 还有几个库的房间归属欠着重算。
function roomsLive(st) {
  if (!st) return { known: false, up: false, busy: false, reinit: false, gen: '', room: '', owed: 0 };
  const b = st.backend || null;
  const r = b && b.room_reinit;
  return {
    known: true,
    up: (st.services || []).some(s => s.name === 'backend' && (s.pid > 0 || s.state === 'ok')),
    busy: roomBusy(b),
    reinit: !!r && (r.state === 'running' || roomReinitCompleting(r)),
    gen: (b && b.room_generation) || '',
    room: (b && b.room_status) || '',
    owed: (b && b.room_owed_dbnums) || 0
  };
}
// 上一次的答复是不是一句「现在读不到」（后端没有运行 / 初始化中）：这种话会被更新的状态推翻。
function roomsLagging(last) {
  return !!last && (last.state === 'backend_down' || last.state === 'initializing');
}
// 这一页此刻是哪一种情形。先看当前状态（后端没在跑、房间在忙——这两样状态比上一次读取的结果新），
// 再看最近一次读取的结果 last。reason 只在原因确实是说这一种情形时才带上。
function roomsCase(last, live) {
  const state = last ? last.state : '';
  const reason = last ? last.reason : '';
  if (state === 'agent_old') return { kase: 'agent_old', reason: '' };
  if (live.known && !live.up) return { kase: 'down', reason: '' };
  if (live.known && live.busy) return { kase: live.reinit ? 'reinit' : 'init', reason: state === 'initializing' ? reason : '' };
  if (!state) return { kase: 'none', reason: '' };
  if (state === 'backend_down') return { kase: 'down', reason: '' };
  if (state === 'initializing') return { kase: 'init', reason };
  if (state === 'fetch') return { kase: 'error', reason };
  return { kase: state, reason };
}
// 说明区的一条：主句 text、另起一行的 why。两句说的是一回事（一句含着另一句）就只留长的那句。
function roomsLine(tone, text, why) {
  if (why && why.includes(text)) return { tone, text: why, more: [], retry: false };
  return { tone, text, more: why && !text.includes(why) ? [why] : [], retry: false };
}
// 各种情形下说明区的头一条（plan.md 设计 §6 的表）；ok 和 none 没有这一条，返回 null。
function roomsNote(kase, reason) {
  if (kase === 'down') return roomsLine('', '后端没有运行，读不到房间清单', '');
  if (kase === 'reinit') return roomsLine('', '正在重新初始化，完成后自动更新', '');
  if (kase === 'init') return roomsLine('', '房间模型正在初始化，完成后自动更新', reason);
  if (kase === 'blocked') return roomsLine('bad', '房间模型初始化未通过', reason);
  if (kase === 'unsupported') return roomsLine('warn', '这个后端不支持房间计算', reason);
  if (kase === 'disabled') return roomsLine('warn', '这个后端没有启用房间计算', reason);
  if (kase === 'backend_too_old') return roomsLine('', '这个版本的后端不提供房间清单', '');
  if (kase === 'agent_old') return roomsLine('', '那台服务器上的面板服务版本较旧，不提供房间清单', '');
  if (kase === 'not_provided') return roomsLine('', '当前数据来源不提供房间清单', reason);
  if (kase === 'error') return { tone: 'bad', text: reason ? `读取出错：${reason}` : '读取出错', more: [], retry: true };
  if (kase === 'other') return { tone: 'bad', text: reason ? `读不到房间清单：${reason}` : '读不到房间清单', more: [], retry: true };
  return null;
}
// 跟着清单走的几条说明：房间模型有缺口（后端给的那句）、构件数没读出来的原因、哪些库的房间归属还欠着重算。
function roomsListNotes(list) {
  const notes = [];
  if (list.reason) notes.push(roomsLine('warn', '房间模型有缺口', list.reason));
  if (list.counts === 'failed' || list.counts === 'unknown') {
    notes.push(roomsLine('warn', list.countsReason ? `构件数未知：${list.countsReason}` : '这次没有读出构件数', ''));
  }
  if (list.owed && list.owed.length) {
    const shown = list.owed.slice(0, 40).join('、') + (list.owed.length > 40 ? ` 等 ${list.owed.length} 个` : '');
    notes.push(roomsLine('warn', `有 ${list.owed.length} 个库的房间归属还没重算，下面的构件数可能不全`, `库号 ${shown}`));
  } else if (!list.owed && list.counts === 'ready') {
    notes.push(roomsLine('warn', '这次没读出哪些库还欠着重算，构件数是否齐全不确定', ''));
  }
  return notes;
}
// 0 间房时的补充说明：状态里有候选 / 命中 / 合规三个数就写一行，有现行规则再写一行（和房间卡片同一套话）。
function roomsEmptyWhy(st) {
  const b = st && st.backend;
  if (!b || !b.room_funnel) return [];
  const lines = [roomFunnelText(b.room_funnel, b.room_rule)];
  if (b.room_rule) lines.push(roomRuleText(b.room_rule));
  return lines;
}
// 这一页要画成什么样（纯函数）。s 页面状态，term 搜索框里的词，live 当前状态的摘要（roomsLive），
// emptyWhy 0 间房时的补充说明（roomsEmptyWhy）。
function roomsView(s, term, live, emptyWhy) {
  const list = s.list;
  const c = roomsCase(s.last, live);
  const notes = [];
  const head = roomsNote(c.kase, c.reason);
  if (head) {
    // 留着的旧清单：写明是什么时候读的（那份是 0 间时下面没有表，不写这一行，读取时间在摘要里）
    if (list && list.rows.length) head.more.push(`下面是 ${fmtClock(list.at)} 读到的清单`);
    notes.push(head);
  } else if (c.kase === 'none' && s.loading) {
    notes.push(roomsLine('', '正在读取…', ''));
  } else if (c.kase === 'ok' && list && !list.rows.length) {
    notes.push({ tone: '', text: '没有符合规则的房间', more: emptyWhy.slice(), retry: false });
  }
  if (list) notes.push(...roomsListNotes(list));
  const counts = list ? list.counts : '';
  // 后端不给构件数时，「只看无构件的房间」和按构件数排序停用：条件按没勾、排序按房间号处理
  const countsOff = counts === 'unsupported';
  const options = list ? roomsLibOptions(list.rows) : [];
  const have = new Set(options.map(o => o.key));
  const libs = new Set([...s.libs].filter(k => have.has(k)));
  const onlyEmpty = !!list && !countsOff && !!s.onlyEmpty;
  const sort = countsOff && s.sort === 'members' ? 'num' : s.sort;
  const desc = sort === s.sort && !!s.desc;
  const total = list ? list.rows.length : 0;
  const rows = list ? roomsSort(roomsFilter(list.rows, { term, libs, onlyEmpty }), sort, desc) : [];
  const narrowed = !!roomsTerm(term) || libs.size > 0 || onlyEmpty;
  let summary = s.loading ? '正在读取…' : '';
  if (list) summary = roomsSummaryText(roomsSummary(list.rows), fmtClock(list.at)) + (s.loading ? ' · 正在读取…' : '');
  return {
    kase: c.kase,
    notes,
    summary,
    stale: !!list && (c.kase === 'init' || c.kase === 'reinit' || roomsStale(list.generation, live.gen)),
    table: total > 0,
    rows,
    total,
    match: total > 0 && narrowed ? `匹配 ${rows.length} / ${total} 间` : '',
    counts,
    countsOff,
    options,
    libs,
    onlyEmpty,
    sort,
    desc
  };
}

// ---- 页面状态 ----
// 切换服务器时全部清掉（resetRooms），只有排序留着；搜索词在输入框里，也留着。
const roomsSt = {
  list: null,        // 手里的清单：最近一次读成（state = ok）的那份，roomsNorm 规整过
  last: null,        // 最近一次读取的结果 { state, reason }；state 除协议里那几种，另有 fetch（请求没成）、agent_old（面板服务太旧）、other
  loading: false,
  reads: 0,          // 读取的序号：只认最后发出的那一次回来的结果
  libs: new Set(),   // 按库筛选中的键
  onlyEmpty: false,
  sort: 'num',
  desc: false,
  want: false,       // 不在这一页时记下「该重读」，进页时读一份新的
  autoGen: '',       // 已经为状态里的哪个代号自动读过一次（同一个代号只自动读一次，防打转）
  autoSig: '',       // 答复被状态推翻时，已经为哪一份状态（代号 + 房间状态）自动读过一次
  wasBusy: false,    // 之前的状态里房间在忙，还没等到它闲下来
  wasDown: false,    // 之前的状态里后端没在跑，还没等到它起来并报出房间状态
  wasOwed: false     // 之前的状态里有库欠着重算房间归属，还没等到欠账清完
};
// 记下一次读取的结果。读成了就换成新清单（按库筛选中的项只留新清单里还有的）；没读成时旧清单留不留看 roomsKeepOld。
function roomsTake(last, list) {
  roomsSt.last = last;
  if (list) {
    roomsSt.list = list;
    const have = new Set(roomsLibOptions(list.rows).map(o => o.key));
    for (const k of [...roomsSt.libs]) if (!have.has(k)) roomsSt.libs.delete(k);
  } else if (!roomsKeepOld(last.state)) {
    roomsSt.list = null;
    roomsSt.libs.clear();
  }
}
// 该不该自动重读（会改 s 里的记号 wasBusy、wasDown、wasOwed、autoSig、autoGen）。都是状态变了一下才触发，每次变化只读一次：
//   房间由忙转闲（一趟重新初始化或装载做完了）；
//   后端由停转起并报出了房间状态（重启过，手里的东西都是重启前的；装载得快、没看到「在忙」那一段时上一条不会触发）；
//   欠着重算的库由有变无（后台把房间归属补算完了：构件数会变，清单上那句「构件数可能不全」也过时了；补算期间状态不报「在忙」）；
//   上次的答复是「后端没有运行」或「初始化中」，而状态说后端在跑、房间不在忙——那句话被更新的状态推翻了（没看到停、
//   没看到忙的时候靠这一条）；同一份状态（代号 + 房间状态）只为它读一次，两边说法不一致时不会来回读，
//   读到别的答复以后这个记号放下；
//   状态里的代号和手里清单的代号不一样（换代了）——同一个代号只自动读一次，读回来还不一样就停下，
//   等下一次变化或手动刷新。正有一次读取在飞时这一条先不判，等它回来再说。
// 房间在忙、后端没在跑、还没有状态时都不读；后端刚起来、还没报房间状态时也先不读（读了多半还是「没有运行」）；
// 这一页还没读过（也没有在读）时不用读，进页时自然会读。不跟着状态反复读（FR-030）。
function roomsAutoDue(s, live) {
  if (!live.known) return false;
  if (live.busy) {
    s.wasBusy = true;
    s.autoSig = '';
    return false;
  }
  if (!live.up) {
    s.wasDown = true;
    s.autoSig = '';
    return false;
  }
  let due = false;
  if (s.wasBusy) {
    s.wasBusy = false;
    due = true;
  }
  if (s.wasDown && live.room) {
    s.wasDown = false;
    due = true;
  }
  if (live.owed > 0) {
    s.wasOwed = true;
  } else if (s.wasOwed && live.room) {
    s.wasOwed = false;
    due = true;
  }
  if (!roomsLagging(s.last)) {
    s.autoSig = '';
  } else if (live.room) {
    const sig = live.gen + '|' + live.room;
    if (sig !== s.autoSig) {
      s.autoSig = sig;
      due = true;
    }
  }
  const have = s.last && s.last.state === 'ok' && s.list ? s.list.generation : '';
  if (!s.loading && live.gen && live.gen !== have && live.gen !== s.autoGen) due = true;
  if (!s.last && !s.loading) return false;
  if (due && live.gen) s.autoGen = live.gen;
  return due;
}
// 自动重读：该读就读一份新的；当前不在这一页只记标记，进页时再读。返回 true = 发了一次读取。
function roomsAutoRead() {
  if (!roomsAutoDue(roomsSt, roomsLive(lastStatus))) return false;
  if (curView !== 'rooms') {
    roomsSt.want = true;
    return false;
  }
  loadRooms(true);
  return true;
}
// 读一次清单。fresh = 让面板服务重新向后端读（刷新、重试、自动重读），否则它可以直接给一分钟内的那份。
// 除了进页、刷新 / 重试、自动重读，没有别的地方读（FR-030）。
async function loadRooms(fresh) {
  if (typeof loadRoomsRuleConfig === 'function') loadRoomsRuleConfig();
  const base = activeBase, ep = switchEpoch;
  roomsSt.want = false;
  // 面板服务太旧（/v1/info 的能力表里没有 rooms）：不发请求，直接写那句话
  if (agentInfo && Array.isArray(agentInfo.caps) && !agentInfo.caps.includes('rooms')) {
    roomsSt.reads++;
    roomsSt.loading = false;
    roomsTake({ state: 'agent_old', reason: '' }, null);
    renderRooms();
    return;
  }
  const mine = ++roomsSt.reads;
  roomsSt.loading = true;
  renderRooms();
  let res = null, fail = null;
  try {
    res = await api('/v1/rooms' + (fresh ? '?fresh=1' : ''), {}, base);
  } catch (e) {
    fail = e || {};
  }
  // 请求回来之前切了服务器：这是上一台的结果，丢掉。后面又发过一次读取：只认最后那一次。
  if (base !== activeBase || ep !== switchEpoch || mine !== roomsSt.reads) return;
  roomsSt.loading = false;
  let listed = false;
  if (fail && fail.status === 401) {
    // 令牌的事交给现有逻辑（api 里已经弹出输入框）：这一页不改口
  } else if (fail) {
    // 老的面板服务没有这个端点（404）
    roomsTake(fail.status === 404 ? { state: 'agent_old', reason: '' } : { state: 'fetch', reason: errWhy(fail) }, null);
  } else {
    let got = null;
    try { got = roomsNorm(res, Date.now()); } catch (_) { got = null; }
    if (!got) roomsTake({ state: 'error', reason: '面板服务的答复读不懂' }, null);
    else roomsTake({ state: got.state, reason: got.reason }, got.state === 'ok' ? got : null);
    listed = !!got && got.state === 'ok';
  }
  // 读回来的清单和状态里的代号还对不上：自动再读一次（同一个代号只读这一次）
  if (listed && roomsAutoRead()) return;
  renderRooms();
}
// 进这一页：读一次。不在这一页的时候房间模型换过代（或做完了一趟重新初始化）就要一份新的。
function enterRooms() {
  loadRooms(roomsSt.want);
}
// 切换服务器：这一页的状态全部清掉（留着的旧清单、按库筛选、只看无构件、自动重读的记号），搜索词和排序留着。
// 在飞的那次读取回来时对不上服务器，会被丢掉（loadRooms 里比 activeBase / switchEpoch）。
function resetRooms() {
  roomsSt.list = null;
  roomsSt.last = null;
  roomsSt.loading = false;
  roomsSt.libs.clear();
  roomsSt.onlyEmpty = false;
  roomsSt.want = false;
  roomsSt.autoGen = '';
  roomsSt.autoSig = '';
  roomsSt.wasBusy = false;
  roomsSt.wasDown = false;
  roomsSt.wasOwed = false;
  syncRoomsView.key = undefined;
  renderRooms();
}
// 每次拿到状态（或状态没了）都会调，只有和这一页有关的几样变了才动：该自动重读就读，否则把说明重画一遍。
function syncRoomsView() {
  const live = roomsLive(lastStatus);
  const lag = roomsLagging(roomsSt.last) ? roomsSt.last.state : '';
  const key = [live.known, live.up, live.busy, live.reinit, live.gen, live.room, live.owed > 0, lag, roomsEmptyWhy(lastStatus).join('/')].join('|');
  if (syncRoomsView.key === key) return;
  syncRoomsView.key = key;
  if (curView === 'rooms' && live.known && !roomsSt.last && !roomsSt.loading) {
    // 进页那一次没读成、停在那儿了（比如当时还没有令牌）：现在状态通了，补读这一次
    loadRooms(false);
    return;
  }
  if (roomsAutoRead()) return;
  if (curView === 'rooms') renderRooms();
}

// ---- 渲染与操作 ----
function roomsRowHtml(r, counts) {
  const dash = '<span class="cell-muted">—</span>';
  const numCell = r.room_num
    ? (r.refno
      ? `<button type="button" class="link-btn cell-mono" onclick="openPlantUiRoomRow(this)" data-tip="在 plant-ui 房间树中打开">${esc(r.room_num)} ↗</button>`
      : esc(r.room_num))
    : dash;
  return `<tr><td class="cell-mono">${numCell}</td><td>${r.name ? esc(r.name) : dash}</td>`
    + `<td class="cell-mono cell-muted">${esc(r.refno)}</td><td class="cell-mono">${r.dbnum == null ? dash : r.dbnum}</td>`
    + `<td class="num">${r.panel_count == null ? dash : r.panel_count}</td>`
    + `<td class="num${r.member_count == null ? ' cell-muted' : ''}">${roomsCountCell(r, counts)}</td></tr>`;
}
function roomsNoteHtml(n) {
  const retry = n.retry ? ' <button type="button" class="link-btn" onclick="loadRooms(true)">重试</button>' : '';
  const more = n.more.map(line => `<div class="rooms-note-sub">${esc(line)}</div>`).join('');
  return `<div class="rooms-note${n.tone ? ' ' + n.tone : ''}"><div>${esc(n.text)}${retry}</div>${more}</div>`;
}
// 表里的行分批写（plan.md 设计 §6「性能」）：头一批 ROOMS_FIRST 行立刻写进去，其余每批 ROOMS_BATCH 行排在后面补，
// 每补一批都等浏览器把上一批画出来之后再做，打字和滚动不被卡住。上千行一次写进去，浏览器排版要几百毫秒
// （5000 行实测 0.3–0.7 秒）。
// parts 是每一行的 HTML；cond 是这一次的筛选和排序条件（拼成一个字符串）。
//   · 和已经画着的一样就不动（_h 和 setHtml 用的是同一个记号，记的是这张表该有的全部内容，补到一半时也是）；
//   · 补到一半又要画别的，旧的那一轮自己停下；
//   · 条件变了（换了搜索词、筛选、排序）：表滚回顶上，从头看；
//   · 条件没变、只是清单读了新的：留在原来滚到的地方——头一批一直写到眼下看着的那一行，表不会先缩短、把人顶到别处去。
const ROOMS_FIRST = 300;
const ROOMS_BATCH = 400;
let roomsPaintSeq = 0;
let roomsPaintCond = '';
function roomsAfterPaint(fn) {
  requestAnimationFrame(() => setTimeout(fn, 0));
}
// 从表身顶上到窗口底边一共多少行（按眼下这些行的平均高度估）；表里还没有行、或者这一页没显示时是 0。
function roomsRowsInView(body) {
  const n = body.children.length;
  const h = n ? body.offsetHeight / n : 0;
  return h > 0 ? Math.ceil((window.innerHeight - body.getBoundingClientRect().top) / h) + 1 : 0;
}
function roomsPaintBody(parts, cond) {
  const body = byId('rooms-body');
  const all = parts.join('');
  const same = cond === roomsPaintCond;
  roomsPaintCond = cond;
  if (body._h === all) return;
  body._h = all;
  const seq = ++roomsPaintSeq;
  let first = ROOMS_FIRST;
  if (same) first = Math.max(first, roomsRowsInView(body));
  else byId('rooms-table').scrollTop = 0;
  body.innerHTML = parts.length > first ? parts.slice(0, first).join('') : all;
  let at = first;
  const more = () => {
    if (seq !== roomsPaintSeq) return;
    body.insertAdjacentHTML('beforeend', parts.slice(at, at + ROOMS_BATCH).join(''));
    at += ROOMS_BATCH;
    if (at < parts.length) roomsAfterPaint(more);
  };
  if (at < parts.length) roomsAfterPaint(more);
}
function renderRooms() {
  const box = byId('rooms-filter');
  const v = roomsView(roomsSt, box ? box.value : '', roomsLive(lastStatus), roomsEmptyWhy(lastStatus));
  setText('rooms-summary', v.summary);
  setHidden('rooms-stale', !v.stale);
  setText('rooms-match', v.match);
  setHtml('rooms-notes', v.notes.map(roomsNoteHtml).join(''));
  setHidden('rooms-notes', !v.notes.length);
  // 构件数的口径：后端不给构件数时没有数可说，不写（列头旁另有那句「不提供构件数」）
  setHidden('rooms-count-note', !v.table || v.countsOff);
  setHidden('rooms-table', !v.table);
  // 没有清单时表里不留上一份的行（切换服务器后上一台的行不能还在页面里）
  roomsPaintBody(!v.table ? [] : v.rows.length ? v.rows.map(r => roomsRowHtml(r, v.counts))
    : ['<tr><td colspan="6" class="empty-cell">没有符合的房间</td></tr>'],
    [roomsTerm(box ? box.value : ''), [...v.libs].join(','), v.onlyEmpty, v.sort, v.desc].join('|'));
  for (const btn of byId('rooms-head').querySelectorAll('.th-sort')) {
    const on = btn.dataset.sort === v.sort;
    btn.classList.toggle('active', on);
    if (on) btn.setAttribute('data-dir', v.desc ? 'desc' : 'asc'); else btn.removeAttribute('data-dir');
    btn.parentNode.setAttribute('aria-sort', !on ? 'none' : v.desc ? 'descending' : 'ascending');
  }
  setHidden('rooms-counts-off', !v.countsOff);
  setOff('rooms-sort-members', v.countsOff, v.countsOff ? ROOMS_COUNTS_OFF : '');
  setText('rooms-lib-label', v.libs.size ? `所在库 · 已选 ${v.libs.size}` : '所在库');
  setOff('rooms-lib-btn', !v.options.length);
  const only = byId('rooms-only-empty');
  only.checked = v.onlyEmpty;
  only.disabled = !v.table || v.countsOff;
  setTip(byId('rooms-empty-wrap'), v.countsOff ? ROOMS_COUNTS_OFF : '');
}
// 点表头：换一列按正向排，同一列再点一次反向。
function sortRooms(key) {
  if (roomsSt.sort === key) {
    roomsSt.desc = !roomsSt.desc;
  } else {
    roomsSt.sort = key;
    roomsSt.desc = false;
  }
  renderRooms();
}
function setRoomsOnlyEmpty(on) {
  roomsSt.onlyEmpty = !!on;
  renderRooms();
}
// 按库筛选的弹层：选项是清单里实际出现的库，可多选；点一项不关弹层。
function openRoomsLibs(anchor) {
  const options = roomsSt.list ? roomsLibOptions(roomsSt.list.rows) : [];
  if (!options.length) return;
  const rows = options.map(o => `<button type="button" class="rooms-lib-opt" role="menuitemcheckbox" aria-checked="${roomsSt.libs.has(o.key)}" data-lib="${esc(o.key)}" onclick="toggleRoomsLib(this)">`
    + `<span class="rooms-lib-box" aria-hidden="true">${icon('check', 'sm')}</span><span class="rooms-lib-name">${esc(o.label)}</span><span class="rooms-lib-n">${o.n} 间</span></button>`).join('');
  Pop.open(anchor, `<div class="pop-title">只看这些库的房间（可多选）</div>${rows}<div class="pop-sep"></div>`
    + `<button type="button" class="pop-item" onclick="clearRoomsLibs()">${icon('x')}不按库筛</button>`, { role: 'menu' });
}
function toggleRoomsLib(btn) {
  const key = btn.dataset.lib;
  const on = !roomsSt.libs.has(key);
  if (on) roomsSt.libs.add(key); else roomsSt.libs.delete(key);
  btn.setAttribute('aria-checked', on ? 'true' : 'false');
  renderRooms();
}
function clearRoomsLibs() {
  roomsSt.libs.clear();
  renderRooms();
}
