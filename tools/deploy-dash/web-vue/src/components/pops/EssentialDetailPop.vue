<script setup lang="ts">
// 必备数据入库失败的完整详情弹层：展示未被截断的 essential_reason、近 24 小时批次失败记录、日志文件位置与跳转/复制按钮。
import { computed } from 'vue';
import { safeUrl } from '../../domain/core.js';
import { canOpenFailureHex, fmtShortTime, recentFails } from '../../domain/status.js';
import { useFleetStore } from '../../stores/fleetStore';
import { extractDbnumFromReason, useHexStore } from '../../stores/hexStore';
import { useStatusStore } from '../../stores/statusStore';
import { useUiStore } from '../../stores/uiStore';
import AppIcon from '../icons/AppIcon.vue';

const ui = useUiStore();
const fleet = useFleetStore();
const status = useStatusStore();
const hex = useHexStore();

const st = computed(() => status.lastStatus);
const bh = computed(() => (st.value && st.value.backend) || null);
const reason = computed(() => (bh.value && bh.value.essential_reason) || '后端没有给出原因');
const countsText = computed(() => {
  const cnt = bh.value && bh.value.essential_counts;
  if (!cnt || !(cnt.total > 0)) return '';
  return `进度：${cnt.total} 个必备库已入库 ${cnt.reached} 个` + (cnt.failed > 0 ? `，失败跳过 ${cnt.failed} 个` : '');
});
const fails = computed(() => recentFails(st.value && st.value.jobs_summary) as Array<{ at?: string; dbnum?: unknown; message?: string; id?: unknown }>);
const failRows = computed(() => fails.value.slice(0, 6).map((f) => {
  const dbnum = typeof f.dbnum === 'number' && f.dbnum > 0 ? f.dbnum : Number(f.dbnum) || 0;
  const message = f.message || '';
  return {
    dbnum,
    failureId: typeof f.id === 'string' ? f.id : '',
    canHex: canOpenFailureHex(dbnum, message),
    head: `${fmtShortTime(f.at)}　库 ${f.dbnum == null ? '' : f.dbnum}`,
    message
  };
}));
// 优先按 essential_reason 里的库号挑匹配的失败记录（优先带 failureId 的），避免被更新的其他库失败或停滞行带偏。
const reasonDbnum = computed(() => extractDbnumFromReason(reason.value) || 0);
const targetRow = computed(() => {
  if (reasonDbnum.value > 0) {
    const exact = failRows.value.filter((r) => r.dbnum === reasonDbnum.value);
    return exact.find((r) => !!r.failureId) || exact.find((r) => r.canHex) || exact[0] || null;
  }
  return failRows.value.find((r) => r.canHex) || failRows.value.find((r) => r.dbnum > 0) || null;
});
const targetDbnum = computed(() => reasonDbnum.value || targetRow.value?.dbnum || 0);
const targetFailReason = computed(() => targetRow.value?.message || reason.value);
const ops = computed(() => (st.value && st.value.urls && safeUrl(st.value.urls.ops, fleet.origin)) || '');

function openPrimaryHex(): void {
  if (!(targetDbnum.value > 0)) return;
  hex.openHex({ dbnum: targetDbnum.value, errorReason: targetFailReason.value, failureId: targetRow.value?.failureId });
}

function openRowHex(rowDbnum: number, msg: string, failureId: string): void {
  if (!(rowDbnum > 0)) return;
  hex.openHex({ dbnum: rowDbnum, errorReason: msg || reason.value, failureId });
}

async function copyAll(): Promise<void> {
  const lines = [reason.value];
  if (countsText.value) lines.push(countsText.value);
  for (const r of failRows.value) {
    lines.push(`${r.head}：${r.message}`);
  }
  await ui.copy(lines.join('\n'), '已复制完整错误信息');
}

function goView(view: string): void {
  ui.popClose(false);
  ui.switchView(view);
}
</script>

<template>
  <div class="pop-title">必备数据入库失败详情（已跳过，不阻断部署）</div>
  <div class="pop-row warn">
    <AppIcon name="alert" cls="sm" />
    <span class="pop-row-text">
      <span class="ess-detail-msg" style="white-space: pre-wrap; word-break: break-word; user-select: text">{{ reason }}</span>
      <span v-if="countsText" class="pop-row-sub">{{ countsText }}</span>
      <span class="pop-row-sub">完整记录：后端日志文件 logs/batch-failures-*.jsonl 或接口 /api/v1/batch-failures</span>
    </span>
  </div>
  <template v-if="failRows.length">
    <div class="pop-sep"></div>
    <div class="pop-title">最近批次失败记录</div>
    <div v-for="(r, i) in failRows" :key="i" class="pop-row bad">
      <AppIcon name="x" cls="sm" />
      <span class="pop-row-text">
        <span>{{ r.head }} <button v-if="r.canHex" type="button" class="link-btn" data-act="open-fail-hex" @click.stop="openRowHex(r.dbnum, r.message, r.failureId)">查看 Hex</button></span>
        <span class="pop-row-sub" style="white-space: pre-wrap; user-select: text">{{ r.message }}</span>
      </span>
    </div>
  </template>
  <div class="pop-sep"></div>
  <button v-if="targetDbnum > 0" type="button" class="pop-item" data-act="open-essential-hex" @click="openPrimaryHex"><AppIcon name="info" />查看二进制 (Hex / 拍照排查)</button>
  <button type="button" class="pop-item" data-act="copy-essential-detail" @click="copyAll"><AppIcon name="info" />复制完整错误</button>
  <button type="button" class="pop-item" @click="goView('project')"><AppIcon name="ext" />去项目管理</button>
  <button type="button" class="pop-item" @click="goView('queue')"><AppIcon name="ext" />看增量失败记录</button>
  <button v-if="ops" type="button" class="pop-item" @click="status.runAct({ label: '打开后端运维面板', href: ops })"><AppIcon name="ext" />打开后端运维面板</button>
</template>
