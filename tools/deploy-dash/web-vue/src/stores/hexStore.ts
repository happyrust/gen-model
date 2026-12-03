// 数据库原始二进制 Hex 诊断弹窗状态与接口调用：支持按报错位置自动定位、按 (extent, page) 或偏移翻页、拍照大字对比模式与完整诊断文本复制。
import { defineStore } from 'pinia';
import { ref, shallowRef } from 'vue';
import { errWhy } from '../domain/status.js';
import { api, isStale, type ApiData, type ApiError } from '../services/apiClient';
import { useFleetStore } from './fleetStore';
import { useUiStore } from './uiStore';

export interface HexLine {
  offset: number;
  offset_hex: string;
  hex: string;
  ascii: string;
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
  first_words_be: string[];
  slice_sha256: string;
  auto_located_from: string | null;
  error_reason: string | null;
  lines: HexLine[];
  text: string;
}

export interface OpenHexOpts {
  dbnum: number;
  title?: string;
  errorReason?: string;
  extent?: number;
  page?: number;
  offset?: string;
  length?: number;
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

  const loading = ref(false);
  const needLogin = ref(false);
  const err = ref('');
  const dump = shallowRef<DbHexDump | null>(null);

  let reads = 0;

  async function fetchHex(opts: { extent?: number; page?: number; offset?: string; len?: number } = {}): Promise<void> {
    if (!(dbnum.value > 0)) return;
    const mine = ++reads;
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

    let res: ApiData = null;
    let fail: ApiError | null = null;
    try {
      res = await api(`/v1/db-hex?${qs.toString()}`, { silentAuth: true });
    } catch (e) {
      if (isStale(e)) return;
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
    length.value = opts.length || 512;
    dump.value = null;
    err.value = '';
    needLogin.value = false;
    extentInput.value = String(opts.extent ?? 1);
    pageInput.value = opts.page != null ? String(opts.page) : '0';
    offsetInput.value = opts.offset || '0x00000000';

    ui.popClose(false);
    ui.showModal('binary-hex-modal', '#hex-copy-btn');
    void fetchHex({
      extent: opts.extent,
      page: opts.page,
      offset: opts.offset,
      len: length.value,
    });
  }

  function closeHex(): void {
    ui.hideModal('binary-hex-modal');
  }

  function jumpAuto(): void {
    void fetchHex({ len: length.value });
  }

  function jumpHeader(): void {
    void fetchHex({ extent: 1, page: 0, len: length.value });
  }

  function jumpPage(): void {
    const ext = Math.max(1, Number.parseInt(extentInput.value, 10) || 1);
    const p = Math.max(0, Number.parseInt(pageInput.value, 10) || 0);
    void fetchHex({ extent: ext, page: p, len: length.value });
  }

  function jumpOffset(): void {
    const ext = Math.max(1, Number.parseInt(extentInput.value, 10) || 1);
    const raw = offsetInput.value.trim() || '0';
    void fetchHex({ extent: ext, offset: raw, len: length.value });
  }

  function jumpPrev(): void {
    const cur = dump.value;
    const ext = cur ? cur.extent : 1;
    const step = length.value;
    const nextOff = cur ? Math.max(0, cur.offset - step) : 0;
    void fetchHex({ extent: ext, offset: `0x${nextOff.toString(16)}`, len: length.value });
  }

  function jumpNext(): void {
    const cur = dump.value;
    const ext = cur ? cur.extent : 1;
    const step = length.value;
    const nextOff = cur ? cur.offset + step : 0;
    void fetchHex({ extent: ext, offset: `0x${nextOff.toString(16)}`, len: length.value });
  }

  function setLength(nextLen: number): void {
    length.value = nextLen;
    const cur = dump.value;
    if (cur) {
      void fetchHex({ extent: cur.extent, offset: cur.offset_hex, len: nextLen });
    } else {
      void fetchHex({ len: nextLen });
    }
  }

  function togglePhotoMode(): void {
    photoMode.value = !photoMode.value;
  }

  async function copyReport(): Promise<void> {
    if (!dump.value?.text) return;
    await ui.copy(dump.value.text, '已复制完整二进制 Hex 诊断文本');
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
    openHex,
    closeHex,
    fetchHex,
    jumpAuto,
    jumpHeader,
    jumpPage,
    jumpOffset,
    jumpPrev,
    jumpNext,
    setLength,
    togglePhotoMode,
    copyReport,
  };
});
