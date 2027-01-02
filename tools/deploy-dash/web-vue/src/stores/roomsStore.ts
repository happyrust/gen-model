// 「房间」页（Spec 038）：房间清单按需读（GET /v1/rooms），只读，不进状态轮询；按关键字、所在库、只看无构件筛，按列排；
// 状态变了（换代、忙完、后端起来、欠账清完）自动重读一次。接替旧分片 d2-rooms.js 的后一半（前一半的纯函数在 domain/rooms.js）。
// 房间规则那一块也在这里：房间页上的（rm-）和设置页「后端」组里的（cfg-）两套面板共用读到的房间配置，
// 各自预览和保存。接替旧分片 f2-config.js 里 applyRoomRulePreset 到 saveAndReinitRooms 那一段。
//
// 这一页的状态 st 和旧的 roomsSt 字段一样，由 domain 里照搬的 roomsAutoDue 和改签名的 roomsTake 直接改；
// 它不做响应式（清单有上千行，S6），旧代码调 renderRooms() 的地方这里调 touch()，页面按 roomsView 重算。
// roomsView 要用的状态（roomsLive、roomsEmptyWhy）也在 touch() 时才取：和旧实现一样，状态轮询本身不重画这一页，
// 要等 syncRoomsView 看出和这一页有关的几样变了（而且正看着这一页）。
import { defineStore } from 'pinia';
import { computed, reactive, ref, shallowRef } from 'vue';
import { plantUiRoomUrl, roomKeywordsParse, roomsConfigNote, roomsUpdate } from '../domain/config.js';
import { roomsAutoDue, roomsEmptyWhy, roomsLagging, roomsLibOptions, roomsLive, roomsNorm, roomsTake, roomsView } from '../domain/rooms.js';
import { errWhy } from '../domain/status.js';
import { api, isStale, type ApiData, type ApiError } from '../services/apiClient';
import { useFleetStore } from './fleetStore';
import { guarded, keepAsIs } from './guarded';
import { useRsForwardStore } from './rsForwardStore';
import { useStatusStore } from './statusStore';
import { useUiStore } from './uiStore';

export const ROOMS_COUNTS_OFF = '这个版本的后端不提供构件数';
/** 表里的行分批写：头一批和以后每批的行数（和旧实现一样） */
export const ROOMS_FIRST = 300;
export const ROOMS_BATCH = 400;

export type RoomRulePrefix = 'rm' | 'cfg';
export type RoomsSortKey = 'num' | 'lib' | 'panels' | 'members';

/** 规则面板上开关和五栏在动手那一刻的值（契约 C10：从页面上读） */
export interface RoomRuleForm {
  on: boolean;
  kw: string;
  noun: string;
  depth: string;
  extract: string;
  rule: string;
}
/** 要写进面板输入框的值：seq 每填一次加一，面板看到新的 seq 就把这几栏写进去（和旧实现一样每次都重写） */
export interface RoomRuleFill extends RoomRuleForm {
  seq: number;
}
export interface RoomPreviewRow {
  name: string;
  num: string;
  /** 有编号时房间号是一个链接，点了在 plant-ui 房间树里打开 */
  refno: string;
  panels: string;
  ok: boolean;
  reason: string;
}
export interface RoomRulePanelState {
  fill: RoomRuleFill;
  /** 开关勾着没有：决定五栏和预览、重新初始化两个按钮能不能用，以及下面那句说明 */
  on: boolean;
  /** 五栏下面那句说明。和旧实现一样只在同步时算（填值、点开关、预览或保存做完），不跟着状态轮询变 */
  note: string;
  /** 按钮旁那句话和它的类名 */
  msgText: string;
  msgCls: string;
  /** 预览结果：rows 在做过第一次预览之前是 null（表里什么也没有），之后是一次的结果（空的就画那句「没有匹配到」） */
  preview: { shown: boolean; summary: string; rows: RoomPreviewRow[] | null };
  previewing: boolean;
  saving: boolean;
}

/** 两个快捷预设（旧分片 f2-config.js 的 ROOM_RULE_PRESETS） */
export const ROOM_RULE_PRESETS: Record<string, { label: string; enabled: boolean; room_noun: string; panel_depth: number; key_words: string[]; extract_rule: string; name_rule: string }> = {
  std_rm: { label: '标准 -RM 模式', enabled: true, room_noun: 'FRMW', panel_depth: 2, key_words: ['-RM'], extract_rule: '', name_rule: '^[A-Z]\\d{3}$' },
  dash_r_code: { label: '-R- 编码模式', enabled: true, room_noun: 'FRMW', panel_depth: 2, key_words: ['-R-'], extract_rule: '-R-([^-]+)', name_rule: '^[A-Z0-9]+[·.]\\d+$' }
};

interface RoomsState {
  list: ApiData | null;
  last: ApiData | null;
  loading: boolean;
  reads: number;
  libs: Set<string>;
  onlyEmpty: boolean;
  sort: RoomsSortKey;
  desc: boolean;
  want: boolean;
  autoGen: string;
  autoSig: string;
  wasBusy: boolean;
  wasDown: boolean;
  wasOwed: boolean;
}

const newPanel = (): RoomRulePanelState => ({
  fill: { seq: 0, on: true, kw: '', noun: '', depth: '', extract: '', rule: '' },
  on: true,
  note: '',
  msgText: '',
  msgCls: 'form-msg',
  preview: { shown: false, summary: '房间号提取预览', rows: null },
  previewing: false,
  saving: false
});

export const useRoomsStore = defineStore('rooms', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const status = useStatusStore();

  // =========================================================================
  // 房间清单
  // =========================================================================
  const st: RoomsState = {
    list: null, last: null, loading: false, reads: 0, libs: new Set(), onlyEmpty: false, sort: 'num', desc: false,
    want: false, autoGen: '', autoSig: '', wasBusy: false, wasDown: false, wasOwed: false
  };
  const ver = ref(0);
  let live: ApiData = roomsLive(null);
  let emptyWhy: string[] = roomsEmptyWhy(null);
  /** 旧的 renderRooms()：按眼下的状态重算这一页 */
  function touch(): void {
    live = roomsLive(status.lastStatus);
    emptyWhy = roomsEmptyWhy(status.lastStatus);
    ver.value++;
  }
  /** 搜索框里的字（跟着输入框的 input 事件改）；切换服务器时留着 */
  const term = ref('');
  function setTerm(text: string): void {
    term.value = text;
    touch();
  }
  /** 规则配置那一块收起来了没有 */
  const rulePanelHidden = ref(false);

  /** 这一页要画成什么样（domain 里照搬的 roomsView） */
  const view = computed(() => {
    void ver.value;
    return roomsView(st, term.value, live, emptyWhy);
  });
  /** 「所在库」弹层里的选项：清单里实际出现的库，带着间数和选没选 */
  const libChoices = computed(() => {
    void ver.value;
    const opts: { key: string; label: string; n: number }[] = st.list ? roomsLibOptions(st.list.rows) : [];
    return opts.map((o) => ({ ...o, on: st.libs.has(o.key) }));
  });

  /** 该不该自动重读：该读就读一份新的；当前不在这一页只记标记，进页时再读。返回 true = 发了一次读取 */
  function autoRead(): boolean {
    if (!roomsAutoDue(st, roomsLive(status.lastStatus))) return false;
    if (ui.curView !== 'rooms') {
      st.want = true;
      return false;
    }
    void loadRooms(true);
    return true;
  }

  /**
   * 读一次清单。fresh = 让面板服务重新向后端读（刷新、重试、自动重读），否则它可以直接给一分钟内的那份。
   * 除了进页、刷新 / 重试、自动重读，没有别的地方读（FR-030）。顺带把规则配置也读一遍。
   */
  async function loadRooms(fresh: boolean, readConfig = true): Promise<void> {
    if (readConfig) void loadRuleConfig();
    st.want = false;
    const info = fleet.agentInfo;
    // 面板服务太旧（能力表里没有 rooms）：不发请求，直接写那句话
    if (info && Array.isArray(info.caps) && !info.caps.includes('rooms')) {
      st.reads++;
      st.loading = false;
      roomsTake(st, { state: 'agent_old', reason: '' }, null);
      touch();
      return;
    }
    const mine = ++st.reads;
    st.loading = true;
    touch();
    let res: ApiData = null;
    let fail: ApiError | null = null;
    try {
      res = await api('/v1/rooms' + (fresh ? '?fresh=1' : ''));
    } catch (e) {
      // 等答复的时候换了服务器或站点：这是上一台的结果，丢掉（这一页已经在切换时清过）
      if (isStale(e)) return;
      fail = (e || {}) as ApiError;
    }
    // 后面又发过一次读取：只认最后那一次
    if (mine !== st.reads) return;
    st.loading = false;
    let listed = false;
    if (fail && fail.status === 401) {
      // 令牌的事交给登录框：这一页不改口
    } else if (fail) {
      // 老的面板服务没有这个端点（404）
      roomsTake(st, fail.status === 404 ? { state: 'agent_old', reason: '' } : { state: 'fetch', reason: errWhy(fail, fleet.activeBase, fleet.pageHost) }, null);
    } else {
      let got: ApiData = null;
      try { got = roomsNorm(res, Date.now()); } catch (_) { got = null; }
      if (!got) roomsTake(st, { state: 'error', reason: '面板服务的答复读不懂' }, null);
      else {
        if (got.state === 'ok' && Array.isArray(res.rooms)) {
          // roomsNorm 保持原始顺序。逐行保留同一份清单的附加字段，避免按房间号合并。
          got.rows.forEach((row: ApiData, i: number) => {
            const { member_counts_by_dbnum: counts, panel_refnos: registered, missing_panel_refnos: gaps } = res.rooms[i];
            if (counts && typeof counts === 'object' && !Array.isArray(counts)) row.member_counts_by_dbnum = counts;
            if (!Array.isArray(registered) || registered.length !== row.panel_count ||
              !registered.every(id => typeof id === 'string' && /^\d+_\d+$/.test(id))) return;
            const ids = new Set(registered);
            if (ids.size === registered.length) row.panel_refnos = registered;
            if (ids.size === registered.length && Array.isArray(gaps) && gaps.every(id => ids.has(id)) &&
              new Set(gaps).size === gaps.length) row.missing_panel_refnos = gaps;
          });
        }
        roomsTake(st, { state: got.state, reason: got.reason }, got.state === 'ok' ? got : null);
      }
      listed = !!got && got.state === 'ok';
    }
    // 读回来的清单和状态里的代号还对不上：自动再读一次（同一个代号只读这一次）
    if (listed && autoRead()) return;
    touch();
  }

  /** 进这一页：读一次。不在这一页的时候房间模型换过代（或做完了一趟重新初始化）就要一份新的 */
  function enterRooms(): void {
    void loadRooms(st.want);
  }

  let syncKey: string | undefined;
  /** 每次拿到状态（或状态没了）都调，只有和这一页有关的几样变了才动：该自动重读就读 */
  function syncRoomsView(): void {
    const live = roomsLive(status.lastStatus);
    const lag = roomsLagging(st.last) ? st.last.state : '';
    const key = [live.known, live.up, live.busy, live.reinit, live.gen, live.room, live.owed > 0, lag, roomsEmptyWhy(status.lastStatus).join('/')].join('|');
    if (syncKey === key) return;
    syncKey = key;
    if (ui.curView === 'rooms' && live.known && !st.last && !st.loading) {
      // 进页那一次没读成、停在那儿了（比如当时还没有令牌）：现在状态通了，补读这一次
      void loadRooms(false);
      return;
    }
    if (autoRead()) return;
    if (ui.curView === 'rooms') touch();
  }

  /** 点表头：换一列按正向排，同一列再点一次反向 */
  function sortBy(key: RoomsSortKey): void {
    if (st.sort === key) st.desc = !st.desc;
    else {
      st.sort = key;
      st.desc = false;
    }
    touch();
  }
  function setOnlyEmpty(on: boolean): void {
    st.onlyEmpty = !!on;
    touch();
  }
  /** 按库筛：勾上或取消一个库（弹层不关） */
  function toggleLib(key: string): void {
    if (st.libs.has(key)) st.libs.delete(key);
    else st.libs.add(key);
    touch();
  }
  function clearLibs(): void {
    st.libs.clear();
    touch();
  }

  /** 切换服务器：这一页的状态全部清掉（留着的旧清单、按库筛选、只看无构件、自动重读的记号），搜索词和排序留着 */
  function resetForTarget(): void {
    configRooms.value = null;
    ruleConfigEpoch = null;
    for (const prefix of ['rm', 'cfg'] as const) {
      const seq = panels[prefix].fill.seq + 1;
      panels[prefix] = newPanel();
      panels[prefix].fill.seq = seq;
    }
    st.list = null;
    st.last = null;
    st.loading = false;
    st.libs.clear();
    st.onlyEmpty = false;
    st.want = false;
    st.autoGen = '';
    st.autoSig = '';
    st.wasBusy = false;
    st.wasDown = false;
    st.wasOwed = false;
    syncKey = undefined;
    touch();
  }
  /** 切换目标以后：正看着这一页就重读 */
  function afterSwitch(): void {
    if (ui.curView === 'rooms') void loadRooms(false);
  }

  /** 这一页的内部记号，只读（测试和排查用） */
  const peek = (): Readonly<RoomsState> => st;

  function roomLink(refno: string, dbnums?: number[]): string {
    const rawUrl: string = plantUiRoomUrl(refno, status.lastStatus, fleet.origin);
    if (!rawUrl) return '';
    const st = status.lastStatus;
    const rs = ((st && st.services) || []).find((s: ApiData) => s.name === 'rs_server');
    const viaRs = !!(rs && rs.enabled !== false && rs.state === 'ok' && st && st.urls && st.urls.rs_server);
    const target = new URL(rawUrl);
    if (dbnums?.length && refno) {
      target.searchParams.set('show_room_model', '1');
      target.searchParams.set('dbnums', dbnums.join(','));
    }
    return viaRs ? useRsForwardStore().resolveRsUrl(target.href) : target.href;
  }

  /** 在 plant-ui 房间树里打开（refno 空着就是打开房间树） */
  function openPlantUiRoom(refno: string, dbnums?: number[]): boolean {
    const url = roomLink(refno, dbnums);
    if (!url) {
      ui.toast('plant-ui 服务未就绪，请先启动 rs-server 或后端', 'bad');
      return false;
    }
    window.open(url, '_blank', 'noopener,noreferrer');
    return true;
  }

  // =========================================================================
  // 房间规则（rm- 和 cfg- 两套面板）
  // =========================================================================
  /** 读到的房间配置（GET /v1/config 的 rooms）；老代理不报是 null，设置页那一块藏起来、请求体里不带 */
  const configRooms = shallowRef<ApiData | null>(null);
  const panels = reactive<Record<RoomRulePrefix, RoomRulePanelState>>({ rm: newPanel(), cfg: newPanel() });
  /** 面板在页面上时登记的「读表单」：动手那一刻从输入框上读值 */
  const readers: Partial<Record<RoomRulePrefix, () => RoomRuleForm>> = {};
  /** 面板不在页面上时按这些算（和旧实现找不到元素时一样：开关算开着，各栏算空） */
  const readForm = (prefix: RoomRulePrefix): RoomRuleForm => {
    const read = readers[prefix];
    return read ? read() : { on: true, kw: '', noun: '', depth: '', extract: '', rule: '' };
  };
  let ruleConfigEpoch: number | null = null;
  // 两套面板共用一个「正在预览」和一个「正在保存」：一边在做时另一边点了不重复发
  let previewingAny = false;
  let savingAny = false;

  const liveRule = (): ApiData | null => (status.lastStatus && status.lastStatus.backend && status.lastStatus.backend.room_rule) || null;
  /** 旧的 syncRoomsConfig：按开关重算下面那句（关着时说关了会怎样，开着时说后端当前生效的规则）；置灰由面板按 on 算 */
  function syncPanel(prefix: RoomRulePrefix): void {
    panels[prefix].note = roomsConfigNote(panels[prefix].on, liveRule());
  }

  function registerPanel(prefix: RoomRulePrefix, read: () => RoomRuleForm): void {
    readers[prefix] = read;
  }
  function unregisterPanel(prefix: RoomRulePrefix): void {
    delete readers[prefix];
  }
  function setMsg(prefix: RoomRulePrefix, tone: '' | 'ok' | 'err', text: string): void {
    panels[prefix].msgCls = 'form-msg field-msg' + (tone ? ' ' + tone : '');
    panels[prefix].msgText = text;
  }
  /** 开关变了（旧的 syncRoomsConfig）：几栏和按钮的置灰、下面那句说明跟着变 */
  function setOn(prefix: RoomRulePrefix, on: boolean): void {
    panels[prefix].on = on;
    syncPanel(prefix);
  }
  function fillPanel(prefix: RoomRulePrefix, f: RoomRuleForm): void {
    const p = panels[prefix];
    p.fill = { ...f, seq: p.fill.seq + 1 };
    p.on = f.on;
    syncPanel(prefix);
  }

  /** 读到一份房间配置（旧的 renderRoomsConfig）：记下它，两套面板都照它填；配置里没写的几栏用后端当前生效的规则补 */
  function takeConfigRooms(rooms: ApiData | null): void {
    configRooms.value = rooms || null;
    if (!rooms) return;
    const r = liveRule();
    const f: RoomRuleForm = {
      on: rooms.enabled !== false,
      kw: (rooms.key_words || (r && r.key_words) || []).join(', '),
      noun: rooms.room_noun || (r && r.room_noun) || '',
      depth: rooms.panel_depth != null && rooms.panel_depth > 0 ? String(rooms.panel_depth) : r && r.panel_depth > 0 ? String(r.panel_depth) : '',
      extract: rooms.extract_rule !== undefined && rooms.extract_rule !== null ? rooms.extract_rule : (r && r.extract_rule) || '',
      rule: rooms.name_rule !== undefined && rooms.name_rule !== null ? rooms.name_rule : (r && r.name_rule) || ''
    };
    fillPanel('cfg', f);
    fillPanel('rm', f);
  }

  /** 房间页自己读一遍规则配置（房间清单页已有自己的错误提示，这里读不到不说） */
  async function loadRuleConfig(): Promise<void> {
    const epoch = fleet.epoch;
    if (ruleConfigEpoch === epoch) return;
    ruleConfigEpoch = epoch;
    try {
      await guarded(async () => {
        const res = await api('/v1/config');
        if (res && res.rooms) takeConfigRooms(res.rooms);
      }, keepAsIs);
    } finally {
      if (ruleConfigEpoch === epoch) ruleConfigEpoch = null;
    }
  }

  /**
   * 从面板上读规则（旧的 readRoomsForm）：算出要并进 PUT /v1/config/services 的 body、给 PUT /v1/config/rooms 的 apiBody、
   * 校验没过的那句话、改没改。设置页的面板在没读到房间配置时不算（老代理）。
   */
  function readRoomsForm(prefix: RoomRulePrefix): { body: Record<string, unknown>; apiBody: Record<string, unknown>; err: string; changed: boolean } {
    if (!configRooms.value && prefix === 'cfg') return { body: {}, apiBody: {}, err: '', changed: false };
    const f = readForm(prefix);
    const r = liveRule();
    const extractVal = f.extract.trim();
    const ruleVal = f.rule.trim();
    return roomsUpdate(configRooms.value || { enabled: true, key_words: [] }, f.on, roomKeywordsParse(f.kw), {
      room_noun: f.noun,
      panel_depth: f.depth,
      extract_rule: extractVal,
      explicit_extract_rule: extractVal === '' && !!(r && r.extract_rule),
      name_rule: ruleVal,
      explicit_name_rule: ruleVal === '' && !!(r && r.name_rule)
    });
  }

  /** 点快捷预设：五栏和开关照预设填，提示可以预览 */
  function applyPreset(key: string, prefix: RoomRulePrefix): void {
    const preset = ROOM_RULE_PRESETS[key];
    if (!preset) return;
    fillPanel(prefix, {
      on: preset.enabled !== false,
      kw: (preset.key_words || []).join(', '),
      noun: preset.room_noun || '',
      depth: preset.panel_depth ? String(preset.panel_depth) : '',
      extract: preset.extract_rule || '',
      rule: preset.name_rule || ''
    });
    setMsg(prefix, '', `已填入「${preset.label}」，可点「预览房间号」查看匹配效果`);
  }

  function toggleRulePanel(): void {
    rulePanelHidden.value = !rulePanelHidden.value;
  }
  function hidePreview(prefix: RoomRulePrefix): void {
    panels[prefix].preview.shown = false;
  }

  /** 「预览房间号」：按表单里的规则扫一遍，不改现行规则 */
  async function previewRules(prefix: RoomRulePrefix): Promise<void> {
    if (previewingAny) return;
    const p = panels[prefix];
    const rooms = readRoomsForm(prefix);
    if (rooms.err) {
      setMsg(prefix, 'err', rooms.err);
      return;
    }
    const f = readForm(prefix);
    const body = {
      key_words: roomKeywordsParse(f.kw),
      room_noun: f.noun.trim().toUpperCase() || undefined,
      panel_depth: f.depth.trim() ? Number(f.depth.trim()) : undefined,
      extract_rule: f.extract.trim(),
      name_rule: f.rule.trim()
    };
    previewingAny = true;
    p.previewing = true;
    setMsg(prefix, '', '正在扫描模型并预览房间号…');
    try {
      await guarded(async () => {
        const res = await api('/v1/config/rooms/preview', { method: 'POST', body: JSON.stringify(body) });
        showPreview(prefix, res);
        const fn = (res && res.funnel) || {};
        setMsg(prefix, 'ok', `预览完成：共命中 ${fn.compliant ?? 0} 间房（不改动现行规则）`);
      }, (e) => {
        setMsg(prefix, 'err', '预览失败: ' + errWhy(e as ApiError, fleet.activeBase, fleet.pageHost));
      });
    } finally {
      previewingAny = false;
      p.previewing = false;
      syncPanel(prefix);
    }
  }

  /** 预览结果：一句漏斗（候选 → 含关键字 → 合规）和匹配、没通过的节点 */
  function showPreview(prefix: RoomRulePrefix, res: ApiData): void {
    const f = (res && res.funnel) || {};
    const r = (res && res.rule) || {};
    const kws = Array.isArray(r.key_words) ? r.key_words.join(', ') : '';
    const total = Number(res && res.total_matched) || 0;
    const samples: ApiData[] = Array.isArray(res && res.samples) ? res.samples : [];
    const rejected: ApiData[] = Array.isArray(res && res.rejected) ? res.rejected : [];
    const more = total > samples.length ? `（展示前 ${samples.length} 条）` : '';
    const str = (v: unknown): string => (v == null ? '' : String(v));
    panels[prefix].preview = {
      shown: true,
      summary: `预览：候选 ${r.room_noun || 'FRMW'} 节点 ${f.candidates ?? 0} 个 → 含关键字（${kws || '无'}）${f.keyword_hits ?? 0} 个 → 提取并合规 ${f.compliant ?? 0} 间房${more}`,
      rows: samples.map((s) => ({ name: str(s.name), num: str(s.room_num), refno: str(s.refno), panels: str(s.panels), ok: true, reason: '' }))
        .concat(rejected.map((x) => ({ name: str(x.name), num: str(x.room_num || '—'), refno: '', panels: str(x.panels), ok: false, reason: str(x.reason || '未通过') })))
    };
  }

  /** 保存房间规则（PUT /v1/config/rooms），不要求停服务。做成了返回那台服务器的答复，没做成返回 null */
  async function pushRules(prefix: RoomRulePrefix): Promise<ApiData | null> {
    const p = panels[prefix];
    const rooms = readRoomsForm(prefix);
    if (rooms.err) {
      setMsg(prefix, 'err', rooms.err);
      return null;
    }
    savingAny = true;
    p.saving = true;
    setMsg(prefix, '', '正在保存房间规则…');
    try {
      const res = await guarded<ApiData | null>(async () => {
        const r = await api('/v1/config/rooms', { method: 'PUT', body: JSON.stringify(rooms.apiBody) });
        setMsg(prefix, 'ok', (r && r.message) || '房间规则已保存');
        await loadRuleConfig();
        return r || { ok: true, applied_live: true };
      }, (e) => {
        setMsg(prefix, 'err', '保存失败: ' + errWhy(e as ApiError, fleet.activeBase, fleet.pageHost));
        return null;
      });
      return res === undefined ? null : res;
    } finally {
      savingAny = false;
      p.saving = false;
      syncPanel(prefix);
    }
  }

  async function saveRulesOnly(prefix: RoomRulePrefix): Promise<void> {
    if (savingAny) return;
    await pushRules(prefix);
  }

  /** 保存并重新初始化房间模型：规则已经热更新到后端才问要不要重建；后端没在跑就只说启动后生效 */
  async function saveAndReinit(prefix: RoomRulePrefix): Promise<void> {
    if (savingAny) return;
    const res = await pushRules(prefix);
    if (!res) return;
    if (res.applied_live === false) return;
    const be = ((status.lastStatus && status.lastStatus.services) || []).find((s: ApiData) => s.name === 'backend');
    if (!be || be.state !== 'ok') {
      setMsg(prefix, 'ok', '房间规则已保存；后端未运行，启动后端后将按新规则初始化');
      return;
    }
    await status.confirmRebuildRooms();
  }

  return {
    term, setTerm, rulePanelHidden, view, libChoices, ver,
    loadRooms, enterRooms, syncRoomsView, sortBy, setOnlyEmpty, toggleLib, clearLibs, resetForTarget, afterSwitch, roomLink, openPlantUiRoom, peek,
    configRooms, panels, registerPanel, unregisterPanel, setOn, takeConfigRooms, loadRuleConfig, readRoomsForm,
    applyPreset, toggleRulePanel, hidePreview, previewRules, saveRulesOnly, saveAndReinit
  };
});
