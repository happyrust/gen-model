<script setup lang="ts">
// 查询（照 Surrealist 的 QueryView）：多个标签页、CodeMirror 编辑器、历史、收藏；Ctrl+Enter 执行，有选中时只执行选中。
// 只读时用库里的只读账号；写模式下按钮变成「以 root 执行」，执行前弹写确认框。
import { computed, ref } from 'vue';
import AppIcon from '../../components/icons/AppIcon.vue';
import { useDataStore } from '../../stores/dataStore';
import DbResultPane from './DbResultPane.vue';
import SqlEditor from './SqlEditor.vue';

const data = useDataStore();
const editor = ref<InstanceType<typeof SqlEditor> | null>(null);
const tableNames = computed(() => data.tables.map((t) => t.name));
const favName = ref('');
const renaming = ref<number | null>(null);
const valueOf = (e: Event): string => (e.target as HTMLInputElement).value;

function run(selectionOnly: boolean): void {
  const sel = editor.value ? editor.value.selection() : '';
  if (selectionOnly && !sel.trim()) {
    void data.runQuery();
    return;
  }
  void data.runQuery(selectionOnly ? sel : undefined, selectionOnly);
}
function onEditorRun(text: string, selectionOnly: boolean): void {
  void data.runQuery(text, selectionOnly);
}
function pick(e: Event, list: 'history' | 'favorites'): void {
  const sel = e.target as HTMLSelectElement;
  const i = Number(sel.value);
  sel.value = '';
  const item = list === 'history' ? data.history[i] : data.favorites[i];
  if (item) data.putInQuery(item.sql);
}
function saveFavorite(): void {
  if (!data.currentTab.sql.trim()) return;
  data.addFavorite(favName.value, data.currentTab.sql);
  favName.value = '';
}
function finishRename(id: number, e: Event): void {
  data.renameTab(id, valueOf(e));
  renaming.value = null;
}
const short = (s: string): string => { const one = s.replace(/\s+/g, ' '); return one.length > 70 ? one.slice(0, 69) + '…' : one; };
</script>

<template>
  <div class="db-query">
    <div class="db-qtabs" role="tablist" aria-label="查询标签页">
      <div v-for="t in data.tabs" :key="t.id" class="db-qtab" :class="{ active: t.id === data.activeTab }">
        <input v-if="renaming === t.id" class="db-qtab-name" :value="t.name" aria-label="标签页名字" @keydown.enter="finishRename(t.id, $event)" @blur="finishRename(t.id, $event)">
        <button v-else type="button" role="tab" :aria-selected="t.id === data.activeTab ? 'true' : 'false'" data-tip="双击改名" @click="data.selectTab(t.id)" @dblclick="renaming = t.id">{{ t.name }}</button>
        <button type="button" class="db-qtab-x" :aria-label="`关掉 ${t.name}`" @click="data.closeTab(t.id)"><AppIcon name="x" cls="sm" /></button>
      </div>
      <button class="btn-sm ghost icon-only" aria-label="新开一页" data-tip="新开一页" @click="data.addTab()"><AppIcon name="plus" cls="sm" /></button>
    </div>
    <SqlEditor ref="editor" class="db-query-editor" label="SurrealQL 语句" :model-value="data.currentTab.sql" :words="tableNames" :error-at="data.errorAt" placeholder="写 SurrealQL，如 SELECT * FROM pe LIMIT 10;" @update:model-value="data.setSql" @run="onEditorRun" />
    <div class="db-query-bar">
      <button id="btn-db-run" :class="data.writeMode ? 'danger-solid' : 'primary'" :disabled="data.running" @click="run(false)"><AppIcon name="play" cls="sm" />{{ data.writeMode ? '以 root 执行…' : '执行' }}<kbd class="db-kbd">Ctrl+Enter</kbd></button>
      <button class="btn-sm" :disabled="data.running" data-tip="只执行编辑器里选中的那一段" @click="run(true)">执行选中</button>
      <select class="db-select" aria-label="最近执行过的" :disabled="!data.history.length" @change="pick($event, 'history')">
        <option value="">历史（{{ data.history.length }}）</option>
        <option v-for="(h, i) in data.history" :key="h.at + '-' + i" :value="String(i)">{{ short(h.sql) }}</option>
      </select>
      <select class="db-select" aria-label="收藏的语句" :disabled="!data.favorites.length" @change="pick($event, 'favorites')">
        <option value="">收藏（{{ data.favorites.length }}）</option>
        <option v-for="(f, i) in data.favorites" :key="f.name" :value="String(i)">{{ f.name }}</option>
      </select>
      <input class="db-fav-name" :value="favName" placeholder="收藏名（可不填）" aria-label="收藏名" @input="favName = valueOf($event)" @keydown.enter="saveFavorite()">
      <button class="btn-sm ghost" :disabled="!data.currentTab.sql.trim()" @click="saveFavorite()">收藏当前语句</button>
      <span class="db-spacer" />
      <span class="card-note" :class="{ 'db-note-bad': data.writeMode }">{{ data.writeMode ? '写模式：用 root 执行，执行前会列出全部语句让你确认' : '只读：写语句不会生效，要改数据请进写模式' }}</span>
    </div>
    <div v-if="data.favorites.length" class="db-favs">
      <span v-for="f in data.favorites" :key="f.name" class="tag-pill db-fav">
        <button type="button" class="db-fav-open" :data-tip="f.sql" @click="data.putInQuery(f.sql)">{{ f.name }}</button>
        <button type="button" class="db-fav-x" :aria-label="`删掉收藏 ${f.name}`" @click="data.removeFavorite(f.name)"><AppIcon name="x" cls="sm" /></button>
      </span>
    </div>
    <DbResultPane />
  </div>
</template>
