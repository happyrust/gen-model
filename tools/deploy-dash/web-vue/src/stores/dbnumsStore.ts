// 「设计库」页：库列表、搜索、表头排序、勾选、生成模型前的房间门禁、一键初始化和生成所选库的模型。
// 接替旧分片 d-dbnums.js，以及 c1-core.js 里的 dbnumsList、selectedDbnums 两个顶层变量。
// 门禁、勾选数、两个按钮和全选框都是算出来的：旧的 syncDbnumSel / syncRoomGate 在状态、列表、勾选变化时手动重画，这里跟着数据自己变。
import { defineStore } from 'pinia';
import { computed, reactive, ref, shallowRef } from 'vue';
import { compareDbnums, isDesignDb, roomGateText, uninitializedDbnums } from '../domain/dbnums.js';
import { errWhy, roomBusy } from '../domain/status.js';
import { api, type ApiData, type ApiError } from '../services/apiClient';
import { useFleetStore } from './fleetStore';
import { guarded } from './guarded';
import { useJobsStore } from './jobsStore';
import { useStatusStore } from './statusStore';
import { useUiStore } from './uiStore';

/** 单次初始化或生成最多带多少个库（和代理那边的上限一样） */
export const MAX_DBNUMS = 2000;

/** 表头能排的几列 */
export type DbnumSortKey = 'dbnum' | 'type' | 'name' | 'size' | 'model';

/** 设计库页顶上的房间门禁那一块和下面那句说明 */
export interface DbnumGate {
  shown: boolean;
  /** 初始化未通过：标红 */
  bad: boolean;
  /** 有缺口：标黄，给出「已知悉缺口」的勾 */
  warn: boolean;
  text: string;
  allowShown: boolean;
  /** 一趟重新初始化正在做：再点后端也不收，按钮收起来 */
  rebuildHidden: boolean;
  note: string;
}

/** 置灰的按钮：off 为真时写 aria-disabled，tip 是悬停提示（空串就是没有） */
export interface DbnumButton {
  off: boolean;
  tip: string;
}

export const useDbnumsStore = defineStore('dbnums', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const status = useStatusStore();

  /** 库列表（GET /v1/dbnums 的 dbnums，含元件库、系统库；页面只列设计库） */
  const list = shallowRef<ApiData[]>([]);
  /** 读不到列表时的原因。和旧实现一样切换目标时不清，下一次读到才换掉 */
  const err = ref('');
  /** 读过一次以后为真；之前表里写「正在读取…」 */
  const loaded = ref(false);
  /** 搜索框里的字（跟着输入框的 input 事件改） */
  const query = ref('');
  const sort = reactive<{ key: DbnumSortKey; desc: boolean }>({ key: 'dbnum', desc: false });
  /** 勾选的库号，次序是勾的先后：生成模型时请求里的库号就是这个次序 */
  const selected = ref(new Set<number>());
  /** 「已知悉房间模型缺口，允许继续生成模型」那个勾 */
  const allowDegraded = ref(false);

  const design = computed(() => list.value.filter(isDesignDb));
  /** 表里这一屏要列的库：设计库里库号或名称带着搜索词的，按表头选的列排 */
  const rows = computed(() => {
    const q = query.value.trim().toLowerCase();
    return design.value
      .filter((d) => !q || String(d.dbnum).includes(q) || String(d.name || '').toLowerCase().includes(q))
      .slice()
      .sort((a, b) => compareDbnums(a, b, sort.key, sort.desc));
  });

  const backend = computed<ApiData | null>(() => (status.lastStatus && status.lastStatus.backend) || null);
  /** 挡住生成的原因；放行是空串 */
  const gateText = computed<string>(() => roomGateText(backend.value, allowDegraded.value));
  const gate = computed<DbnumGate>(() => {
    const b = backend.value;
    const st: string = (b && b.room_status) || '';
    // 在忙（含一趟重新初始化还没收尾）时只说「正在初始化」：不标红、也不给「忽略缺口」的勾
    const busy: boolean = roomBusy(b);
    const degraded = st === 'degraded' && !busy;
    const hard = busy || st === 'blocked';
    return {
      shown: hard || degraded,
      bad: st === 'blocked' && !busy,
      warn: degraded,
      text: gateText.value || (degraded ? '房间参照模型存在缺口。勾选确认后可以继续生成。' : ''),
      allowShown: degraded,
      rebuildHidden: !!(b && b.room_reinit && b.room_reinit.state === 'running'),
      note: st === 'disabled' ? '本站点没有启用房间计算，生成模型时不算房间关系。' : '生成模型时会自动计算房间关系。'
    };
  });

  const selCount = computed(() => selected.value.size);
  /** 勾选数那一句；超过上限时标红 */
  const selText = computed(() => {
    const n = selCount.value;
    return n > MAX_DBNUMS ? `已选 ${n} 个库（单次上限 2000）` : n ? `已选 ${n} 个库` : '';
  });
  const selOver = computed(() => selCount.value > MAX_DBNUMS);
  /** 「生成所选库的模型…」 */
  const runBtn = computed<DbnumButton>(() => {
    const n = selCount.value;
    const g = gateText.value;
    return {
      off: n === 0 || n > MAX_DBNUMS || !!g,
      tip: n === 0 ? '先勾选至少一个库' : n > MAX_DBNUMS ? '单次最多 2000 个库，请取消多余勾选' : g
    };
  });
  /** 「一键初始化全部…」：不用勾选，带上全部还没初始化的设计库；元件库、系统库不算也不占名额 */
  const initAllBtn = computed<DbnumButton & { text: string }>(() => {
    const total = design.value.length;
    const targets = design.value.filter((d) => !d.initialized).length;
    const g = gateText.value;
    const why = !total
      ? '暂无可初始化的设计库'
      : !targets
        ? '全部设计库均已初始化'
        : targets > MAX_DBNUMS
          ? '单次最多 2000 个库，请分批勾选初始化'
          : g;
    return {
      text: targets ? `一键初始化全部 (${targets})…` : '一键初始化全部…',
      off: !targets || targets > MAX_DBNUMS || !!g,
      tip: why || '无需勾选，将全部未初始化的设计库排入初始化队列'
    };
  });
  /** 全选框：只看表里这一屏列出来的库 */
  const allBox = computed(() => {
    const r = rows.value;
    const sel = r.filter((d) => selected.value.has(d.dbnum)).length;
    return { checked: r.length > 0 && sel === r.length, indeterminate: sel > 0 && sel < r.length, disabled: r.length === 0 };
  });

  async function loadDbnums(): Promise<void> {
    await guarded(async () => {
      const res = await api('/v1/dbnums');
      list.value = res.dbnums || [];
      err.value = '';
      loaded.value = true;
      // 列表里已经没有的库不再算勾选
      const have = new Set(list.value.map((d) => d.dbnum));
      for (const n of [...selected.value]) if (!have.has(n)) selected.value.delete(n);
    }, (e) => {
      const er = e as ApiError;
      // 没登录：已经弹了登录框，表里保持原样
      if (er && er.status === 401) return;
      err.value = errWhy(er, fleet.activeBase, fleet.pageHost);
      loaded.value = true;
    });
  }

  /** 点表头：换一列按正向排，同一列再点一次反向 */
  function sortBy(key: DbnumSortKey): void {
    if (sort.key === key) sort.desc = !sort.desc;
    else {
      sort.key = key;
      sort.desc = false;
    }
  }

  /** 勾上或取消一个库；on 不给就是反过来 */
  function toggle(dbnum: number, on?: boolean): void {
    const d = list.value.find((x) => String(x.dbnum) === String(dbnum));
    if (!d) return;
    const want = on === undefined ? !selected.value.has(d.dbnum) : on;
    if (want) selected.value.add(d.dbnum);
    else selected.value.delete(d.dbnum);
  }

  /** 全选框：只管表里这一屏列出来的库（搜索筛掉的不动） */
  function toggleAll(on: boolean): void {
    for (const d of rows.value) {
      if (on) selected.value.add(d.dbnum);
      else selected.value.delete(d.dbnum);
    }
  }

  /** 门禁挡着时说一声：未通过用红色，其余黄色 */
  function gateToast(g: string): void {
    ui.toast(g, g.indexOf('未通过') >= 0 ? 'bad' : 'warn');
  }
  /** 有缺口、勾了「已知悉」时，请求里带上 allow_degraded_rooms */
  function initArgs(arr: number[]): Record<string, unknown> {
    const b = backend.value;
    const args: Record<string, unknown> = { dbnums: arr };
    if (b && b.room_status === 'degraded' && allowDegraded.value) args.allow_degraded_rooms = true;
    return args;
  }

  /** 「一键初始化全部…」：全部还没初始化的设计库排进初始化队列，做成以后到增量任务页 */
  async function triggerInitAll(): Promise<void> {
    const all = design.value;
    const arr: number[] = uninitializedDbnums(list.value);
    if (!all.length) {
      ui.toast('当前没有可初始化的设计库', 'bad');
      return;
    }
    if (!arr.length) {
      ui.toast('全部设计库均已初始化，无需重复入队', 'ok');
      return;
    }
    if (arr.length > MAX_DBNUMS) {
      ui.toast(`单次最多初始化 2000 个库（当前待初始化 ${arr.length} 个），请分批勾选`, 'bad');
      return;
    }
    const g = gateText.value;
    if (g) { gateToast(g); return; }
    const doneCount = all.length - arr.length;
    const skipNote = doneCount > 0 ? `（已跳过 ${doneCount} 个已生成的库）` : '';
    const ok = await ui.askConfirm({
      title: `一键初始化全部 ${arr.length} 个设计库？`,
      body: `将以下全部未初始化设计库排入初始化队列${skipNote}：\n库号：` + arr.slice(0, 40).join('、') + (arr.length > 40 ? ` 等 ${arr.length} 个` : '') + '\n生成模型时会自动计算房间关系。',
      okLabel: '全部入队初始化'
    });
    if (!ok) return;
    const res = await useJobsStore().runJob('init', initArgs(arr), true);
    if (res) ui.switchView('queue');
  }

  /** 「生成所选库的模型…」：勾选的库按勾的先后下一个初始化任务，做成以后回到概览 */
  async function triggerGenerate(): Promise<void> {
    const arr = [...selected.value];
    if (arr.length < 1) {
      ui.toast('请先勾选至少 1 个设计库', 'bad');
      return;
    }
    if (arr.length > MAX_DBNUMS) {
      ui.toast(`单次最多生成 2000 个库的模型（当前已选 ${arr.length} 个），请取消部分勾选后再试`, 'bad');
      return;
    }
    const g = gateText.value;
    if (g) { gateToast(g); return; }
    // 确认框里的库号按库号排，请求里的还是勾的先后
    const shown = arr.slice().sort((a, b) => a - b);
    const ok = await ui.askConfirm({
      title: `生成 ${arr.length} 个库的模型？`,
      body: '库号：' + shown.slice(0, 40).join('、') + (shown.length > 40 ? ` 等 ${shown.length} 个` : '') + '\n生成模型时会自动计算房间关系。',
      okLabel: '开始生成'
    });
    if (!ok) return;
    const res = await useJobsStore().runJob('init', initArgs(arr), true);
    if (res) ui.switchView('overview');
  }

  /** 切换目标时（S4）：旧目标的库列表和勾选不再算；搜索词、排序和那个勾留着 */
  function resetForTarget(): void {
    selected.value = new Set();
    list.value = [];
    loaded.value = false;
  }
  /** 切换目标以后：正看着这一页就重读 */
  function afterSwitch(): void {
    if (ui.curView === 'dbnums') void loadDbnums();
  }

  return {
    list, err, loaded, query, sort, selected, allowDegraded,
    design, rows, gateText, gate, selCount, selText, selOver, runBtn, initAllBtn, allBox,
    loadDbnums, sortBy, toggle, toggleAll, triggerInitAll, triggerGenerate,
    resetForTarget, afterSwitch
  };
});
