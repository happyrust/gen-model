<script setup lang="ts">
// 旧的 openFailList()：概览「后端任务」卡片上的「24 小时失败 N」和增量任务页的「看失败」弹出的清单：哪个库、什么时候、什么原因。
// 不在增量任务页时给「去增量任务页」；代理报了后端运维面板的地址时给「打开后端运维面板」。清单是打开那一刻的。
import { safeUrl } from '../../domain/core.js';
import { canOpenFailureHex, fmtShortTime, recentFails } from '../../domain/status.js';
import { useFleetStore } from '../../stores/fleetStore';
import { useHexStore } from '../../stores/hexStore';
import { useStatusStore } from '../../stores/statusStore';
import { useUiStore } from '../../stores/uiStore';
import AppIcon from '../icons/AppIcon.vue';

const ui = useUiStore();
const fleet = useFleetStore();
const status = useStatusStore();
const hex = useHexStore();

const st = status.lastStatus;
const fails: Array<{ at?: string; dbnum?: unknown; message?: string; id?: unknown }> = recentFails(st && st.jobs_summary);
const rows = fails.map((f) => {
  const dbnum = typeof f.dbnum === 'number' && f.dbnum > 0 ? f.dbnum : Number(f.dbnum) || 0;
  const message = f.message || '';
  return {
    dbnum,
    failureId: typeof f.id === 'string' ? f.id : '',
    canHex: canOpenFailureHex(dbnum, message),
    head: `${fmtShortTime(f.at)}　库 ${f.dbnum == null ? '' : f.dbnum}`,
    message
  };
});
const ops: string = (st && st.urls && safeUrl(st.urls.ops, fleet.origin)) || '';
const toQueue = ui.curView !== 'queue';

function openRowHex(dbnum: number, msg: string, failureId: string): void {
  if (!(dbnum > 0)) return;
  hex.openHex({ dbnum, errorReason: msg, failureId });
}

function goQueue(): void {
  ui.popClose(false);
  ui.switchView('queue');
}
</script>

<template>
  <div class="pop-title">近 24 小时失败 {{ fails.length }} 次</div>
  <div v-for="(r, i) in rows" :key="i" class="pop-row bad"><AppIcon name="x" cls="sm" /><span class="pop-row-text"><span>{{ r.head }} <button v-if="r.canHex" type="button" class="link-btn" data-act="open-fail-hex" @click.stop="openRowHex(r.dbnum, r.message, r.failureId)">查看 Hex</button></span><span class="pop-row-sub">{{ r.message }}</span></span></div>
  <div v-if="toQueue || ops" class="pop-sep"></div>
  <button v-if="toQueue" type="button" class="pop-item" @click="goQueue"><AppIcon name="ext" />去增量任务页</button>
  <button v-if="ops" type="button" class="pop-item" @click="status.runAct({ label: '打开后端运维面板', href: ops })"><AppIcon name="ext" />打开后端运维面板</button>
</template>
