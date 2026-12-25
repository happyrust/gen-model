<script setup lang="ts">
// 「房间」页（Spec 038，旧页面的 #view-rooms）：房间清单，只读。搜索、按库筛、只看无构件、按列排，房间号能在 plant-ui 房间树里打开；
// 上面是房间规则面板（rm-）。上千行的表分批画（useChunkedList），条件变了表滚回顶上。
import { computed, ref } from 'vue';
import AppIcon from '../../components/icons/AppIcon.vue';
import RoomsLibsPop from '../../components/pops/RoomsLibsPop.vue';
import { useChunkedList } from '../../composables/useChunkedList';
import { roomsCountCell, roomsTerm } from '../../domain/rooms.js';
import { ROOMS_BATCH, ROOMS_COUNTS_OFF, ROOMS_FIRST, useRoomsStore, type RoomsSortKey } from '../../stores/roomsStore';
import { useUiStore } from '../../stores/uiStore';
import RoomAuditPanel from './RoomAuditPanel.vue';
import RoomRulePanel from './RoomRulePanel.vue';

interface RoomRow {
  refno: string;
  room_num: string;
  name: string;
  dbnum: number | null;
  panel_count: number | null;
  member_count: number | null;
  rank: number;
}

const ui = useUiStore();
const rooms = useRoomsStore();
const v = computed(() => rooms.view);
const tableEl = ref<HTMLElement | null>(null);
const bodyEl = ref<HTMLElement | null>(null);

const allRows = computed<RoomRow[]>(() => (v.value.table ? v.value.rows : []));
const { shown, repaint } = useChunkedList(
  () => allRows.value,
  () => [roomsTerm(rooms.term), [...v.value.libs].join(','), v.value.onlyEmpty, v.value.sort, v.value.desc].join('|'),
  {
    first: ROOMS_FIRST,
    batch: ROOMS_BATCH,
    sig: () => String(v.value.counts),
    // 眼下从表身顶上到窗口底边放得下几行（按画着的行的平均高度估）
    inView: () => {
      const b = bodyEl.value;
      const n = b ? b.children.length : 0;
      const h = b && n ? b.offsetHeight / n : 0;
      return b && h > 0 ? Math.ceil((window.innerHeight - b.getBoundingClientRect().top) / h) + 1 : 0;
    },
    onCondChange: () => {
      if (tableEl.value) tableEl.value.scrollTop = 0;
    }
  }
);
// 表身的行带 v-memo：补一批时已经画上的行原样留着，只建新的那几百行（和旧实现往后追加一样）。
// 依赖里要有 repaint：重画时表身整个换了，缓存的行已经跟着旧表身卸掉，不能再用
const shownRows = computed(() => allRows.value.slice(0, shown.value));

const ariaSort = (key: RoomsSortKey): 'none' | 'ascending' | 'descending' => (v.value.sort !== key ? 'none' : v.value.desc ? 'descending' : 'ascending');
const dir = (key: RoomsSortKey): string | undefined => (v.value.sort === key ? (v.value.desc ? 'desc' : 'asc') : undefined);

function onFilter(e: Event): void {
  rooms.setTerm((e.target as HTMLInputElement).value);
}
function onOnlyEmpty(e: Event): void {
  rooms.setOnlyEmpty((e.target as HTMLInputElement).checked);
}
// 房间号是一个按钮，点了按这一行的编号（第三格）在 plant-ui 房间树里打开。整个表身一个监听，不给上千个按钮各挂一个
function onBodyClick(e: MouseEvent): void {
  const btn = (e.target as Element).closest('button.link-btn');
  const tr = btn && btn.closest('tr');
  if (!tr) return;
  const cells = tr.querySelectorAll('td');
  rooms.openPlantUiRoom(cells[2] ? (cells[2].textContent || '').trim() : '');
}
function openLibs(e: MouseEvent): void {
  if (!rooms.libChoices.length) return;
  ui.popOpen(e.currentTarget as HTMLElement, RoomsLibsPop, {}, { role: 'menu' });
}
</script>

<template>
  <section id="view-rooms" class="panel-card" :class="{ hidden: ui.curView !== 'rooms' }" aria-label="房间">
    <div class="card-head">
      <div class="card-head-left">
        <h2 class="card-title">房间</h2>
        <span id="rooms-summary" class="card-note">{{ v.summary }}</span>
        <span id="rooms-stale" class="tag-pill rooms-stale" :class="{ hidden: !v.stale }" data-tip="房间模型已经不是读这份清单时的那一代了">已过期</span>
      </div>
      <div class="card-tools">
        <div class="search-wrap"><AppIcon name="search" /><input id="rooms-filter" type="search" placeholder="搜索房间号、名称、编号或库号" aria-label="搜索房间号、名称、编号或库号" @input="onFilter"></div>
        <button id="rooms-lib-btn" class="btn-sm" aria-haspopup="menu" aria-expanded="false" :aria-disabled="v.options.length ? undefined : 'true'" @click="openLibs"><span id="rooms-lib-label">{{ v.libs.size ? `所在库 · 已选 ${v.libs.size}` : '所在库' }}</span><AppIcon name="down" cls="sm" /></button>
        <label id="rooms-empty-wrap" class="check" :data-tip="v.countsOff ? ROOMS_COUNTS_OFF : undefined"><input id="rooms-only-empty" type="checkbox" :checked="v.onlyEmpty" :disabled="!v.table || v.countsOff" @change="onOnlyEmpty"><span>只看无构件的房间</span></label>
        <span id="rooms-match" class="card-note">{{ v.match }}</span>
        <button id="rooms-rule-btn" class="btn-sm" @click="rooms.toggleRulePanel()">{{ rooms.rulePanelHidden ? '展开规则配置' : '收起规则配置' }}</button>
        <button id="rooms-refresh" class="btn-sm ghost icon-only" aria-label="重新读取房间清单" data-tip="重新读取" @click="rooms.loadRooms(true)"><AppIcon name="restart" cls="sm" /></button>
      </div>
    </div>
    <RoomRulePanel v-if="ui.curView !== 'wizard'" prefix="rm" />
    <RoomAuditPanel />
    <div id="rooms-notes" class="rooms-notes" :class="{ hidden: !v.notes.length }">
      <div v-for="(n, i) in v.notes" :key="i" class="rooms-note" :class="n.tone || undefined">
        <div>{{ n.text + (n.retry ? ' ' : '') }}<button v-if="n.retry" type="button" class="link-btn" @click="rooms.loadRooms(true)">重试</button></div>
        <div v-for="(line, j) in n.more" :key="j" class="rooms-note-sub">{{ line }}</div>
      </div>
    </div>
    <p id="rooms-count-note" class="card-note" :class="{ hidden: !v.table || v.countsOff }">构件数按库里的归属关系去重后数，不含管道分支本身和直管段，与前端房间树上的数同一口径。</p>
    <div id="rooms-table" ref="tableEl" class="table-scroll tall" :class="{ hidden: !v.table }">
      <table class="data-table">
        <thead>
          <tr id="rooms-head">
            <th :aria-sort="ariaSort('num')"><button type="button" class="th-sort" :class="{ active: v.sort === 'num' }" data-sort="num" :data-dir="dir('num')" @click="rooms.sortBy('num')">房间号</button></th>
            <th>名称</th>
            <th>编号</th>
            <th :aria-sort="ariaSort('lib')"><button type="button" class="th-sort" :class="{ active: v.sort === 'lib' }" data-sort="lib" :data-dir="dir('lib')" @click="rooms.sortBy('lib')">所在库</button></th>
            <th class="num" :aria-sort="ariaSort('panels')"><button type="button" class="th-sort" :class="{ active: v.sort === 'panels' }" data-sort="panels" :data-dir="dir('panels')" @click="rooms.sortBy('panels')">面板数</button></th>
            <th class="num" :aria-sort="ariaSort('members')"><button id="rooms-sort-members" type="button" class="th-sort" :class="{ active: v.sort === 'members' }" data-sort="members" :data-dir="dir('members')" :aria-disabled="v.countsOff ? 'true' : undefined" :data-tip="v.countsOff ? ROOMS_COUNTS_OFF : undefined" @click="rooms.sortBy('members')">构件数</button><span class="th-info" tabindex="0" role="note" aria-label="构件数怎么数的" data-tip="按库里的归属关系去重后数，不含管道分支本身和直管段，与前端房间树上的数同一口径"><AppIcon name="info" cls="sm" /></span><span id="rooms-counts-off" class="rooms-th-note" :class="{ hidden: !v.countsOff }"><span>这个版本的后端</span><span>不提供构件数</span></span></th>
          </tr>
        </thead>
        <tbody id="rooms-body" :key="repaint" ref="bodyEl" @click="onBodyClick">
          <tr v-for="r in shownRows" :key="r.rank" v-memo="[r, v.counts, repaint]">
            <td v-if="r.room_num && r.refno" class="cell-mono"><button type="button" class="link-btn cell-mono" data-tip="在 plant-ui 房间树中打开">{{ r.room_num }} ↗</button></td>
            <td v-else-if="r.room_num" class="cell-mono">{{ r.room_num }}</td>
            <td v-else class="cell-mono"><span class="cell-muted">—</span></td>
            <td v-if="r.name">{{ r.name }}</td>
            <td v-else><span class="cell-muted">—</span></td>
            <td class="cell-mono cell-muted">{{ r.refno }}</td>
            <td v-if="r.dbnum == null" class="cell-mono"><span class="cell-muted">—</span></td>
            <td v-else class="cell-mono">{{ r.dbnum }}</td>
            <td v-if="r.panel_count == null" class="num"><span class="cell-muted">—</span></td>
            <td v-else class="num">{{ r.panel_count }}</td>
            <td class="num" :class="{ 'cell-muted': r.member_count == null }">{{ roomsCountCell(r, v.counts) }}</td>
          </tr>
          <tr v-if="v.table && !v.rows.length"><td colspan="6" class="empty-cell">没有符合的房间</td></tr>
        </tbody>
      </table>
    </div>
  </section>
</template>
