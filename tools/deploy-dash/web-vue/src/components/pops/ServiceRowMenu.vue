<script setup lang="ts">
// 旧的 openSvcMenu()：服务表每行最右边「更多操作」的菜单：看日志、打开网页、启动或重启、停止、恢复自动重启、设置、版本与升级。
// 置灰的项点了不执行，只亮出原因（uiStore 统一拦）。
import { computed } from 'vue';
import { upgradeOffWhy } from '../../domain/servers.js';
import {
  activeJob, cancellableInit, canStopSingleService, hasProc, hasWatchdogCap, rsServerDownReason, serviceWebUrl, singleStopDisabledTip
} from '../../domain/status.js';
import { useFleetStore } from '../../stores/fleetStore';
import { useLogStore } from '../../stores/logStore';
import { useStatusStore } from '../../stores/statusStore';
import { useUpgradeStore } from '../../stores/upgradeStore';
import AppIcon from '../icons/AppIcon.vue';

const props = defineProps<{ name: string }>();

const upgrade = useUpgradeStore();
const fleet = useFleetStore();
const status = useStatusStore();
const log = useLogStore();

interface Off {
  off: boolean;
  tip: string;
}
const ON: Off = { off: false, tip: '' };

// 菜单项随状态响应式重算：打开期间采样失效、任务变化都即时反映；启停权限与执行函数共用 status.decide。
const m = computed(() => {
  const st = status.lastStatus;
  const s = ((st && st.services) || []).find((x: { name: string }) => x.name === props.name) || null;
  const cs = status.connNow;
  const noConn = cs === 'error' || cs === 'token';
  const initCancel = !noConn && cancellableInit(activeJob(st));
  const busy = !!s && ((!!(activeJob(st) || (st.lock && st.lock.held)) && !initCancel) || noConn);
  const initTip: string | undefined = initCancel ? '会先取消正在跑的生成模型' : undefined;
  const busyTip = cs === 'token' ? '需要访问令牌' : cs === 'error' ? '现在拿不到状态' : '有任务正在运行';
  const off: Off = busy ? { off: true, tip: busyTip } : ON;
  const canStop: boolean = canStopSingleService(fleet.agentInfo);
  const stopBlocked = !!s && hasProc(s) && !canStop;
  const stopTip: string = singleStopDisabledTip(fleet.agentInfo);
  const stopOff: Off = busy ? off : initCancel ? { off: true, tip: '有任务正在运行' } : (!canStop ? { off: true, tip: stopTip } : ON);
  const restartOff: Off = busy ? off : (stopBlocked ? { off: true, tip: stopTip } : ON);
  const enabled = !!s && s.enabled !== false && s.state !== 'disabled';
  const webUrl: string = enabled ? serviceWebUrl(s, st, fleet.activeBase, fleet.origin) : '';
  const webOff: Off = s && s.state !== 'ok' ? { off: true, tip: s.name === 'rs_server' ? rsServerDownReason(s) : '服务还没起好' } : ON;
  const stopped = !!s && s.state === 'stopped';
  const showStop = enabled && hasProc(s);
  const downOff: Off = noConn ? { off: true, tip: busyTip } : ON;
  // 守护把它暂停了（规范 045）：恢复不是任务，有任务在跑也能点；没有令牌只能看
  const wdSvc = st && st.watchdog && st.watchdog.enabled && hasWatchdogCap(fleet.agentInfo)
    ? (st.watchdog.services || []).find((x: { service: string }) => x.service === props.name) : null;
  const showWdResume = !!(wdSvc && wdSvc.paused);
  const wdOff: Off = downOff.off ? downOff : (fleet.getActiveToken() ? ON : { off: true, tip: '没有填访问令牌，现在只能看；要恢复先填令牌' });
  // 看着默认站点以外的站点：置灰，提示说明升级只对默认站点
  const upWhy: string = upgradeOffWhy(fleet.curSite);
  const upOff: Off = upWhy ? { off: true, tip: upWhy } : downOff;
  const dStart = status.decide('start', props.name), dRestart = status.decide('restart', props.name), dStop = status.decide('stop', props.name);
  const offOf = (x: { allowed: boolean; message?: string }): Off => (x.allowed ? ON : { off: true, tip: x.message || '' });
  return { st, s, cs, noConn, initCancel, busy, initTip, busyTip, off, canStop, stopBlocked, stopTip, stopOff, restartOff, enabled, webUrl, webOff, stopped, showStop, downOff, wdSvc, showWdResume, wdOff, upWhy, upOff, startOff: offOf(dStart), restartOp: offOf(dRestart), stopOp: offOf(dStop), initHint: dStart.allowed && dStart.cancelInitFirst ? dStart.message : undefined };
});
const st = computed(() => m.value.st);
const s = computed(() => m.value.s);
const cs = computed(() => m.value.cs);
const noConn = computed(() => m.value.noConn);
const initCancel = computed(() => m.value.initCancel);
const busy = computed(() => m.value.busy);
const initTip = computed(() => m.value.initTip);
const busyTip = computed(() => m.value.busyTip);
const off = computed(() => m.value.off);
const canStop = computed(() => m.value.canStop);
const stopBlocked = computed(() => m.value.stopBlocked);
const stopTip = computed(() => m.value.stopTip);
const stopOff = computed(() => m.value.stopOff);
const restartOff = computed(() => m.value.restartOff);
const enabled = computed(() => m.value.enabled);
const webUrl = computed(() => m.value.webUrl);
const webOff = computed(() => m.value.webOff);
const stopped = computed(() => m.value.stopped);
const showStop = computed(() => m.value.showStop);
const downOff = computed(() => m.value.downOff);
const wdSvc = computed(() => m.value.wdSvc);
const showWdResume = computed(() => m.value.showWdResume);
const wdOff = computed(() => m.value.wdOff);
const upWhy = computed(() => m.value.upWhy);
const upOff = computed(() => m.value.upOff);
const startOff = computed(() => m.value.startOff);
const restartOp = computed(() => m.value.restartOp);
const stopOp = computed(() => m.value.stopOp);
const initHint = computed(() => m.value.initHint);

const dis = (o: Off) => (o.off ? 'true' : undefined);
const tip = (o: Off) => (o.off ? o.tip : undefined);
</script>

<template>
  <template v-if="s">
    <button type="button" class="pop-item" role="menuitem" data-pop-act="log" :data-svc="name" @click="log.focusLog(name)"><AppIcon name="file" />看日志</button>
    <button v-if="webUrl" type="button" class="pop-item" role="menuitem" :aria-disabled="dis(webOff)" :data-tip="tip(webOff)" data-pop-act="open-web" :data-svc="name" @click="status.openServiceWeb(name, false)"><AppIcon name="ext" />{{ name === 'rs_server' ? '打开 rs-plant' : '打开网页' }}</button>
    <template v-if="enabled">
      <button v-if="stopped" type="button" class="pop-item" role="menuitem" :aria-disabled="dis(startOff)" :data-tip="tip(startOff) || initHint" data-pop-act="start" :data-svc="name" @click="status.startSingleService(name)"><AppIcon name="play" />启动</button>
      <button v-else type="button" class="pop-item" role="menuitem" :aria-disabled="dis(restartOp)" :data-tip="tip(restartOp) || initHint" data-pop-act="restart" :data-svc="name" @click="status.restartSingleService(name)"><AppIcon name="restart" />重启</button>
      <button v-if="showStop" type="button" class="pop-item danger" role="menuitem" :aria-disabled="dis(stopOp)" :data-tip="tip(stopOp) || initHint" data-pop-act="stop" :data-svc="name" @click="status.stopSingleService(name)"><AppIcon name="square" />停止…</button>
    </template>
    <button v-if="showWdResume" type="button" class="pop-item" role="menuitem" :aria-disabled="dis(wdOff)" :data-tip="tip(wdOff)" data-pop-act="wd-resume" :data-svc="name" @click="status.resumeWatchdog(name)"><AppIcon name="play" />恢复自动重启</button>
    <div class="pop-sep"></div>
    <button type="button" class="pop-item" role="menuitem" data-pop-act="config" :data-svc="name" @click="status.openServiceConfig(name)"><AppIcon name="gear" />设置…</button>
    <button type="button" class="pop-item" role="menuitem" :aria-disabled="dis(upOff)" :data-tip="tip(upOff)" data-pop-act="upgrade" :data-svc="name" @click="upgrade.openUpgradeModal(name)"><AppIcon name="upgrade" />版本与升级…</button>
  </template>
</template>
