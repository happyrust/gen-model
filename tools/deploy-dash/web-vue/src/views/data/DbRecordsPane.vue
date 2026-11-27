<script setup lang="ts">
// 一张表的记录（照 Surrealist 的 ExplorerPane）：WHERE 过滤（回车生效）、列头排序、翻页、总数；点行开记录抽屉。
// 写模式下多「新建记录」和多选删除。
import { computed } from 'vue';
import AppIcon from '../../components/icons/AppIcon.vue';
import { columnsOf } from '../../stores/dataModel';
import { PAGE_SIZES, useDataStore } from '../../stores/dataStore';
import DbTable from './DbTable.vue';

const data = useDataStore();
const rows = computed<unknown[]>(() => (data.page ? data.page.rows : []));
const columns = computed(() => columnsOf(rows.value, data.fields));
const countText = computed(() => (data.count !== null ? `共 ${data.count} 条` : data.countNote));
const rangeText = computed(() => (rows.value.length ? `第 ${data.start + 1}–${data.start + rows.value.length} 条` : ''));
const fellBack = computed(() => !!data.sort && !!data.page && data.page.state === 'ok' && !data.page.sorted);
const valueOf = (e: Event): string => (e.target as HTMLInputElement).value;
</script>

<template>
  <div class="db-records">
    <div v-if="!data.active" class="db-empty">从左边选一张表</div>
    <template v-else>
      <div class="db-toolbar">
        <strong id="db-active-table" class="db-table-name">{{ data.active }}</strong>
        <div class="search-wrap db-filter"><AppIcon name="search" /><input id="db-filter" type="search" placeholder="WHERE 条件，如 noun = 'SITE'，回车生效" aria-label="过滤条件（WHERE）" :value="data.filterText" @input="data.filterText = valueOf($event)" @keydown.enter="data.applyFilter()"></div>
        <span id="db-count" class="card-note">{{ countText }}</span>
        <span class="db-spacer" />
        <button class="btn-sm ghost" :disabled="data.start === 0 || data.pageLoading" @click="data.goPage(-1)">上一页</button>
        <span class="card-note">{{ rangeText }}</span>
        <button class="btn-sm ghost" :disabled="!data.page || !data.page.has_more || data.pageLoading" @click="data.goPage(1)">下一页</button>
        <select id="db-page-size" class="db-select" aria-label="每页行数" :value="String(data.limit)" @change="data.setLimit(Number(valueOf($event)))">
          <option v-for="n in PAGE_SIZES" :key="n" :value="String(n)">{{ n }} 行/页</option>
        </select>
        <button class="btn-sm ghost icon-only" aria-label="刷新" data-tip="重读这一页和总数" @click="data.refreshTable()"><AppIcon name="restart" cls="sm" /></button>
        <template v-if="data.writeMode">
          <button id="btn-db-new" class="btn-sm" @click="data.newRecord()"><AppIcon name="plus" cls="sm" />新建记录…</button>
          <button id="btn-db-delete" class="btn-sm danger-solid" :disabled="!data.selected.length" @click="data.deleteRecords(data.selected)">删除所选{{ data.selected.length ? `（${data.selected.length}）` : '' }}…</button>
        </template>
      </div>
      <p v-if="data.pageErr" class="db-banner warn">{{ data.pageErr }}</p>
      <p v-if="fellBack" class="card-note db-note">按「{{ data.sort ? data.sort.col : '' }}」排序取不到行，已退回不排序（照 Surrealist）</p>
      <p v-if="data.page && data.page.reason && !data.pageErr" class="card-note db-note">{{ data.page.reason }}</p>
      <DbTable
        :rows="rows" :columns="columns" sortable :sort="data.sort" :selectable="data.writeMode" :selected="data.selected" :class="{ 'db-loading': data.pageLoading }"
        @sort="data.setSort" @open="data.openRecord" @row="data.openRecord" @select="data.toggleSelected"
      />
    </template>
  </div>
</template>
