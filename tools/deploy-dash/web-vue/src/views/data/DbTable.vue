<script setup lang="ts">
// 一组记录画成表（照 Surrealist 的 DataTable）：列由调用方给，格子按值的类型写短，记录 ID 可点；表浏览和查询结果共用。
import { cellText, cellTip, isTyped, objectOf, recordIdOf, type SortState } from '../../stores/dataModel';

const props = withDefaults(defineProps<{
  rows: unknown[];
  columns: string[];
  /** 列头点了换排序（表浏览用） */
  sortable?: boolean;
  sort?: SortState | null;
  /** 行前面有勾选框（写模式下多选删除） */
  selectable?: boolean;
  selected?: string[];
  /** 最多画几行 */
  maxRows?: number;
}>(), { sortable: false, sort: null, selectable: false, selected: () => [], maxRows: 1000 });
const emit = defineEmits<{ sort: [col: string]; open: [id: string]; row: [id: string]; select: [id: string, on: boolean] }>();

const idOf = (row: unknown): string | null => recordIdOf((objectOf(row) || {}).id);
const cellOf = (row: unknown, col: string): unknown => (objectOf(row) || {})[col];
/** 只给写不下的格子配提示：对象、数组、长文字 */
function tipOf(v: unknown): string | undefined {
  if (v === undefined || v === null || typeof v === 'number' || typeof v === 'boolean') return undefined;
  if (typeof v === 'string') return v.length > 60 ? v.slice(0, 2000) : undefined;
  if (isTyped(v) && v.$surreal !== 'object' && v.$surreal !== 'geometry') return undefined;
  return cellTip(v);
}
function onRow(e: MouseEvent, row: unknown): void {
  if ((e.target as Element).closest('button, input, a')) return;
  const id = idOf(row);
  if (id) emit('row', id);
}
const ariaSort = (col: string): 'ascending' | 'descending' | 'none' => (props.sort && props.sort.col === col ? (props.sort.dir === 'asc' ? 'ascending' : 'descending') : 'none');
</script>

<template>
  <div class="table-scroll db-table-scroll">
    <table class="data-table db-table">
      <thead><tr>
        <th v-if="selectable" class="col-check" aria-label="选择" />
        <th v-for="c in columns" :key="c" :aria-sort="sortable ? ariaSort(c) : undefined">
          <button v-if="sortable" type="button" class="th-sort" :class="{ active: sort && sort.col === c }" :data-dir="sort && sort.col === c ? sort.dir : undefined" @click="emit('sort', c)">{{ c }}</button>
          <span v-else>{{ c }}</span>
        </th>
      </tr></thead>
      <tbody>
        <tr v-if="!rows.length"><td :colspan="columns.length + (selectable ? 1 : 0) || 1" class="empty-cell">没有记录</td></tr>
        <tr v-for="(row, i) in rows.slice(0, maxRows)" :key="idOf(row) || i" :class="{ pick: !!idOf(row), selected: selected.includes(idOf(row) || '') }" @click="onRow($event, row)">
          <td v-if="selectable" class="col-check"><input v-if="idOf(row)" type="checkbox" :checked="selected.includes(idOf(row) || '')" :aria-label="`选中 ${idOf(row)}`" @change="emit('select', idOf(row) || '', ($event.target as HTMLInputElement).checked)"></td>
          <td v-for="c in columns" :key="c" class="db-cell" :data-tip="tipOf(cellOf(row, c))">
            <button v-if="recordIdOf(cellOf(row, c))" type="button" class="db-link" @click="emit('open', recordIdOf(cellOf(row, c)) || '')">{{ recordIdOf(cellOf(row, c)) }}</button>
            <span v-else :class="{ 'db-null': cellOf(row, c) === null || cellOf(row, c) === undefined }">{{ cellText(cellOf(row, c)) }}</span>
          </td>
        </tr>
      </tbody>
    </table>
  </div>
</template>
