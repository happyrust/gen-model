<script setup lang="ts">
// 表清单（照 Surrealist 的 TablesPane）：搜索、按种类分组、置顶（记在浏览器里）。点表名在右边看它的记录。
import { computed } from 'vue';
import AppIcon from '../../components/icons/AppIcon.vue';
import { groupTables } from '../../stores/dataModel';
import { useDataStore } from '../../stores/dataStore';

const data = useDataStore();
const groups = computed(() => groupTables(data.tables, data.tableQuery, data.pinned));
const valueOf = (e: Event): string => (e.target as HTMLInputElement).value;
</script>

<template>
  <aside class="db-tables" aria-label="表">
    <div class="search-wrap db-tables-search"><AppIcon name="search" /><input id="db-table-filter" type="search" placeholder="搜索表" aria-label="搜索表" :value="data.tableQuery" @input="data.tableQuery = valueOf($event)"></div>
    <p v-if="data.tablesErr" class="card-note field-msg err">读不到表清单：{{ data.tablesErr }}</p>
    <p v-else-if="!data.tablesLoaded" class="card-note">正在读取…</p>
    <p v-else-if="!data.tables.length" class="card-note">库里还没有表</p>
    <p v-else-if="!groups.length" class="card-note">没有符合的表</p>
    <div v-for="g in groups" :key="g.key" class="db-table-group">
      <div class="db-group-title">{{ g.label }}<span class="db-group-count">{{ g.rows.length }}</span></div>
      <ul class="db-table-list">
        <li v-for="t in g.rows" :key="t.name" :class="{ active: data.active === t.name }">
          <button type="button" class="db-table-item" :data-tip="t.define" :aria-current="data.active === t.name ? 'true' : undefined" @click="data.openTable(t.name)">{{ t.name }}</button>
          <button type="button" class="db-pin" :class="{ on: data.pinned.includes(t.name) }" :aria-pressed="data.pinned.includes(t.name) ? 'true' : 'false'" :aria-label="`置顶 ${t.name}`" :data-tip="data.pinned.includes(t.name) ? '取消置顶' : '置顶'" @click="data.togglePin(t.name)">★</button>
        </li>
      </ul>
    </div>
  </aside>
</template>
