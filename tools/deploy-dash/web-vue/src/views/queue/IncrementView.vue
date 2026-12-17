<script setup lang="ts">
import { computed, onScopeDispose, ref, shallowRef, watch } from 'vue';

import { readDesignDbs, readIncrement, type Query, type Report } from '../../stores/incrementView';
import { nameCategoryWord, nameRefText, type NameBatch } from '../../stores/nameDiffModel';
import { useFleetStore } from '../../stores/fleetStore';

type Batch = Omit<NameBatch, 'at'>;
const applied = (b: Batch) => b.applied ?? b.ok;
const props = defineProps<{ dbnums: number[]; batches: Batch[]; initialDb?: number }>();
const db = ref(String(props.initialDb ?? props.batches.find(applied)?.dbnum ?? props.dbnums[0] ?? ''));
const site = ref('');
const since = ref('');
const until = ref('');
const batch = shallowRef<Batch>();
const manualWindow = ref(false);
const byName = ref(false);
const unitsByRef = ref(false);
const ignoreRoundoff = ref(false);
const byUnit = computed({
  get: () => byName.value || unitsByRef.value,
  set: (checked: boolean) => { if (!byName.value) unitsByRef.value = checked; },
});
const busy = ref(false);
const error = ref('');
const result = shallowRef<Report>();
const sites = shallowRef<Report['sites']>([]);
const page = ref(0);
const batchOptions = computed(() => props.batches.filter((b) => applied(b) && b.dbnum === Number(db.value)));
const following = computed(() => byName.value && !manualWindow.value && !since.value && !until.value);
const latest = computed(() => batchOptions.value.reduce<Batch | undefined>(
  (last, b) => !last || b.to > last.to ? b : last, undefined,
));
// 列表可能迟到或淘汰旧任务。只跟随更晚的入库窗口，保留手选范围和已解析的分页会话。
function followLatest() {
  const next = latest.value;
  if (!following.value || !next || (batch.value && next.to <= batch.value.to)) return false;
  batch.value = next;
  return true;
}
const fallback = { added: '目标会话新增', deleted: '目标会话已删除', modified: '未提供变化明细' };
const limit = 100;
let serial = 0;
// 第一次切换还未返回时，再次切换也要沿用已经确认的会话对。
let windowPair: Pick<Report, 'a' | 'b'> | undefined;
let controller: AbortController | undefined;
function clear() {
  serial++;
  controller?.abort();
  busy.value = false;
  result.value = undefined;
  windowPair = undefined;
  page.value = 0;
  error.value = '';
}
onScopeDispose(clear);
watch(db, () => {
  site.value = '';
  sites.value = [];
  batch.value = undefined;
  manualWindow.value = false;
  clear();
}, { flush: 'sync' });
watch([site, since, until], clear, { flush: 'sync' });
watch(latest, () => {
  if ((busy.value || result.value || error.value) && followLatest()) void load();
});
watch([byName, unitsByRef], () => {
  if (!byName.value) ignoreRoundoff.value = false;
  if (db.value) void load(0, windowPair);
}, { flush: 'sync' });

const fleet = useFleetStore();
const projectDbs = shallowRef<number[]>([]);
const options = computed(() => [...new Set([...props.dbnums, ...projectDbs.value])].sort((a, b) => a - b));
watch(() => fleet.epoch, async (_, __, onCleanup) => {
  projectDbs.value = [];
  const request = new AbortController();
  onCleanup(() => request.abort());
  try {
    const values = await readDesignDbs(request.signal);
    if (!request.signal.aborted) projectDbs.value = values;
  } catch { /* 仍可选最近的批次库或手填库号。 */ }
}, { immediate: true });
watch(() => fleet.epoch, () => {
  clear();
  db.value = '';
  site.value = '';
  sites.value = [];
  batch.value = undefined;
  manualWindow.value = false;
}, { flush: 'sync' });
function formatTime(value: string | null) {
  return value ? new Date(value).toLocaleString('zh-CN', { hour12: false }) : '保存时间未知';
}
function chooseBatch(event: Event) {
  const key = (event.target as HTMLSelectElement).value;
  manualWindow.value = key !== 'auto';
  batch.value = batchOptions.value.find(b => b.key === key);
  since.value = '';
  until.value = '';
  sites.value = [];
  void load();
}
function changeTime() {
  batch.value = undefined;
  manualWindow.value = false;
  sites.value = [];
}
async function load(cursor = 0, pinned?: Pick<Report, 'a' | 'b'>) {
  if (!cursor && followLatest()) pinned = undefined;
  clear();
  windowPair = pinned;
  if (!/^[1-9][0-9]*$/.test(db.value.trim()) || Number(db.value) > 0xffffffff) {
    error.value = '请选择或输入有效的 DB 号';
    return;
  }
  const query: Query = { dbnum: Number(db.value), by_name: byName.value, by_unit: byUnit.value, limit, cursor };
  if (byName.value && ignoreRoundoff.value) query.ignore_coordinate_roundoff = true;
  if (site.value.trim()) query.site = site.value.trim();
  if (pinned && pinned.a != null && pinned.b != null) {
    query.a = pinned.a;
    query.b = pinned.b;
  } else if (batch.value) {
    if (manualWindow.value && !batchOptions.value.some(b => b.key === batch.value?.key)) {
      error.value = '所选批次已移出列表，请重新选择';
      return;
    }
    query.from = batch.value.from;
    query.b = batch.value.to;
  } else {
    if ([since.value, until.value].some(v => v && !Number.isFinite(new Date(v).getTime()))) {
      error.value = '请填写有效的保存时间';
      return;
    }
    if (since.value && until.value && new Date(since.value) >= new Date(until.value)) {
      error.value = '开始时间必须早于结束时间';
      return;
    }
    if (since.value) query.since = new Date(since.value).toISOString();
    if (until.value) query.until = new Date(until.value).toISOString();
  }
  const request = serial;
  busy.value = true;
  controller = new AbortController();
  try {
    const data = await readIncrement(query, controller.signal);
    if (request !== serial) return;
    const hidden = data.hidden_coordinate_roundoff;
    if (query.ignore_coordinate_roundoff
      ? hidden == null || !Number.isSafeInteger(hidden) || hidden < 0
      : hidden != null) {
      throw new Error('坐标尾差筛选未生效，请检查服务版本或取消勾选');
    }
    if (data.dbnum !== query.dbnum || data.by_name !== byName.value || data.by_unit !== byUnit.value
      || (query.a != null && data.a !== query.a) || (query.b != null && data.b !== query.b)
      || (query.from != null && !(data.a != null && data.a > 0 && data.a < Number(query.from)))
      || !Array.isArray(data.items) || !Array.isArray(data.sites) || !Array.isArray(data.warnings)) {
      throw new Error('结果与筛选条件不一致，请重新查询或检查服务版本');
    }
    result.value = data;
    windowPair = { a: data.a, b: data.b };
    sites.value = data.sites;
    page.value = cursor;
  } catch (e) {
    if (request === serial) error.value = e instanceof Error ? e.message : '无法读取增量，请检查服务版本和连接';
  } finally {
    if (request === serial) busy.value = false;
  }
}
</script>

<template>
  <section class="iv" aria-label="增量筛选">
    <form class="iv-filters" @submit.prevent="load()">
      <label>DB 号
        <input v-model="db" list="iv-dbs" inputmode="numeric" placeholder="输入库号" required>
        <datalist id="iv-dbs"><option v-for="n in options" :key="n" :value="n" /></datalist>
      </label>
      <label>SITE 节点
        <input v-model="site" list="iv-sites" placeholder="全部 · 名称或参考号">
        <datalist id="iv-sites">
          <template v-for="s in sites" :key="s.refno">
            <option v-if="s.paired_refno" :value="s.name">同名两端 {{ s.paired_refno }} → {{ s.refno }}</option>
            <option :value="s.refno">{{ s.previous_name ? s.previous_name + ' → ' : '' }}{{ s.name }}</option>
          </template>
        </datalist>
      </label>
      <label>保存窗口
        <select :value="since || until ? 'time' : following ? 'auto' : batch?.key ?? ''" @change="chooseBatch">
          <option value="">最近一次保存</option>
          <option v-if="byName" value="auto">跟随最近已入库批次{{ following ? (batch ? ` · ${batch.from} – ${batch.to}` : ' · 暂用最近一次保存') : '' }}</option>
          <option v-if="since || until" disabled value="time">自选时间</option>
          <option v-for="b in batchOptions" :key="b.key" :value="b.key">批次 {{ b.from }} – {{ b.to }}{{ b.ok ? '' : ' · 数据已入库，任务部分完成' }}</option>
        </select>
      </label>
      <label>开始时间（含）<input v-model="since" type="datetime-local" @input="changeTime"></label>
      <label>结束时间（不含）<input v-model="until" type="datetime-local" @input="changeTime"></label>
      <label class="iv-check"><input v-model="byName" type="checkbox">按名称</label>
      <label class="iv-check"><input v-model="byUnit" :disabled="byName" type="checkbox">按最小交付单元查看</label>
      <label v-if="byName" class="iv-check" data-tip="仅隐藏坐标末位差异，保留尺寸和方向变化"><input v-model="ignoreRoundoff" type="checkbox" @change="load(0, windowPair)">忽略坐标尾差</label>
      <button class="iv-go" :disabled="busy" type="submit">查询</button>
    </form>
    <p class="iv-hint">{{ byName ? '按名称只列变化单元，隐藏纯换号。' : byUnit ? '按参考号汇总到最近的交付单元。' : '每个变化构件一行。' }}两端 SITE 均可命中，时间按本地时区填写。</p>
    <p v-if="busy" role="status">正在读取历史会话并比较…</p>
    <p v-else-if="error" class="iv-error" role="alert">{{ error }}</p>
    <template v-else-if="result">
      <div class="iv-summary" role="status">
        <strong>DB {{ result.dbnum }} · {{ result.total }} 个{{ result.by_unit ? '交付单元' : '构件' }}</strong>
        <span class="added">新增 {{ result.added }}</span><span class="modified">修改 {{ result.modified }}</span><span class="deleted">删除 {{ result.deleted }}</span>
        <span>{{ [
          result.hidden_renumbered && `已隐藏纯换号 ${result.hidden_renumbered} 条`,
          result.hidden_coordinate_roundoff != null && `已隐藏坐标尾差 ${result.hidden_coordinate_roundoff} 条`,
          result.unassigned && `未归属单元 ${result.unassigned} 条`
        ].filter(Boolean).join('　') }}</span>
        <div v-if="result.total > limit" class="iv-pager">
          <button type="button" :disabled="page === 0" @click="load(Math.max(0, page - limit), windowPair)">上一页</button>
          <span>{{ page + 1 }} – {{ page + result.items.length }} / {{ result.total }}</span>
          <button type="button" :disabled="result.next_cursor == null" @click="load(result.next_cursor ?? 0, windowPair)">下一页</button>
        </div>
      </div>
      <p v-if="result.a != null" class="iv-hint">会话 {{ result.a }} → {{ result.b }} · {{ formatTime(result.first_save) }} – {{ formatTime(result.last_save) }}</p>
      <p v-for="(w, i) in result.warnings" :key="i" class="iv-warn">{{ w }}</p>
      <p v-if="!result.total">{{ result.a == null ? '所选范围没有可比较的保存记录' : result.hidden_coordinate_roundoff ? '仅有坐标尾差，取消勾选可查看' : '当前条件下没有净变化' }}</p>
      <div v-else class="iv-table">
        <table>
          <thead><tr><th>变化</th><th>{{ byUnit ? '交付单元' : '构件' }}</th><th>参考号</th><th>变化原因</th></tr></thead>
          <tbody>
            <tr v-for="row in result.items" :key="[row.category, row.noun, row.old_refno, row.new_refno, row.name].join('|')">
              <td :class="row.category">{{ nameCategoryWord(row.category) }}</td>
              <td><strong>{{ row.name || '未命名' }}</strong> {{ row.noun }}</td>
              <td>{{ nameRefText({ ...row, renumbered: row.old_refno !== row.new_refno }) }}</td>
              <td class="iv-reasons">{{ row.reasons.join('\n') || fallback[row.category] }}</td>
            </tr>
          </tbody>
        </table>
      </div>
    </template>
  </section>
</template>
