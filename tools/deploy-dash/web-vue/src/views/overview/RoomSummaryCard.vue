<script setup lang="ts">
// 概览页的「房间模型」卡片（旧的 renderRoom）：状态词、一句结论、进行中的阶段、没通过的原因、0 间房时的说明、
// 最近一次重新初始化的回执，和「重新初始化房间模型…」按钮。要显示的几行由 domain 的 roomView() 算，和桌面版是同一套判断。
import { computed, onMounted } from 'vue';
import { activeJob, roomView } from '../../domain/status.js';
import { useRoomAuditStore } from '../../stores/roomAuditStore';
import { useStatusStore } from '../../stores/statusStore';
import { useUiStore } from '../../stores/uiStore';

const ui = useUiStore();
const status = useStatusStore();
// 计算复核的角标：复核开着、有问题时才出，点一下到房间页的复核区
const audit = useRoomAuditStore();
onMounted(() => {
  if (ui.curView === 'overview') void audit.load();
});

const v = computed(() => {
  const st = status.ctx ? status.lastStatus : null;
  const b = st && st.backend;
  const state: string = (b && b.room_status) || '';
  if (!state) {
    return {
      tone: 'off', badge: '未知', counts: '', line: st ? '健康接口没有房间模型状态' : '还没有房间模型状态', phase: '', error: '', errCls: '',
      empty: '', receipt: '', hint: '', hintWarn: false,
      off: true, offTip: st ? '后端没有报告房间模型' : ''
    };
  }
  const rv = roomView(b);
  const up: boolean = (st.services || []).some((s: { name: string; state: string }) => s.name === 'backend' && s.state === 'ok');
  const busy = !!activeJob(st);
  // 别处（另一个面板、命令行）发起的一趟还在做：再点后端也不收
  const running = !!(b.room_reinit && b.room_reinit.state === 'running');
  const never = state === 'disabled' ? '房间已关闭，在「设置 → 后端 → 房间」里可以打开' : state === 'unsupported' ? '这个后端不支持房间计算' : '';
  return {
    tone: rv.tone as string, badge: rv.badge as string, counts: rv.counts as string, line: rv.headline as string, phase: rv.phase as string,
    error: rv.error as string, errCls: state === 'degraded' ? 'warn' : state === 'disabled' ? 'off' : '',
    empty: (rv.empty as string[]).join('\n'), receipt: (rv.receipt as string[]).join('\n'),
    hint: rv.hint as string, hintWarn: !rv.hintBad,
    off: !!never || !up || busy || running,
    offTip: never || (!up ? '后端没在跑' : busy ? '有任务在跑' : running ? '重新初始化正在进行，做完才能再点' : '')
  };
});
</script>

<template>
  <section id="room-card" class="panel-card" aria-label="房间模型">
    <div class="card-head">
      <div class="card-head-left">
        <h2 class="card-title">房间模型</h2>
        <button id="room-counts" type="button" class="link-btn" data-tip="看房间清单" @click="ui.switchView('rooms')">{{ v.counts }}</button>
        <button v-if="audit.badge" id="room-audit-badge" type="button" class="st-pill bad" :data-tip="audit.badge.tip" @click="audit.focus()">{{ audit.badge.text }}</button>
      </div>
      <div class="card-tools">
        <button id="btn-room-rebuild" class="btn-sm" :aria-disabled="v.off ? 'true' : undefined" :data-tip="v.offTip || undefined" @click="status.confirmRebuildRooms()">重新初始化房间模型…</button>
      </div>
    </div>
    <div class="room-body">
      <span id="room-badge" class="st-pill" :class="v.tone">{{ v.badge }}</span>
      <div class="room-meta">
        <div id="room-line" class="room-line">{{ v.line }}</div>
        <div id="room-phase" class="room-sub">{{ v.phase }}</div>
        <div id="room-error" class="room-err" :class="v.errCls">{{ v.error }}</div>
        <div id="room-empty" class="room-sub room-pre" :class="{ hidden: !v.empty }">{{ v.empty }}</div>
        <div id="room-receipt" class="room-sub room-pre room-receipt" :class="{ hidden: !v.receipt }">{{ v.receipt }}</div>
        <div id="room-hint" class="room-err" :class="{ warn: v.hintWarn, hidden: !v.hint }">{{ v.hint }}</div>
      </div>
    </div>
  </section>
</template>
