<script setup lang="ts">
// 记录抽屉（照 Surrealist 的记录检查器）：SurrealQL / JSON 两种看法、复制、在查询里用。
// 写模式下能编辑（以 SurrealQL 写法改整条，类型不丢）、新建、删除；保存和删除都走写确认框。
import { computed } from 'vue';
import AppIcon from '../../components/icons/AppIcon.vue';
import { objectOf, surql, toPlain } from '../../stores/dataModel';
import { useDataStore } from '../../stores/dataStore';
import SqlEditor from './SqlEditor.vue';

const data = useDataStore();
const d = data.drawer;
const title = computed(() => (d.mode === 'create' ? `在 ${d.table} 里新建记录` : d.id));
/** 显示时 id 放最前（照 Surrealist）；库给的键是按名字排的 */
function idFirst(record: unknown): unknown {
  const o = objectOf(record);
  if (!o || !('id' in o) || o !== record) return record;
  const { id, ...rest } = o;
  return { id, ...rest };
}
const text = computed(() => {
  if (!d.record) return '';
  const r = idFirst(d.record);
  return d.view === 'surql' ? surql(r, { pretty: true, lenient: true }) : JSON.stringify(toPlain(r), null, 2);
});
const tableNames = computed(() => data.tables.map((t) => t.name));
</script>

<template>
  <aside id="db-drawer" class="db-drawer" :class="{ hidden: !d.open, 'db-drawer-edit': d.mode !== 'view' }" role="dialog" aria-labelledby="db-drawer-title">
    <div class="db-drawer-head">
      <strong id="db-drawer-title" class="db-drawer-title">{{ title }}</strong>
      <nav v-if="d.mode === 'view'" class="seg-tabs" aria-label="看法">
        <button class="seg-btn" :class="{ active: d.view === 'surql' }" @click="d.view = 'surql'">SurrealQL</button>
        <button class="seg-btn" :class="{ active: d.view === 'json' }" @click="d.view = 'json'">JSON</button>
      </nav>
      <span v-else class="tag-pill db-pill-bad">写模式 · root</span>
      <button class="btn-sm ghost icon-only" aria-label="关闭" @click="data.closeDrawer()"><AppIcon name="x" cls="sm" /></button>
    </div>
    <div class="db-drawer-body">
      <p v-if="d.loading" class="card-note">正在读取…</p>
      <p v-else-if="d.err" class="db-banner warn">{{ d.err }}</p>
      <template v-else-if="d.mode !== 'view'">
        <p class="card-note">{{ d.mode === 'create' ? '写新记录的内容（SurrealQL 对象；不写 id 就由库生成）' : '改整条记录的内容（SurrealQL 写法：记录链接、d"…" 时间、…dec 小数这些写法保留类型）；保存时整条换掉' }}</p>
        <SqlEditor v-model="d.text" class="db-drawer-editor" label="记录内容" :words="tableNames" />
      </template>
      <pre v-else-if="d.record" class="db-code">{{ text }}</pre>
    </div>
    <div class="db-drawer-foot">
      <template v-if="d.mode === 'view'">
        <button class="btn-sm" :disabled="!d.record" @click="data.copy(text, d.view === 'surql' ? ' SurrealQL' : ' JSON')"><AppIcon name="copy" cls="sm" />复制</button>
        <button class="btn-sm" :disabled="!d.id" @click="data.copy(d.id, '记录 ID')">复制 ID</button>
        <button class="btn-sm" :disabled="!d.id" @click="data.useInQuery(d.id)">在查询里用</button>
        <span class="db-spacer" />
        <template v-if="data.writeMode && d.record">
          <button id="btn-db-edit" class="btn-sm" @click="data.editRecord()"><AppIcon name="edit" cls="sm" />编辑…</button>
          <button id="btn-db-delete-one" class="btn-sm danger-solid" @click="data.deleteRecords([d.id])">删除…</button>
        </template>
      </template>
      <template v-else>
        <span class="db-spacer" />
        <button class="btn-sm" @click="data.cancelEdit()">取消</button>
        <button id="btn-db-save" class="btn-sm danger-solid" :disabled="data.running" @click="data.saveDrawer()">保存（以 root 执行）…</button>
      </template>
    </div>
  </aside>
</template>
