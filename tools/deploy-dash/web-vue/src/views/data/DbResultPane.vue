<script setup lang="ts">
// 查询结果（照 Surrealist 的 ResultPane）：按语句一条一卡，状态、用时、行数、截断；表格 / SurrealQL / JSON 三种看法，
// 复制、下载 CSV。整段有语法错误时原样显示库的报错（编辑器里也标出位置）。
import { computed, reactive, watch } from 'vue';
import { columnsOf, isWriteStatement, objectOf, surql, toCsv, toPlain } from '../../stores/dataModel';
import { useDataStore, type DbStatement } from '../../stores/dataStore';
import DbTable from './DbTable.vue';

type View = 'table' | 'surql' | 'json';
const data = useDataStore();
const r = computed(() => data.result);
const views = reactive<Record<number, View>>({});
watch(r, () => { for (const k of Object.keys(views)) delete views[Number(k)]; });

const STATE_TITLE: Record<string, string> = {
  parse_error: '语法错误：整段一条都没有执行',
  timeout: '库在限定时间里没有答复',
  too_large: '库的答复太大',
  db_down: '连不上数据库',
  auth_failed: '数据库不认账号',
  not_configured: '站点还没配置好数据库'
};

const tableRows = (s: DbStatement): unknown[] | null => (Array.isArray(s.result) && s.result.length && s.result.every((x) => objectOf(x)) ? s.result : null);
const viewOf = (i: number, s: DbStatement): View => views[i] || (tableRows(s) ? 'table' : 'surql');
const stmt = (i: number): string => (r.value && data.resultStatements.length === r.value.statements.length ? data.resultStatements[i] : '');
const stmtLine = (i: number): string => { const t = stmt(i).replace(/\s+/g, ' '); return t.length > 90 ? t.slice(0, 89) + '…' : t; };
const noEffect = (i: number, s: DbStatement): boolean => !!r.value && r.value.mode === 'read' && s.status === 'OK' && isWriteStatement(stmt(i));
function textOf(s: DbStatement, v: View): string {
  return v === 'json' ? JSON.stringify(toPlain(s.result), null, 2) : surql(s.result, { pretty: true, lenient: true });
}
function download(i: number, s: DbStatement): void {
  const rows = tableRows(s) || [];
  const blob = new Blob([toCsv(rows, columnsOf(rows))], { type: 'text/csv;charset=utf-8' });
  const a = document.createElement('a');
  a.href = URL.createObjectURL(blob);
  a.download = `查询结果-${i + 1}.csv`;
  a.click();
  setTimeout(() => URL.revokeObjectURL(a.href), 1000);
}
</script>

<template>
  <div class="db-results" aria-live="polite">
    <p v-if="data.running" class="card-note">正在执行…</p>
    <p v-else-if="data.resultErr" class="db-banner bad">没执行成：{{ data.resultErr }}</p>
    <template v-else-if="r">
      <div v-if="r.state !== 'ok'" id="db-result-error" class="db-banner" :class="r.state === 'parse_error' ? 'bad' : 'warn'">
        <strong>{{ STATE_TITLE[r.state] || '没执行' }}</strong>
        <span v-if="r.error_line">（第 {{ r.error_line }} 行第 {{ r.error_column }} 列）</span>
        <pre class="db-code">{{ r.reason }}</pre>
      </div>
      <p class="card-note">{{ r.mode === 'write' ? 'root 执行' : '只读账号执行' }} · {{ r.statements.length }} 条语句 · 用时 {{ r.elapsed_ms }} ms</p>
      <div v-for="(s, i) in r.statements" :key="i" class="db-result" :class="{ err: s.status !== 'OK' }">
        <div class="db-result-head">
          <strong>第 {{ i + 1 }} 条</strong>
          <code v-if="stmt(i)" class="db-stmt" :data-tip="stmt(i).length > 90 ? stmt(i) : undefined">{{ stmtLine(i) }}</code>
          <span class="tag-pill" :class="s.status === 'OK' ? 'db-pill-ok' : 'db-pill-bad'">{{ s.status }}</span>
          <span class="card-note">{{ s.time }}</span>
          <span v-if="s.rows !== null" class="card-note">{{ s.rows }} 行</span>
          <span v-if="s.truncated" class="card-note db-note-warn">已截断：只给了前 {{ Array.isArray(s.result) ? s.result.length : 0 }} 行</span>
          <span v-if="noEffect(i, s)" class="card-note db-note-warn">只读，没有生效</span>
          <span class="db-spacer" />
          <template v-if="s.status === 'OK'">
            <nav class="seg-tabs" aria-label="看法">
              <button v-if="tableRows(s)" class="seg-btn" :class="{ active: viewOf(i, s) === 'table' }" @click="views[i] = 'table'">表格</button>
              <button class="seg-btn" :class="{ active: viewOf(i, s) === 'surql' }" @click="views[i] = 'surql'">SurrealQL</button>
              <button class="seg-btn" :class="{ active: viewOf(i, s) === 'json' }" @click="views[i] = 'json'">JSON</button>
            </nav>
            <button class="btn-sm ghost" @click="data.copy(textOf(s, viewOf(i, s) === 'json' ? 'json' : 'surql'), '结果')">复制</button>
            <button v-if="tableRows(s)" class="btn-sm ghost" @click="download(i, s)">CSV</button>
          </template>
        </div>
        <pre v-if="s.status !== 'OK'" class="db-code db-code-err">{{ s.result }}</pre>
        <DbTable v-else-if="viewOf(i, s) === 'table' && tableRows(s)" :rows="tableRows(s) || []" :columns="columnsOf(tableRows(s) || [])" @open="data.openRecord" @row="data.openRecord" />
        <pre v-else class="db-code">{{ textOf(s, viewOf(i, s)) }}</pre>
      </div>
    </template>
    <p v-else class="card-note">写好语句按 Ctrl+Enter 执行；有选中时只执行选中的那一段。</p>
  </div>
</template>
