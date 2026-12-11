<script setup lang="ts">
// 「房间 · 计算复核」：开关、每库计数、选中库的问题行。数据和动作都在 roomAuditStore。
import { onMounted } from 'vue';
import AppIcon from '../../components/icons/AppIcon.vue';
import { AUDIT_CLASSES, useRoomAuditStore } from '../../stores/roomAuditStore';
import { useRoomsStore } from '../../stores/roomsStore';
import { useUiStore } from '../../stores/uiStore';

const ui = useUiStore();
const audit = useRoomAuditStore();
const rooms = useRoomsStore();
onMounted(() => {
  if (ui.curView === 'rooms') void audit.load();
});

function onToggle(e: Event): void {
  void audit.setEnabled((e.target as HTMLInputElement).checked);
}
function onClass(e: Event): void {
  audit.setClass((e.target as HTMLSelectElement).value);
}
</script>

<template>
  <div id="room-audit" class="rooms-notes room-audit">
    <div class="card-head">
      <div class="card-head-left">
        <h3 class="card-title">计算复核</h3>
        <span id="room-audit-head" class="rooms-note" :class="audit.head.tone || undefined">{{ audit.head.text }}</span>
      </div>
      <div class="card-tools">
        <label class="check" data-tip="写进后端配置的 room_audit，重启后端后生效。每件构件约多 1.7 ms CPU，在后台单线程跑；结果只在内存里，重启清空">
          <input id="room-audit-switch" type="checkbox" :checked="audit.head.configured" :disabled="audit.busy || (audit.data && audit.data.reachable === false && audit.data.configured === undefined)" @change="onToggle"><span>开启房间计算复核</span>
        </label>
        <span v-if="audit.head.restart" id="room-audit-restart" class="tag-pill">需重启后端</span>
        <button id="room-audit-refresh" class="btn-sm ghost icon-only" aria-label="重新读取复核结果" data-tip="重新读取" @click="audit.load()"><AppIcon name="restart" cls="sm" /></button>
      </div>
    </div>
    <p v-if="audit.msg" id="room-audit-msg" class="card-note">{{ audit.msg }}</p>
    <div v-if="audit.dbRows.length" class="table-scroll">
      <table id="room-audit-dbnums" class="data-table">
        <thead>
          <tr>
            <th>库</th>
            <th class="num">复核对数</th>
            <th class="num">一致</th>
            <th v-for="c in AUDIT_CLASSES" :key="c.key" class="num" :data-tip="c.tip">{{ c.label }}</th>
            <th class="num" data-tip="读不出网格、包围盒不可用等，这几件没复核">复核失败</th>
            <th>复核时刻</th>
            <th></th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="r in audit.dbRows" :key="r.dbnum" :class="{ selected: r.dbnum === audit.selected }" data-tip="点一下只看这个库的问题，再点一下回到全部库" @click="audit.select(r.dbnum)">
            <td class="cell-mono">{{ r.dbnum }}</td>
            <td class="num">{{ r.pairs }}</td>
            <td class="num">{{ r.agree }}</td>
            <td v-for="c in AUDIT_CLASSES" :key="c.key" class="num" :class="{ 'cell-muted': !r.counts[c.key] }">{{ r.counts[c.key] }}</td>
            <td class="num" :class="{ 'cell-muted': !r.failures }">{{ r.failures }}</td>
            <td class="cell-mono cell-muted">{{ r.at }}</td>
            <td><button type="button" class="btn-sm" :disabled="!audit.head.canRun || audit.busy" @click.stop="audit.runDbnum(r.dbnum)">复核整库</button></td>
          </tr>
        </tbody>
      </table>
    </div>
    <template v-if="audit.dbRows.length">
      <div class="card-tools">
        <span id="room-audit-scope" class="card-note">{{ audit.selected == null ? '全部库' : '库 ' + audit.selected }}的问题 {{ audit.problems.length }} 条（每库最多列 500 条）</span>
        <button v-if="audit.selected != null" id="room-audit-all" type="button" class="link-btn" @click="audit.select(audit.selected)">看全部库</button>
        <select id="room-audit-class" aria-label="按类别筛" :value="audit.cls" @change="onClass">
          <option value="">全部类别</option>
          <option v-for="c in AUDIT_CLASSES" :key="c.key" :value="c.key">{{ c.label }}</option>
          <option value="failure">复核失败</option>
        </select>
        <button id="room-audit-export" type="button" class="btn-sm" :disabled="!audit.problems.length" data-tip="把表里眼下这些行（按库、类别筛过的）存成 CSV，Excel 可直接打开" @click="audit.exportCsv()">导出 CSV</button>
      </div>
      <div class="table-scroll">
        <table id="room-audit-problems" class="data-table">
          <thead>
            <tr><th>库</th><th>构件</th><th>房间号</th><th>面板</th><th>类别</th><th>生产判据</th><th>判定器</th><th></th></tr>
          </thead>
          <tbody>
            <tr v-for="(p, i) in audit.problems" :key="i">
              <td class="cell-mono">{{ p.dbnum }}</td>
              <td><div>{{ p.label }}</div><div class="cell-mono cell-muted">{{ p.element }}</div></td>
              <td class="cell-mono">{{ p.room }}</td>
              <td class="cell-mono cell-muted">{{ p.panel }}</td>
              <td>{{ p.clsLabel }}</td>
              <td>{{ p.production }}</td>
              <td>{{ p.oracle }}</td>
              <td>
                <button type="button" class="btn-sm ghost room-audit-open" :disabled="!p.roomRefno" :data-tip="p.roomRefno ? '在 plant-ui 房间树里打开房间 ' + p.room + '（' + p.roomRefno + '）' : '这一行没有房间编号（复核失败，或后端版本较旧）'" @click="rooms.openPlantUiRoom(p.roomRefno)">plant-ui</button>
              </td>
            </tr>
            <tr v-if="!audit.problems.length"><td colspan="8" class="empty-cell">没有问题</td></tr>
          </tbody>
        </table>
      </div>
    </template>
  </div>
</template>
