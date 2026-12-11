// 「房间 · 计算复核」（DbOption 的 room_audit 开关）：读 GET /v1/rooms/audit，按库列出生产判据与独立判定器对不上的地方；
// 开关写 PUT /v1/rooms/audit（重启后端生效），「复核整库」发 POST /v1/rooms/audit/run。在房间页和概览页时读（概览卡片的角标），
// 复核进行中且看着房间页时每 5 秒再读一次。问题表可导出 CSV，每行能跳到 plant-ui 的房间树。
import { defineStore } from 'pinia';
import { computed, ref, watch } from 'vue';
import { errWhy } from '../domain/status.js';
import { api, isStale, type ApiData } from '../services/apiClient';
import { toCsv } from './dataModel';
import { useFleetStore } from './fleetStore';
import { useUiStore } from './uiStore';

export const AUDIT_POLL_MS = 5000;

export type AuditClassKey = 'false_negative' | 'false_positive' | 'undecidable' | 'strength_distorted';
export const AUDIT_CLASSES: { key: AuditClassKey; label: string; tip: string }[] = [
  { key: 'false_negative', label: '漏判', tip: '判定器说构件与房间相交或在房间内，生产没有写归属' },
  { key: 'false_positive', label: '误判', tip: '生产写了归属，判定器说构件与房间不相交' },
  { key: 'undecidable', label: '判不了', tip: '房间面板网格不闭合，或构件网格建不成三角网，判定器给不出结论' },
  { key: 'strength_distorted', label: '比例失真', tip: '生产存的重叠体积比例与判定器体积求交相差超过 0.001' }
];
const CLASS_LABEL: Record<string, string> = Object.fromEntries(AUDIT_CLASSES.map((c) => [c.key, c.label]));

export interface AuditHead {
  /** 一句话结论 */
  text: string;
  tone: '' | 'warn' | 'bad' | 'ok';
  /** 开关勾着没有（配置里写的，下次启动后端生效） */
  configured: boolean;
  /** 配置和后端此刻生效的不一样：要重启后端 */
  restart: boolean;
  /** 能不能点「复核整库」 */
  canRun: boolean;
}

/** 一句话结论与开关状态（纯函数）。 */
export function auditHead(d: ApiData): AuditHead {
  if (!d) return { text: '正在读取复核结果…', tone: '', configured: false, restart: false, canRun: false };
  const configured = !!d.configured;
  if (d.reachable === false) return { text: d.reason || '读不到复核结果', tone: 'warn', configured, restart: false, canRun: false };
  const enabled = !!d.enabled;
  const restart = configured !== enabled;
  if (!enabled) {
    return configured
      ? { text: '房间计算复核已打开，重启后端后生效', tone: 'warn', configured, restart, canRun: false }
      : { text: '房间计算复核未开启。打开后每次生成模型都会用独立判定器复核房间归属，有问题的会列在这里', tone: '', configured, restart, canRun: false };
  }
  const tail = restart ? '（已关闭，重启后端后停止复核）' : '';
  if (d.state === 'running') return { text: `复核进行中，排队 ${d.queued || 0} 批${tail}`, tone: '', configured, restart, canRun: true };
  if (d.state === 'empty') return { text: `复核已开启，还没有结果：生成模型后、或点「复核整库」后这里会出结果${tail}`, tone: '', configured, restart, canRun: true };
  const n = Number(d.problems) || 0;
  const skipped = d.skipped_batches ? `；队列满跳过 ${d.skipped_batches} 批` : '';
  return n
    ? { text: `复核发现 ${n} 处问题${skipped}${tail}`, tone: 'bad', configured, restart, canRun: true }
    : { text: `复核结果全部一致${skipped}${tail}`, tone: 'ok', configured, restart, canRun: true };
}

const dbList = (d: ApiData): ApiData[] => (d && d.reachable !== false && Array.isArray(d.dbnums) ? d.dbnums : []);

/** 概览卡片的角标（纯函数）：复核开着、有问题或复核失败才有，数的是全部库的问题数加复核失败数。 */
export function auditBadge(d: ApiData): { n: number; text: string; tip: string } | null {
  if (!d || d.reachable === false || !d.enabled) return null;
  const dbs = dbList(d);
  const problems = dbs.reduce((s, x) => s + (Number(x.problems_total) || 0), 0);
  const failures = dbs.reduce((s, x) => s + (Number(x.failures_total) || 0), 0);
  const n = problems + failures;
  if (!n) return null;
  const tip = `房间计算复核：${problems} 处问题` + (failures ? `、${failures} 件复核失败` : '') + '。点一下到房间页看明细';
  return { n, text: `复核问题 ${n}`, tip };
}

export interface AuditDbRow {
  dbnum: number;
  pairs: number;
  agree: number;
  counts: Record<AuditClassKey, number>;
  problems: number;
  failures: number;
  at: string;
}

const pad = (n: number) => String(n).padStart(2, '0');
function fmtAt(ms: number): string {
  if (!ms) return '—';
  const d = new Date(ms);
  return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

/** 每库一行（纯函数）。 */
export function auditDbRows(d: ApiData): AuditDbRow[] {
  return dbList(d).map((x: ApiData) => {
    const c = x.counts || {};
    return {
      dbnum: Number(x.dbnum),
      pairs: Number(x.pairs) || 0,
      agree: Number(c.agree) || 0,
      counts: Object.fromEntries(AUDIT_CLASSES.map((k) => [k.key, Number(c[k.key]) || 0])) as Record<AuditClassKey, number>,
      problems: Number(x.problems_total) || 0,
      failures: Number(x.failures_total) || 0,
      at: fmtAt(Number(x.audited_at_ms) || 0)
    };
  });
}

export interface AuditProblemRow {
  dbnum: number;
  label: string;
  element: string;
  /** 房间号（显示用） */
  room: string;
  /** 房间的 refno（跳 plant-ui 房间树用）；复核失败行、老后端的行是空串 */
  roomRefno: string;
  panel: string;
  cls: string;
  clsLabel: string;
  production: string;
  oracle: string;
}

const pct = (f: unknown) => (typeof f === 'number' ? ` · 重叠 ${(f * 100).toFixed(1)}%` : '');

/** 问题行（纯函数）：`dbnum` 为 null 时是全部库，否则只那个库；可按类别筛。每库里复核不下去的记录排在最后，类别记作「复核失败」。 */
export function auditProblemRows(d: ApiData, dbnum: number | null, cls: string): AuditProblemRow[] {
  const dbs = dbList(d).filter((x: ApiData) => dbnum == null || Number(x.dbnum) === dbnum);
  const rows: AuditProblemRow[] = [];
  for (const db of dbs) {
    const n = Number(db.dbnum);
    for (const p of db.problems || []) {
      const prod = p.production;
      rows.push({
        dbnum: n,
        label: p.label || p.element,
        element: p.element,
        room: p.room_num || '—',
        roomRefno: p.room || '',
        panel: p.panel,
        cls: p.class,
        clsLabel: CLASS_LABEL[p.class] || p.class,
        production: prod ? `${prod.relation || '在内点 ' + prod.inside_count}${pct(prod.overlap_fraction)}` : '未写归属',
        oracle: `${p.relation}${pct(p.overlap_fraction)}${p.panel_closed === false ? ' · 面板不闭合' : ''}${p.overlap_error ? ' · ' + p.overlap_error : ''}`
      });
    }
    for (const f of db.failures || []) {
      rows.push({ dbnum: n, label: f.label, element: '', room: '—', roomRefno: '', panel: '', cls: 'failure', clsLabel: '复核失败', production: '—', oracle: f.error });
    }
  }
  return cls ? rows.filter((r) => r.cls === cls) : rows;
}

/** 问题行导出成 CSV（纯函数；带 BOM，Excel 直接打开不乱码）。 */
export function auditCsv(rows: AuditProblemRow[]): string {
  const cols = ['库', '类别', '构件', '构件编号', '房间号', '房间编号', '面板', '生产判据', '判定器'];
  return toCsv(
    rows.map((r) => ({
      库: r.dbnum,
      类别: r.clsLabel,
      构件: r.label,
      构件编号: r.element,
      房间号: r.room === '—' ? '' : r.room,
      房间编号: r.roomRefno,
      面板: r.panel,
      生产判据: r.production,
      判定器: r.oracle
    })),
    cols
  );
}

function downloadText(filename: string, content: string): void {
  if (typeof document === 'undefined' || typeof URL === 'undefined' || typeof URL.createObjectURL !== 'function') return;
  const href = URL.createObjectURL(new Blob([content], { type: 'text/csv;charset=utf-8' }));
  const a = document.createElement('a');
  a.href = href;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  setTimeout(() => URL.revokeObjectURL(href), 1000);
}

export const useRoomAuditStore = defineStore('roomAudit', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const why = (e: unknown) => errWhy(e, fleet.activeBase, fleet.pageHost);
  const data = ref<ApiData>(null);
  /** 问题表看哪个库；null 是全部库 */
  const selected = ref<number | null>(null);
  const cls = ref('');
  const msg = ref('');
  const busy = ref(false);
  let timer: ReturnType<typeof setTimeout> | null = null;

  const head = computed(() => auditHead(data.value));
  const badge = computed(() => auditBadge(data.value));
  const dbRows = computed(() => auditDbRows(data.value));
  const problems = computed(() => auditProblemRows(data.value, selected.value, cls.value));

  async function load(): Promise<void> {
    if (timer) clearTimeout(timer);
    timer = null;
    try {
      data.value = await api('/v1/rooms/audit');
    } catch (e) {
      if (isStale(e)) return;
      data.value = { reachable: false, reason: '读不到复核结果：' + why(e), configured: data.value ? data.value.configured : false };
    }
    if (selected.value != null && !dbRows.value.some((r) => r.dbnum === selected.value)) selected.value = null;
    if (data.value && data.value.state === 'running' && ui.curView === 'rooms') timer = setTimeout(() => void load(), AUDIT_POLL_MS);
  }

  async function setEnabled(on: boolean): Promise<void> {
    busy.value = true;
    try {
      const r = await api('/v1/rooms/audit', { method: 'PUT', body: JSON.stringify({ enabled: on }) });
      msg.value = r && r.note ? r.note : '';
    } catch (e) {
      if (isStale(e)) return;
      msg.value = '保存失败：' + why(e);
    } finally {
      busy.value = false;
    }
    await load();
  }

  async function runDbnum(dbnum: number): Promise<void> {
    busy.value = true;
    try {
      const r = await api('/v1/rooms/audit/run', { method: 'POST', body: JSON.stringify({ dbnum }) });
      msg.value = `已开始复核库 ${dbnum}（${r && r.roots != null ? r.roots : '?'} 个生成根）`;
    } catch (e) {
      if (isStale(e)) return;
      msg.value = '复核没有开始：' + why(e);
    } finally {
      busy.value = false;
    }
    await load();
  }

  /** 点库那一行：只看这个库；再点一次回到全部库 */
  function select(dbnum: number): void {
    selected.value = selected.value === dbnum ? null : dbnum;
  }
  function setClass(key: string): void {
    cls.value = key;
  }

  /** 把眼下表里的问题行（按库、类别筛过的）存成 CSV */
  function exportCsv(): void {
    const d = new Date();
    const stamp = `${d.getFullYear()}${pad(d.getMonth() + 1)}${pad(d.getDate())}-${pad(d.getHours())}${pad(d.getMinutes())}${pad(d.getSeconds())}`;
    const scope = selected.value == null ? '全部库' : `库${selected.value}`;
    downloadText(`房间复核问题-${scope}-${stamp}.csv`, auditCsv(problems.value));
  }

  /** 概览角标：切到房间页，问题表放开到全部库、全部类别，滚到复核区 */
  function focus(): void {
    selected.value = null;
    cls.value = '';
    ui.switchView('rooms');
    requestAnimationFrame(() => {
      const el = document.getElementById('room-audit');
      if (el && typeof el.scrollIntoView === 'function') el.scrollIntoView({ block: 'start', behavior: 'smooth' });
    });
  }

  watch(
    () => ui.curView,
    (v) => {
      if (v === 'rooms' || v === 'overview') void load();
      else if (timer) {
        clearTimeout(timer);
        timer = null;
      }
    }
  );

  return { data, selected, cls, msg, busy, head, badge, dbRows, problems, load, setEnabled, runDbnum, select, setClass, exportCsv, focus };
});
