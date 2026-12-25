<script setup lang="ts">
// 「设计库」页（旧的 renderDbnums / syncDbnumSel / syncRoomGate 画的那一块）。读和算都在 dbnumsStore；
// 视图常驻页面，切页只切换 .hidden（方案 D6），进页时读一次列表（boot.ts 登记）。
import { computed } from 'vue';
import { useDeploymentStore } from '../../stores/deploymentStore';
import { fmtFileSize } from '../../domain/core.js';
import AppIcon from '../../components/icons/AppIcon.vue';
import { useDbnumsStore, type DbnumSortKey } from '../../stores/dbnumsStore';
import { useStatusStore } from '../../stores/statusStore';
import { useUiStore } from '../../stores/uiStore';
import InitProgressPanel from './InitProgressPanel.vue';

const ui = useUiStore();
const db = useDbnumsStore();
const status = useStatusStore();
const flow = useDeploymentStore();
const guiding = computed(() => ui.panelGuide && ui.curView === 'dbnums' && flow.step === 5);
const selection = computed(() => guiding.value ? new Set(flow.draft.selected) : db.selected);
const selectedCount = computed(() => db.rows.filter(d => selection.value.has(d.dbnum)).length);
function toggle(id: number, on = !selection.value.has(id)) {
  if (!guiding.value) return db.toggle(id, on);
  if (flow.busy || flow.loading) return;
  const next = new Set(selection.value);
  if (on) next.add(id); else next.delete(id);
  flow.draft.selected = [...next];
}
function toggleAll(on: boolean) {
  if (!guiding.value) return db.toggleAll(on);
  if (flow.busy || flow.loading) return;
  const next = new Set(selection.value);
  for (const d of db.rows) {
    if (on) next.add(d.dbnum); else next.delete(d.dbnum);
  }
  flow.draft.selected = [...next];
}

const COLS: { key: DbnumSortKey; label: string; num: boolean }[] = [
  { key: 'dbnum', label: '库号', num: false },
  { key: 'type', label: '类型', num: false },
  { key: 'name', label: '名称', num: false },
  { key: 'size', label: '文件大小', num: true },
  { key: 'model', label: '模型', num: false }
];

const valueOf = (e: Event): string => (e.target as HTMLInputElement).value;
const checkedOf = (e: Event): boolean => (e.target as HTMLInputElement).checked;

// 点一行（不是点在勾选框上）反过来；勾选框自己的变化按它的勾来
function onBodyClick(e: MouseEvent): void {
  const t = e.target as Element;
  const tr = t.closest('tr.pick') as HTMLElement | null;
  if (tr && !t.closest('input')) toggle(Number(tr.dataset.db));
}
function onBodyChange(e: Event): void {
  const t = e.target as HTMLInputElement;
  const tr = t.closest('tr.pick') as HTMLElement | null;
  if (tr && t.matches('input[type="checkbox"]')) toggle(Number(tr.dataset.db), t.checked);
}
</script>

<template>
  <section id="view-dbnums" class="panel-card" :class="{ hidden: ui.curView !== 'dbnums' }" aria-label="设计库">
    <div class="card-head">
      <div class="card-head-left">
        <h2 class="card-title">设计库</h2>
        <div class="search-wrap"><AppIcon name="search" /><input id="dbnum-filter" :value="db.query" type="search" placeholder="搜索库号或名称" aria-label="搜索库号或名称" @input="db.query = valueOf($event)"></div>
        <button class="btn-sm ghost icon-only" aria-label="刷新列表" data-tip="刷新列表" @click="db.loadDbnums()"><AppIcon name="restart" cls="sm" /></button>
      </div>
      <div v-show="!guiding" class="card-tools">
        <span id="dbnum-sel-count" class="card-note" :class="{ 'field-msg': db.selOver, err: db.selOver }">{{ db.selText }}</span>
        <button id="btn-dbnums-init-all" class="btn-sm" :aria-disabled="db.initAllBtn.off ? 'true' : undefined" :data-tip="db.initAllBtn.tip || undefined" @click="db.triggerInitAll()">{{ db.initAllBtn.text }}</button>
        <button id="btn-dbnums-run" class="primary" :aria-disabled="db.runBtn.off ? 'true' : undefined" :data-tip="db.runBtn.tip || undefined" @click="db.triggerGenerate()">生成所选库的模型…</button>
      </div>
    </div>
    <div id="dbnum-room-gate" class="room-gate" :class="{ hidden: !db.gate.shown, bad: db.gate.bad, warn: db.gate.warn }">
      <div id="dbnum-room-gate-text">{{ db.gate.text }}</div>
      <label id="room-allow-wrap" class="room-allow" :class="{ hidden: !db.gate.allowShown }"><input id="room-allow-degraded" type="checkbox" :checked="db.allowDegraded" @change="db.allowDegraded = checkedOf($event)">已知悉房间模型缺口，允许继续生成模型</label>
      <button id="btn-dbnum-rebuild" class="btn-sm" :class="{ hidden: db.gate.rebuildHidden }" @click="status.confirmRebuildRooms()">重新初始化房间模型…</button>
    </div>
    <p id="dbnum-room-note" class="card-note">{{ db.gate.note }}</p>
    <InitProgressPanel v-if="ui.curView !== 'wizard'" />
    <div class="table-scroll tall">
      <table class="data-table">
        <thead id="dbnums-head"><tr>
          <th class="col-check"><input id="dbnum-all" type="checkbox" aria-label="全选当前列表" :checked="guiding ? !!db.rows.length && selectedCount === db.rows.length : db.allBox.checked" :indeterminate="guiding ? selectedCount > 0 && selectedCount < db.rows.length : db.allBox.indeterminate" :disabled="db.allBox.disabled || (guiding && (flow.busy || flow.loading))" @change="toggleAll(checkedOf($event))"></th>
          <th v-for="c in COLS" :key="c.key" :class="c.num ? 'num' : undefined" :aria-sort="db.sort.key !== c.key ? 'none' : db.sort.desc ? 'descending' : 'ascending'"><button type="button" class="th-sort" :class="{ active: db.sort.key === c.key }" :data-sort="c.key" :data-dir="db.sort.key === c.key ? (db.sort.desc ? 'desc' : 'asc') : undefined" @click="db.sortBy(c.key)">{{ c.label }}</button></th>
        </tr></thead>
        <tbody id="dbnums-body" @click="onBodyClick" @change="onBodyChange">
          <tr v-if="db.err && !db.list.length"><td colspan="6" class="empty-cell bad">读不到设计库列表：{{ db.err }}</td></tr>
          <tr v-else-if="!db.loaded"><td colspan="6" class="empty-cell">正在读取…</td></tr>
          <template v-else-if="db.rows.length">
            <tr v-for="d in db.rows" :key="d.dbnum" class="pick" :class="{ selected: selection.has(d.dbnum) }" :data-db="d.dbnum"><td class="col-check"><input type="checkbox" :checked="selection.has(d.dbnum)" :disabled="guiding && (flow.busy || flow.loading)" :aria-label="`选中库 ${d.dbnum}`"></td><td class="cell-mono">{{ d.dbnum }}</td><td>{{ d.db_type || d.kind || '—' }}</td><td>{{ d.name || '—' }}</td><td class="num">{{ d.file_size != null ? fmtFileSize(d.file_size) : '—' }}</td><td><template v-if="d.initialized === true">{{ d.pieces > 0 ? '已生成' : '已初始化' }} · {{ d.pieces ?? '未知' }} 构件</template><span v-else class="cell-muted">未生成</span></td></tr>
          </template>
          <tr v-else><td colspan="6" class="empty-cell">{{ db.design.length ? '没有符合的库' : '这个工程里没有设计库' }}</td></tr>
        </tbody>
      </table>
    </div>
  </section>
</template>
