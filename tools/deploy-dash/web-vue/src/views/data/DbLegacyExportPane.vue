<script setup lang="ts">
import { computed, onUnmounted, ref, shallowRef, watch } from 'vue';
import { storeToRefs } from 'pinia';
import { useDataStore } from '../../stores/dataStore';
import { useFleetStore } from '../../stores/fleetStore';
import { useDbLegacyExportStore, type Plan, type Report, type Row } from '../../stores/dbLegacyExportStore';

const data = useDataStore();
const fleet = useFleetStore();
const legacy = useDbLegacyExportStore();
const { supported, writable } = storeToRefs(legacy);
const phases = { checking: '复核来源与清单', staging: '读取、转换与暂存', committing: '事务替换', verifying: '独立回读对账', cleanup: '清理暂存', finished: '已结束' };
const commits = { not_started: '未提交', committed: '业务已提交', rolled_back: '业务已回滚', unknown: '提交结果未知，禁止重做' };
const states = { pending: '等待中', running: '执行中', succeeded: '已完成', failed: '失败', cancelled: '已取消' };
const format = (v: number | null) => v == null ? '未知' : v.toLocaleString('zh-CN');
const form = ref<HTMLFormElement>();
const inputs = [
  ['host', '主机', 'text'], ['port', '端口', 'number'], ['ns', '命名空间', 'text'],
  ['db', '数据库名', 'text'], ['user', '库级 OWNER 账号', 'text'], ['password', '密码', 'password']
];
const backup = ref(false);
const paused = ref(false);
const recoveryId = ref<number>();
const plan = shallowRef<Plan | null>(null);
const report = shallowRef<Report | null>(null);

const busy = ref('');
const error = ref('');
const pollError = ref('');
const cancelling = ref(false);
const active = computed(() => report.value?.state === 'running' || report.value?.state === 'pending');
const canStart = computed(() => writable.value && plan.value?.writable && backup.value && paused.value && !active.value);
const canCancel = computed(() => report.value?.phase === 'checking' || report.value?.phase === 'staging');
const rows = computed(() => plan.value?.tables ?? report.value?.tables ?? []);
const groups = computed(() => {
  const grouped = new Map<string, Row[]>();
  for (const row of rows.value) {
    if (!grouped.has(row.group)) grouped.set(row.group, []);
    grouped.get(row.group)!.push(row);
  }
  return Array.from(grouped, ([label, items]) => ({ label, items }));
});
const done = computed(() => rows.value.reduce((n, r) => n + r.staged, 0));
const cleanup = computed(() => rows.value.reduce((n, r) => n + r.target_count, 0));
const total = computed(() => rows.value.some(r => r.total == null)
  ? null : rows.value.reduce((n, r) => n + (r.total ?? 0), 0));
const percent = computed(() => {
  if (report.value?.state === 'succeeded' || report.value?.verified) return 100;
  if (report.value?.phase === 'verifying') {
    const count = rows.value.reduce((n, t) => n + t.generated + t.inserted, 0);
    const checked = rows.value.reduce((n, t) => n + t.verified, 0);
    return count ? Math.min(99, 80 + Math.floor(20 * checked / count)) : undefined;
  }
  if (!total.value) return undefined;
  return Math.min(80, Math.floor(done.value * 80 / total.value));
});

let timer: ReturnType<typeof setTimeout> | undefined;
let generation = 0;
let confirming = false;
let disposed = false;
const epoch = fleet.epoch;
function current(g: number) {
  return !disposed && g === generation && fleet.epoch === epoch && supported.value;
}
function invalidate() {
  ++generation;
  clearTimeout(timer);
  if (confirming) data.settleAsk(false);
  confirming = false;
}
onUnmounted(() => {
  disposed = true;
  invalidate();
});

async function refresh(id?: number) {
  clearTimeout(timer);
  const g = ++generation;
  try {
    const next = await legacy.progress(id);
    if (!current(g)) return;
    report.value = next;
    if (next?.cleanup_pending) recoveryId.value = next.job_id;
    pollError.value = '';
    if (!active.value) {
      cancelling.value = false;
    }
  } catch (e) {
    if (!current(g) || legacy.isStale(e)) return;
    if (id != null && (e as { status?: number })?.status === 404) {
      report.value = null;
      cancelling.value = false;
    }
    pollError.value = '无法读取导出进度：' + (e instanceof Error ? e.message : String(e));
  } finally {
    if (current(g) && active.value) {
      timer = setTimeout(() => void refresh(report.value?.job_id), pollError.value ? 5000 : 1000);
    }
  }
}

watch(supported, enabled => {
  invalidate();
  plan.value = null;
  report.value = null;
  backup.value = paused.value = false;
  cancelling.value = false;
  if (enabled) void refresh();
}, { immediate: true });

async function action(label: string, fn: (g: number) => Promise<void>) {
  if (busy.value || !supported.value) return;
  busy.value = label;
  error.value = '';
  const g = generation;
  try {
    await fn(g);
  } catch (e) {
    if (current(g) && !legacy.isStale(e)) error.value = e instanceof Error ? e.message : String(e);
  } finally {
    busy.value = '';
  }
}

function resetPlan() {
  if (active.value || busy.value) return;
  invalidate();
  backup.value = paused.value = false;
  plan.value = null;
  error.value = '';
}
function preview() {
  if (active.value || busy.value) return;
  resetPlan();
  report.value = null;
  pollError.value = '';
  void action('正在核对两库清单、完成证据与记录摘要，大库请耐心等待…', async g => {
    const result = await legacy.preview(form.value!);
    if (current(g)) plan.value = result;
  });
}

async function confirmWrite(title: string, lines: string[], warning: string, label: string) {
  confirming = true;
  data.touchWrite();
  try {
    return await data.askWrite(title, lines, warning, false, label, plan.value?.target ?? report.value?.target);
  } finally {
    confirming = false;
  }
}

function start() {
  const p = plan.value;
  if (!p || !canStart.value || busy.value) return;
  void action('等待确认…', async g => {
    const ok = await confirmWrite(p.trial ? '确认空白隔离库试导' : '确认旧库全量镜像',
      p.tables.map(r => `${r.group} / ${r.name} · 清理 ${format(r.target_count)} 行，新库 ${format(r.total)} 行`),
      `来源：${p.source}。替换清单内 ${p.tables.length} 张表、清理 ${format(cleanup.value)} 行，旧库独有记录也会删除。自动补写世界盒、变换和烘焙实例信息。提交后不可撤销。` +
      (p.trial ? '证据不足，只允许空白隔离库试导，不算正式验收。' : ''),
      p.trial ? '确认仅试导' : '确认清理并镜像');
    if (!ok || !current(g) || p !== plan.value || !canStart.value) return;
    busy.value = '正在提交镜像任务…';
    data.touchWrite();
    const id = await legacy.start(p, backup.value, paused.value);
    if (!current(g)) return;
    plan.value = null;
    report.value = { job_id: id, trial: p.trial, digest: p.digest, state: 'running', message: '', tables: p.tables,
      source: p.source, target: p.target, phase: 'checking', verified: false, commit: 'not_started', cleanup_pending: false };
    await refresh(id);
  });
}

function recover() {
  const id = recoveryId.value;
  if (!id || !Number.isSafeInteger(id) || id < 1 || !writable.value || active.value || busy.value || !form.value?.reportValidity()) return;
  resetPlan();
  void action('等待确认…', async g => {
    const fields = new FormData(form.value!);
    const destination = ['host', 'port', 'ns', 'db'].map(k => String(fields.get(k))).join(' / ');
    confirming = true;
    data.touchWrite();
    const ok = await data.askWrite('核实镜像任务 #' + id, ['只核对原提交标记、回读和清理本任务暂存'],
      '不会重新导入或清理业务数据。请保持停写。', false, '核实并补清', destination).finally(() => { confirming = false; });
    if (!ok || !current(g) || !writable.value) {
      if (form.value) (form.value.elements.namedItem('password') as HTMLInputElement).value = '';
      return;
    }
    busy.value = '正在核实原任务…';
    const recovered = await legacy.recover(id, form.value!);
    if (current(g)) report.value = recovered;
  });
}
function cancel() {
  const id = report.value?.job_id;
  if (!id || !active.value || !canCancel.value || !writable.value || busy.value || cancelling.value) return;
  // 确认框打开期间暂停轮询，确认后仍由代理核实任务号和归属。
  invalidate();
  const request = generation;
  void action('等待确认…', async g => {
    const ok = await confirmWrite('确认取消旧库导出', [`任务 #${id}`],
      '仅在暂存阶段可取消。旧库事务一旦开始，就不能中断。', '确认取消导出');
    if (!ok || !current(g) || !writable.value || report.value?.job_id !== id) return;
    busy.value = '正在请求取消…';
    await legacy.cancel(id);
    if (current(g)) cancelling.value = true;
  }).finally(() => {
    if (current(request) && active.value && report.value?.job_id === id) void refresh(id);
  });
}
</script>

<template>
  <div id="db-legacy-export" class="db-query legacy-pane">
    <div v-if="!supported" class="db-banner warn" role="status">
      {{ fleet.agentInfo ? '当前代理不支持旧库导出，请升级代理。' : '正在读取代理能力…' }}
    </div>
    <template v-else>
      <div class="db-toolbar legacy-toolbar">
        <b>只读新库</b><span>{{ plan?.source ?? report?.source ?? data.targetText() }}</span>
        <span class="db-spacer"></span>
          <span class="tag-pill">全量镜像</span>
        <button v-if="!active" id="btn-legacy-preview" type="submit" form="legacy-target" class="btn-sm" :disabled="!!busy">检查并预览</button>
        <button v-if="active" id="btn-legacy-cancel" class="btn-sm" :disabled="!writable || !!busy || cancelling || !canCancel" @click="cancel">{{ cancelling ? '正在取消…' : '取消导出' }}</button>
        <button v-else id="btn-legacy-start" class="danger-solid" :disabled="!canStart || !!busy" @click="start">{{ plan?.trial ? '仅试导…' : '全量镜像…' }}</button>
      </div>
      <form v-if="!active" id="legacy-target" ref="form" autocomplete="off" @input="resetPlan" @submit.prevent="preview">
        <template v-if="!fleet.agentInfo?.mock">
          <p class="card-note legacy-note">连接独立旧库 · 使用库级 OWNER，仅限可信网络（HTTP）。密码随本次预览或核实发送，不保存。预览 15 分钟有效。</p>
          <div class="db-source-fields">
            <label v-for="[key, label, type] in inputs" :key="key">{{ label }}
              <input :name="key" :type="type" required :readonly="!!busy" :min="key === 'port' ? 1 : undefined" :max="key === 'port' ? 65535 : undefined" :autocomplete="key === 'password' ? 'new-password' : 'off'">
            </label>
          </div>
        </template>
      </form>
      <details v-if="!active && !fleet.agentInfo?.mock" class="legacy-note" :open="!!report?.cleanup_pending">
        <summary>上次提交中断或暂存未清理？</summary>
        <label>原任务号 <input v-model.number="recoveryId" type="number" min="1" :disabled="!!busy"></label>
        <button id="btn-legacy-recover" class="btn-sm" :disabled="!writable || !!busy || !recoveryId" @click="recover">重新授权核实</button>
        <p>请在上方填写原目标库连接。只核实原提交并补清暂存，不重复清库。</p>
      </details>
      <p v-if="plan || report?.target" class="legacy-note"><b>目标旧库：</b>{{ plan?.target ?? report?.target }}</p>
      <p class="card-note legacy-note">镜像属性、模型与房间，保留校审、人工纠正、控制记录、原有索引和函数。先暂存，再用一个事务替换，最后独立回读。</p>
      <div v-if="fleet.agentInfo?.mock" class="db-banner">模拟站点仅演示，不写入数据库。</div>
      <div v-if="plan && !plan.writable" class="db-banner warn">该站点只允许预览，不能写入。</div>
      <div v-else-if="!writable" class="card-note legacy-note">开始、核实或取消前，请进入写模式。</div>
      <div v-if="error || busy" class="db-banner" :class="{ warn: error }" role="status">{{ error || busy }}</div>
      <div v-if="pollError" class="db-banner warn">{{ pollError }} <button class="btn-sm" @click="refresh(report?.job_id)">重试</button></div>
      <div v-if="plan?.trial || report?.trial" class="db-banner warn">仅空白隔离库试导，不作为正式验收。{{ plan?.warnings.join('；') }}</div>
      <div v-if="report" class="legacy-status" role="status">
        <b>任务 #{{ report.job_id }} · {{ states[report.state] }} · {{ phases[report.phase] }}</b>
        <span>{{ commits[report.commit] }}{{ !active && report.cleanup_pending ? ' · 暂存待核实' : '' }}</span>
        <span>已暂存 {{ format(done) }} / {{ format(total) }} 行</span>
        <span v-if="report.commit === 'committed'">已核对 {{ format(rows.reduce((n, t) => n + t.verified, 0)) }} 行（含补值）</span>
        <progress aria-label="镜像进度" :value="percent" max="100"></progress>
        <span :class="{ 'db-banner warn': report.state === 'failed' }">{{ report.message }}</span>
      </div>
      <div v-if="plan" class="legacy-note">
        <div class="db-banner bad">全部 {{ rows.length }} 张表，旧库待清理 {{ format(cleanup) }} 行。范围内旧库独有记录也会删除。</div>
        <p>新库 {{ format(total) }} 行。世界盒、变换、烘焙实例信息的自动补值另计。</p>
        <div class="legacy-checks">
          <label><input id="legacy-backup" v-model="backup" type="checkbox" :disabled="!!busy"> {{ plan.trial ? '已确认目标是空白隔离库' : '已完成旧库备份' }}</label>
          <label><input id="legacy-paused" v-model="paused" type="checkbox" :disabled="!!busy"> 已暂停两库写入</label>
        </div>
      </div>
      <div v-if="rows.length" class="legacy-list">
        <table>
          <thead><tr>
            <th>表名</th><th>兼容字段</th><th>新库行数</th><th>{{ report ? '已清理' : '旧库待清理' }}</th>
            <template v-if="report"><th>已暂存</th><th>已导入</th><th>兼容补值</th><th>已核对</th><th>状态</th></template>
          </tr></thead>
          <tbody v-for="group in groups" :key="group.label">
            <tr><th scope="rowgroup" :colspan="report ? 9 : 4">{{ group.label }} · {{ group.items.length }}</th></tr>
            <tr v-for="row in group.items" :key="row.name">
              <td>{{ row.name }}</td><td>{{ row.fields.join('、') || (['aabb','trans'].includes(row.name) ? '原值及兼容值' : '保留原字段') }}</td>
              <td>{{ format(row.total) }}</td><td>{{ format(report ? row.cleared : row.target_count) }}</td>
              <template v-if="report">
                <td>{{ format(row.staged) }}</td><td>{{ format(row.inserted) }}</td><td>{{ format(row.generated) }}</td>
                <td>{{ format(row.verified) }}</td><td>{{ states[row.state] }}</td>
              </template>
            </tr>
          </tbody>
        </table>
      </div>
      <details v-if="plan && Object.keys(plan.excluded).length" class="legacy-note">
        <summary>保留不动的表（{{ Object.keys(plan.excluded).length }}）</summary>
        <div v-for="(reason, name) in plan.excluded" :key="name">{{ name }}：{{ reason }}</div>
      </details>
    </template>
  </div>
</template>
