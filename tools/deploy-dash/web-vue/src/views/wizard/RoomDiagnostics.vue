<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { linkedLibraries } from '../../domain/deployment';
import { depthSummary, describeEvidence } from '../../domain/roomRepair';
import { useDeploymentStore } from '../../stores/deploymentStore';
import { useStatusStore } from '../../stores/statusStore';
import { useRoomsStore } from '../../stores/roomsStore';
import { useRoomAuditStore } from '../../stores/roomAuditStore';
import { useLogStore } from '../../stores/logStore';

const emit = defineEmits<{ rules: [] }>();
const flow = useDeploymentStore();
const rooms = useRoomsStore();
const status = useStatusStore();
const summary = computed(() => {
  if (!flow.connected || status.connView.wrapStale) return '服务和工程状态待复查';
  const b = status.lastStatus?.backend;
  const missing = new Set<number>();
  for (const id of Array.isArray(b?.missing_files) ? b.missing_files : []) if (Number.isSafeInteger(id) && id > 0) missing.add(id);
  for (const text of [b?.essential_reason, b?.room_error, ...(Array.isArray(b?.room_problems) ? b.room_problems : [])]) {
    for (const m of String(text).matchAll(/(?:dbnum\s*=\s*|库\s*|DESI\s+)(\d+)/gi)) missing.add(Number(m[1]));
  }
  const issue = b?.status === 'degraded' || b?.degraded_sections?.length || b?.mdb_closure_status === 'degraded' ||
    b?.room_status === 'degraded' || missing.size;
  const blocked = flow.serviceIssue || b?.room_status === 'blocked';
  const service = blocked ? '未就绪' : b?.status === 'ok' || b?.status === 'degraded' ? '运行中' : '待核对';
  const project = blocked ? '未通过' : issue ? '部分通过。' + (missing.size ? '涉及库 ' + [...missing].join('、') + '。' : '') +
    '房间与构件可能不全。核对 MDB、库文件和搜索路径，补齐后运行 stack smoke 复查。' :
    b?.status === 'ok' && b.mdb_closure_status === 'ok' && b.worker_alive === true && b.storage_caught_up === true &&
      Array.isArray(b.degraded_sections) && b.essential_verdict === 'ready' && b.room_status === 'ready'
      ? '就绪' : '待核对';
  return '服务 ' + service + ' · 工程完整性 ' + project;
});
const audit = useRoomAuditStore();
const logs = useLogStore();
const open = ref(false);
const term = ref('');
const kind = ref('');
const all = computed(() => flow.diagnostics.groups);
const groups = computed(() => {
  const q = term.value.trim().toLowerCase();
  const active = all.value.filter(g => !kind.value || kind.value === g.kind);
  if (!q) return active;
  return active.map(g => ({ ...g, rows: g.rows.filter(r =>
    [r.room_num, r.name, r.refno, ...(r.missing_panel_refnos || [])].some(s => s.toLowerCase().includes(q))) }))
    .filter(g => g.rows.length);
});
const depth = computed(() => flow.repairEvidence && depthSummary(flow.repairEvidence, flow.quality.noPanel.length));
watch([open, () => flow.loading, () => flow.roomRows, () => flow.repairEvidence], () => {
  if (flow.loading || !flow.roomRows.length) return;
  if (!all.value.some(g => g.kind === kind.value)) kind.value = '';
  if (open.value && !flow.repairEvidence && all.value.length) void flow.inspectRepairs();
});
</script>

<template>
  <p role="status">{{ summary }} · 模型同步 {{ flow.syncSummary }}</p>
  <p v-if="flow.step !== 5">在册数统计工程房间，面板数统计已就绪和登记总块数。可预览数只统计所选可用库中有关联构件和面板的房间。</p>
  <details v-if="flow.step !== 5" v-show="flow.repairComparison || (flow.roomRows.length && (all.length || flow.diagnostics.panelNote))"
    class="guide-quality" @toggle="open = ($event.target as HTMLDetailsElement).open">
    <summary>排查房间和面板
      <template v-if="!flow.roomRows.length"> · 清单待核对</template>
      <template v-else-if="flow.step === 6"> · {{ flow.roomRows.length - flow.previews.length }} 间无法预览</template>
      <template v-else> · {{ flow.quality.noPanel.length }} 间无登记面板</template>
      <template v-if="flow.panels"> · {{ flow.panels.total - flow.panels.ready }} 块面板未就绪</template>
    </summary>
    <p v-if="flow.repairComparison" class="guide-recheck" role="status">{{ flow.repairComparison }}</p>
    <p v-if="flow.roomRows.length && flow.diagnostics.panelNote" class="guide-note">{{ flow.diagnostics.panelNote }}</p>
    <template v-if="flow.roomRows.length">
      <div class="guide-heading">
        <input v-model="term" type="search" aria-label="搜索异常房间或面板" placeholder="房间号、名称或面板编号">
        <select v-if="all.length > 1" v-model="kind" aria-label="筛选排查类型">
          <option value="">全部排查项</option>
          <option v-for="g in all" :key="g.kind" :value="g.kind">{{ g.title }} ({{ g.rows.length }})</option>
        </select>
        <button class="btn-sm" :disabled="flow.busy || flow.loading || flow.repairLoading" @click="flow.recheckRepairs()">处理后重新检查</button>
      </div>
      <p v-if="flow.repairLoading" role="status">正在只读诊断，可能需要几十秒。不会保存规则或重建模型。</p>
      <template v-else-if="flow.repairEvidence">
        <p v-for="note in flow.repairEvidence.notes" :key="note" class="guide-note">{{ note }}</p>
        <div v-if="flow.repairEvidence.audit" class="guide-audit">
          <p>{{ flow.repairEvidence.audit }}</p>
          <button class="btn-sm" :disabled="flow.busy" @click="audit.focus()">去计算复核</button>
        </div>
      </template>
      <p v-if="!groups.length && all.length" role="status">没有匹配的排查项，请更换关键词或筛选条件。</p>
      <section v-for="group in groups" :key="group.kind" :data-kind="group.kind">
        <div class="guide-heading">
          <strong>{{ group.title }} · {{ group.rows.length }} 间</strong>
          <button v-if="group.kind === 'rules'" class="btn-sm" :disabled="flow.busy" @click="emit('rules')">检查房间规则</button>
          <button v-if="group.kind === 'empty'" class="btn-sm" :disabled="flow.busy" @click="flow.showPanel(5)">核对设计库范围</button>
          <button v-if="group.kind === 'geometry'" class="btn-sm" :disabled="flow.busy" @click="logs.focusLog('backend')">查看后端日志</button>
        </div>
        <p>{{ group.kind === 'rules' && depth ? depth : group.hint }}</p>
        <ul>
          <li v-for="room in group.rows" :key="room.refno">
            <span><b>{{ room.room_num || '未编号' }}</b> · {{ room.refno }}
              <template v-if="group.kind === 'outside'"> · 关联库 {{ linkedLibraries(room).join('、') }}</template>
              <small v-if="flow.repairEvidence && (group.kind === 'rules' || group.kind === 'geometry')">
                {{ describeEvidence(group.kind, room, flow.repairEvidence) }}
              </small>
              <small v-else-if="group.kind === 'geometry'">面板 {{ room.missing_panel_refnos?.join('、') }}</small>
            </span>
            <button v-if="group.kind === 'outside'" class="btn-sm" :disabled="!flow.canReport" @click="flow.includeLinked(room.refno)">添加关联库</button>
            <button v-if="/^\d+_\d+$/.test(room.refno)" class="btn-sm ghost" :disabled="!!flow.serviceIssue" @click="rooms.openPlantUiRoom(room.refno)">定位房间 ↗</button>
          </li>
        </ul>
      </section>
      <p v-if="all.length">先排查面板，再核对归属。同一间房可能出现在多组。点「定位房间」可打开房间树，查看三维构件请用「打开 Plant UI 查看模型」。</p>
    </template>
  </details>
</template>
