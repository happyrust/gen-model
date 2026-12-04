// 数据库原始二进制 Hex 诊断弹窗状态与接口调用：支持按报错位置自动定位、按 (extent, page) 或偏移翻页、拍照大字对比模式与完整诊断文本复制。
import { defineStore } from 'pinia';
import { ref, shallowRef } from 'vue';
import { fmtDateTime } from '../domain/core.js';
import { errWhy } from '../domain/status.js';
import { api, isStale, type ApiData, type ApiError } from '../services/apiClient';
import { useFleetStore } from './fleetStore';
import { useUiStore } from './uiStore';

export interface HexLine {
  offset: number;
  offset_hex: string;
  hex: string;
  ascii: string;
  crc8?: string;
}

export interface HexHighlight {
  offset: number;
  len: number;
  why: string;
}

export interface HeaderField {
  offset: number;
  rel: string;
  name: string;
  value: number;
  value_hex: string;
  note?: string | null;
  source: string;
}

export interface DbHexDump {
  state: string;
  reason?: string;
  dbnum: number;
  file_name: string;
  file_path: string;
  file_size: number;
  extent: number;
  page: number | null;
  page_count: number;
  page_size_words: number | null;
  page_size_bytes: number;
  page_size_assumed: boolean;
  offset: number;
  offset_hex: string;
  requested_length: number;
  actual_length: number;
  truncated: boolean;
  page_type_be: number | null;
  page_type_hex: string | null;
  page_kind?: string | null;
  first_words_be: string[];
  slice_sha256: string;
  diag_code?: string;
  highlights?: HexHighlight[];
  header_fields?: HeaderField[];
  auto_located_from: string | null;
  error_reason: string | null;
  lines: HexLine[];
  text: string;
  source?: 'captured' | 'current';
  failure_id?: string;
  captured_at?: string;
  note?: string;
}

export interface OpenHexOpts {
  dbnum: number;
  title?: string;
  errorReason?: string;
  extent?: number;
  page?: number;
  offset?: string;
  length?: number;
  /** failures_24h[].id；带上时后端先给失败时保存的字节。 */
  failureId?: string;
}

/** 从报错原话中提取出错的库号，供没有 recent_failures 行时的 EssentialDetailPop 回退定位。 */
export function extractDbnumFromReason(text: string): number | null {
  if (!text) return null;
  const mDbnum = /dbnum\s*=\s*(\d+)/i.exec(text);
  if (mDbnum) {
    const n = Number(mDbnum[1]);
    if (n > 0) return n;
  }
  const mType = /(?:DICT|SYST|COMM|MISC|GLB|GLOB|CATA|DESI|ISOD)\s+(\d+)/i.exec(text);
  if (mType) {
    const n = Number(mType[1]);
    if (n > 0) return n;
  }
  return null;
}

// 代理对格式不对的 failure_id 回 400，整个弹窗就看不了；格式不对就不带。
const FAILURE_ID_RE = /^[A-Za-z0-9._-]{1,64}$/;

/** 老后端的应答没有 `source`：按协议当当前文件看。 */
export function dumpSource(d: DbHexDump | null): 'captured' | 'current' {
  return d && d.source === 'captured' ? 'captured' : 'current';
}

/** 弹窗和复制的报告里写明显示的是哪份字节。 */
export function sourceText(d: DbHexDump): string {
  const rec = d.failure_id ? `，失败记录 ${d.failure_id}` : '';
  if (dumpSource(d) === 'captured') {
    return `失败时保存的字节${d.captured_at ? `，保存于 ${fmtDateTime(d.captured_at)}` : ''}${rec}`;
  }
  return `当前文件（现在磁盘上的内容，不是失败时保存的字节）${rec}`;
}

export const useHexStore = defineStore('hex', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();

  const dbnum = ref<number>(0);
  const title = ref('');
  const errorReason = ref('');
  const extentInput = ref('1');
  const pageInput = ref('0');
  const offsetInput = ref('0x00000000');
  const length = ref(512);
  const photoMode = ref(false);
  const failureId = ref('');
  const view = ref<'captured' | 'current'>('captured');

  const loading = ref(false);
  const needLogin = ref(false);
  const err = ref('');
  const dump = shallowRef<DbHexDump | null>(null);

  let reads = 0;

  async function fetchHex(opts: { extent?: number; page?: number; offset?: string; len?: number; view?: 'captured' | 'current' } = {}): Promise<void> {
    if (!(dbnum.value > 0)) return;
    const mine = ++reads;
    const reqView = opts.view ?? view.value;
    loading.value = true;
    needLogin.value = false;
    err.value = '';

    const qs = new URLSearchParams();
    qs.set('dbnum', String(dbnum.value));
    if (opts.extent != null && opts.extent >= 1) qs.set('extent', String(opts.extent));
    if (opts.page != null && opts.page >= 0) qs.set('page', String(opts.page));
    if (opts.offset) qs.set('offset', opts.offset);
    qs.set('length', String(opts.len ?? length.value));
    if (errorReason.value.trim()) {
      qs.set('reason', errorReason.value.trim().slice(0, 512));
    }
    if (failureId.value) {
      qs.set('failure_id', failureId.value);
      if (reqView === 'current') qs.set('view', 'current');
    }

    let res: ApiData = null;
    let fail: ApiError | null = null;
    try {
      res = await api(`/v1/db-hex?${qs.toString()}`, { silentAuth: true });
    } catch (e) {
      if (isStale(e)) {
        if (mine === reads) loading.value = false;
        return;
      }
      fail = (e || {}) as ApiError;
    }
    if (mine !== reads) return;
    loading.value = false;

    if (fail && fail.status === 401) {
      needLogin.value = true;
      err.value = '';
      return;
    }
    if (fail) {
      err.value = fail.status === 404
        ? '当前代理或后端版本较旧，不支持二进制 Hex 排查接口（/v1/db-hex）'
        : errWhy(fail, fleet.activeBase, fleet.pageHost);
      return;
    }
    if (!res || res.state !== 'ok') {
      err.value = (res && typeof res.reason === 'string' && res.reason) || '读取数据库二进制数据失败';
      return;
    }

    const parsed = res as unknown as DbHexDump;
    view.value = reqView;
    dump.value = parsed;
    extentInput.value = String(parsed.extent || 1);
    pageInput.value = parsed.page != null ? String(parsed.page) : '0';
    offsetInput.value = parsed.offset_hex || '0x00000000';
  }

  function openHex(opts: OpenHexOpts): void {
    if (!(opts.dbnum > 0)) return;
    dbnum.value = opts.dbnum;
    title.value = opts.title || `库 ${opts.dbnum}`;
    errorReason.value = opts.errorReason || '';
    failureId.value = opts.failureId && FAILURE_ID_RE.test(opts.failureId) ? opts.failureId : '';
    view.value = 'captured';
    length.value = opts.length || 512;
    dump.value = null;
    err.value = '';
    needLogin.value = false;
    extentInput.value = String(opts.extent ?? 1);
    pageInput.value = opts.page != null ? String(opts.page) : '0';
    offsetInput.value = opts.offset || '0x00000000';

    ui.popClose(false);
    ui.showModal('binary-hex-modal', 'button[data-act="hex-photo-mode"]');
    void fetchHex({
      extent: opts.extent,
      page: opts.page,
      offset: opts.offset,
      len: length.value,
      view: 'captured',
    });
  }

  function resetForTarget(): void {
    ++reads;
    loading.value = false;
    needLogin.value = false;
    err.value = '';
    dump.value = null;
    dbnum.value = 0;
    title.value = '';
    errorReason.value = '';
    failureId.value = '';
    view.value = 'captured';
    ui.hideModal('binary-hex-modal');
  }

  function closeHex(): void {
    ui.hideModal('binary-hex-modal');
  }

  function jumpAuto(): void {
    void fetchHex({ len: length.value });
  }

  // 保存的字节只有失败那一段；翻到别处读的是当前文件，请求成功后才切换 view。
  function readAt(opts: { extent?: number; page?: number; offset?: string; len?: number }): void {
    void fetchHex({ ...opts, view: 'current' });
  }

  function setView(next: 'captured' | 'current'): void {
    if (!failureId.value) return;
    void fetchHex({ len: length.value, view: next });
  }

  function jumpHeader(): void {
    readAt({ extent: 1, page: 0, len: length.value });
  }

  function jumpPage(): void {
    const ext = Math.max(1, Number.parseInt(extentInput.value, 10) || 1);
    const p = Math.max(0, Number.parseInt(pageInput.value, 10) || 0);
    readAt({ extent: ext, page: p, len: length.value });
  }

  function jumpOffset(): void {
    const ext = Math.max(1, Number.parseInt(extentInput.value, 10) || 1);
    const raw = offsetInput.value.trim() || '0';
    readAt({ extent: ext, offset: raw, len: length.value });
  }

  function jumpPrev(): void {
    const cur = dump.value;
    const ext = cur ? cur.extent : 1;
    const step = length.value;
    const nextOff = cur ? Math.max(0, cur.offset - step) : 0;
    readAt({ extent: ext, offset: `0x${nextOff.toString(16)}`, len: length.value });
  }

  function jumpNext(): void {
    const cur = dump.value;
    const ext = cur ? cur.extent : 1;
    const step = length.value;
    const nextOff = cur ? cur.offset + step : 0;
    readAt({ extent: ext, offset: `0x${nextOff.toString(16)}`, len: length.value });
  }

  function setLength(nextLen: number): void {
    length.value = nextLen;
    const cur = dump.value;
    if (cur) {
      readAt({ extent: cur.extent, offset: cur.offset_hex, len: nextLen });
    } else {
      void fetchHex({ len: nextLen });
    }
  }

  function togglePhotoMode(): void {
    photoMode.value = !photoMode.value;
  }

  async function copyReport(): Promise<void> {
    const d = dump.value;
    if (!d?.text) return;
    // 没带失败记录、应答也没有 source（老后端）时照旧只复制后端给的原文。
    const head = failureId.value || d.source ? [`数据来源：${sourceText(d)}`, ...(d.note ? [`说明：${d.note}`] : []), ''].join('\n') : '';
    await ui.copy(head + d.text, '已复制完整二进制 Hex 诊断文本');
  }

  return {
    dbnum,
    title,
    errorReason,
    extentInput,
    pageInput,
    offsetInput,
    length,
    photoMode,
    loading,
    needLogin,
    err,
    dump,
    failureId,
    view,
    openHex,
    resetForTarget,
    closeHex,
    fetchHex,
    jumpAuto,
    jumpHeader,
    jumpPage,
    jumpOffset,
    jumpPrev,
    jumpNext,
    setLength,
    setView,
    togglePhotoMode,
    copyReport,
  };
});
