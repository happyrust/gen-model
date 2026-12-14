<script setup lang="ts">
// 服务表的一行（旧的 svcRow、svcStateCell、watchdogLineHtml）：名字和端口、状态（下面可能挂一句服务守护的话）、
// 近 15 分钟的状态格子、CPU、内存、已运行多久、版本、操作按钮。
// 点行的空白处：日志换成这个服务的。点名字：rs-server 是打开它的网页（顺手换日志），别的服务是去看日志。
import { computed } from 'vue';
import { fmtDateTime, fmtDur, fmtGb, fmtMem, fmtPct, fmtSpan, parseTs, srvNow } from '../../domain/core.js';
import {
  TICK_TIP, WAIT_LONG_MS, canStopSingleService, essentialLine, hasProc, reasonPhrase, rsServerDownReason, serviceWebUrl, singleStopDisabledTip, stateWord, svcBusyWord,
  watchdogLine
} from '../../domain/status.js';
import SparkLine from '../../components/common/SparkLine.vue';
import TickCells from '../../components/common/TickCells.vue';
import AppIcon from '../../components/icons/AppIcon.vue';
import SvcIcon from '../../components/icons/SvcIcon.vue';
import EssentialDetailPop from '../../components/pops/EssentialDetailPop.vue';
import ServiceRowMenu from '../../components/pops/ServiceRowMenu.vue';
import { useFleetStore } from '../../stores/fleetStore';
import { useLogStore } from '../../stores/logStore';
import { useRsForwardStore } from '../../stores/rsForwardStore';
import { useStatusStore, type HistPoint, type StatusCtx } from '../../stores/statusStore';
import { useUiStore } from '../../stores/uiStore';
import { formatRsForwardUserLabel } from '../../domain/rsForward';
import ServiceVersionCell from './ServiceVersionCell.vue';

// 代理答复里的一项：字段按接口约定取，这一层不逐个定类型
type Data = any;

const props = defineProps<{ s: Data; ctx: StatusCtx }>();

const ui = useUiStore();
const fleet = useFleetStore();
const status = useStatusStore();
const log = useLogStore();
const rsForward = useRsForwardStore();

const r = computed(() => {
  const s = props.s, c = props.ctx, st = status.lastStatus;
  const name: string = s.name, title: string = s.title || s.name;
  const enabled = s.enabled !== false && s.state !== 'disabled';
  const proc = s.pid > 0;
  const g = (st && st.guard) || {};
  const busyWord: string = svcBusyWord(s, c.job);

  // 名字下面的一行小字：端口和进程号
  const port = s.port ? '端口 ' + s.port : '';
  const pid = enabled ? (proc ? 'PID ' + s.pid : 'PID —') : '';
  const rawRsOpenUrl: string = name === 'rs_server' && enabled && s.state === 'ok' ? serviceWebUrl(s, st, fleet.activeBase, fleet.origin) : '';
  const rsOpenUrl: string = rawRsOpenUrl ? rsForward.resolveRsUrl(rawRsOpenUrl) : '';
  const ttlTip = name === 'rs_server'
    ? (rsOpenUrl
      ? (rsForward.selectedUser
        ? `打开 rs-plant（${formatRsForwardUserLabel(rsForward.selectedUser)} · ${rsForward.major} · ${rsForward.role}）`
        : `打开 rs-plant（${rsOpenUrl}）`)
      : (enabled ? `${rsServerDownReason(s)}，点击看日志` : `看 ${title} 的日志`))
    : `看 ${title} 的日志`;

  // 状态一格。kind 决定画法，why 是状态词后面跟的简短原因
  const tipParts: string[] = [];
  if (s.checked) tipParts.push('查的是：' + s.checked);
  if (s.reason) tipParts.push('结果：' + s.reason);
  if (s.next) tipParts.push('下一步：' + s.next);
  const degr = name === 'backend' ? c.problems.find((p) => p.key === 'degraded') : null;
  const essBad = name === 'backend' ? c.problems.find((p) => p.key === 'essential') : null;
  const bh = c.bh !== undefined ? c.bh : ((st && st.backend) || null);
  const ess = name === 'backend' ? essentialLine(bh) : null;
  let kind: string, why = '', dur = '';
  if (busyWord === '排队') kind = 'queued';
  else if (busyWord) kind = 'busy';
  else if (!enabled) kind = 'disabled';
  else if (s.state === 'ok' && essBad) {
    // 没全部入库：标红，原因写在旁边（太长只留开头，全文在悬停提示里）。
    const rawWhy = String(essBad.why || '');
    kind = 'essbad';
    why = rawWhy.length > 36 ? rawWhy.slice(0, 36) + '…' : rawWhy;
    tipParts.push(essBad.text);
    if (essBad.sub) tipParts.push(essBad.sub);
  }
  else if (s.state === 'ok' && degr) {
    kind = 'degraded';
    why = degr.why || '';
    if (degr.sub) tipParts.push(degr.sub);
    if (ess) tipParts.push(ess.text);
  }
  else if (s.state === 'ok' && ess && ess.tone === 'busy') { kind = 'essbusy'; why = ess.text; }
  else if (s.state === 'ok' && ess) { kind = 'ok'; why = ess.text; }
  else if (s.state === 'ok') kind = 'ok';
  else if (s.state === 'bad') { kind = 'bad'; why = reasonPhrase(s); }
  else if (s.state === 'waiting') {
    const ms = status.waitingMsOf(s);
    if (ms > WAIT_LONG_MS) { kind = 'waitlong'; why = reasonPhrase(s) || fmtDur(ms); }
    else { kind = 'waiting'; dur = fmtSpan(ms); }
  }
  else if (s.state === 'stopped') kind = 'stopped';
  else { kind = 'other'; why = reasonPhrase(s); }

  // 状态下面服务守护的那一句（规范 045）：代理不会守护时没有
  const wd = c.wd;
  const wdLine = wd ? watchdogLine((wd.services || []).find((x: Data) => x.service === name) || null, !!wd.enabled, s) : null;

  const over = name === 'backend' && g.max_backend_gb > 0 && s.mem_gb > g.max_backend_gb;
  const t0: number = parseTs(s.started_at);

  // 操作按钮：有任务在跑、拿不到状态时置灰；后端不支持单独停止时，跑着的服务不能重启
  const stopBlocked = hasProc(s) && !canStopSingleService(fleet.agentInfo);
  const off = (c.busy && !c.initCancel) || c.down;
  const initTip = !off && c.initCancel ? '会先取消正在跑的生成模型' : '';
  const offTip = off ? (c.down ? '现在拿不到状态' : c.busyTip) : '';
  const dRestart = status.decide('restart', s.name), dStart = status.decide('start', s.name);
  const restartOff = off || stopBlocked || !dRestart.allowed;
  const restartTip = off ? offTip : (stopBlocked ? (singleStopDisabledTip(fleet.agentInfo) as string) : (dRestart.message || ''));
  const startOff = off || !dStart.allowed;
  const startTip = off ? offTip : (dStart.allowed ? '' : (dStart.message || ''));
  const showLog = enabled && s.state === 'bad' && !busyWord;
  const stopped = s.state === 'stopped';

  return {
    name, title, enabled, proc, busyWord,
    cls: { selected: name === log.logSource, dim: c.o.key === 'unconfigured' },
    port, pid, pidSep: port ? ' · ' : '', subDash: !port && !pid,
    subTip: proc && s.ours === false ? '这个进程不是本套起的' : '',
    rsOpenUrl, ttlTip,
    kind, why, dur, tip: tipParts.join('\n'), stateWord: stateWord(s.state) as string,
    wdLine: wdLine && wdLine.text ? wdLine : null,
    cpu: proc && typeof s.cpu_pct === 'number' ? (fmtPct(s.cpu_pct) as string) : '',
    mem: proc && typeof s.mem_gb === 'number' ? (fmtMem(s.mem_gb) as string) : '',
    over, overTip: over ? `超过上限 ${fmtGb(g.max_backend_gb)} GB` : '',
    up: proc && !isNaN(t0) ? (fmtDur(srvNow(status.clockOffset) - t0) as string) : '',
    upTip: proc && !isNaN(t0) ? `起于 ${fmtDateTime(s.started_at)}` : '',
    off, offTip, startOff, startTip, restartOff, restartTip, initTip, showLog, stopped,
    // 按钮这一格的内容变了（状态换了、置灰了）就整格重画（旧实现是整格替换）：从这一行打开的菜单会跟着收起，不留一份过时的
    actsSig: [enabled, showLog, stopped, off, offTip, startOff, startTip, restartOff, restartTip, initTip, title].join('|')
  };
});

const pickState = (p: HistPoint): string => p.s[props.s.name] || '';
const cpuPoints = computed(() => status.hist.map((p) => ({ t: p.t, v: p.c[props.s.name] })));
const memPoints = computed(() => status.hist.map((p) => ({ t: p.t, v: p.m[props.s.name] })));

function onTitle(): void {
  if (props.s.name === 'rs_server') status.openServiceWeb(props.s.name, true);
  else log.focusLog(props.s.name);
}
function onRow(e: MouseEvent): void {
  const t = e.target as Element | null;
  if (!t || t.closest('button, a, input')) return;
  // 正在拖选这一行里的字：不算点行
  if (String(window.getSelection && window.getSelection()).trim()) return;
  log.setLogSource(props.s.name);
}
function openMenu(e: MouseEvent): void {
  ui.popOpen(e.currentTarget as HTMLElement, ServiceRowMenu, { name: props.s.name }, { align: 'end', role: 'menu' });
}
function openEssentialDetail(e: MouseEvent): void {
  ui.popOpen(e.currentTarget as HTMLElement, EssentialDetailPop, {});
}
</script>

<template>
  <tr class="svc-row" :class="r.cls" :data-svc="r.name" @click="onRow">
    <td class="col-svc"><div class="svc-name"><span class="svc-ico"><SvcIcon :name="r.name" /></span><span class="svc-text"><button type="button" class="svc-ttl" :data-open-svc="r.name === 'rs_server' ? r.name : undefined" :data-log="r.name === 'rs_server' ? undefined : r.name" :data-tip="r.ttlTip" @click="onTitle">{{ r.title }}<AppIcon v-if="r.rsOpenUrl" name="ext" cls="sm" /></button><span class="svc-sub" :data-tip="r.subTip || undefined"><template v-if="r.subDash">—</template><template v-else>{{ r.port }}<span v-if="r.pid" class="svc-pid">{{ r.pidSep }}{{ r.pid }}</span></template></span></span></div></td>
    <td class="col-state"><span class="st" :tabindex="r.tip ? '0' : undefined" :data-tip="r.tip || undefined"><span v-if="r.kind === 'queued'" class="st-why">排队</span><template v-else-if="r.kind === 'busy'"><span class="spin"></span>{{ r.busyWord }}</template><span v-else-if="r.kind === 'disabled'" class="st-pill dis">未启用</span><template v-else-if="r.kind === 'essbad'"><span class="st-pill warn"><AppIcon name="alert" />必备数据部分跳过</span><span class="st-why">{{ r.why }}</span><button type="button" class="link-btn" data-act="essential-detail" @click.stop="openEssentialDetail">查看详情</button></template><template v-else-if="r.kind === 'degraded'"><span class="st-pill warn"><AppIcon name="alert" />降级</span><span class="st-why">{{ r.why }}</span></template><template v-else-if="r.kind === 'essbusy'"><span class="spin"></span>{{ r.why }}</template><template v-else-if="r.kind === 'ok'"><span class="dot ok"></span>正常<span v-if="r.why" class="st-why">{{ r.why }}</span></template><template v-else-if="r.kind === 'bad'"><span class="st-pill bad"><AppIcon name="x" />异常</span><span v-if="r.why" class="st-why">{{ r.why }}</span></template><template v-else-if="r.kind === 'waitlong'"><span class="st-pill warn"><AppIcon name="alert" />等待</span><span class="st-why">{{ r.why }}</span></template><template v-else-if="r.kind === 'waiting'"><AppIcon name="clock" />等待<span class="st-dur">{{ r.dur }}</span></template><span v-else-if="r.kind === 'stopped'" class="st-pill off"><AppIcon name="square" />已停止</span><template v-else><span class="st-pill off">{{ r.stateWord }}</span><span class="st-why">{{ r.why }}</span></template></span><span v-if="r.wdLine" class="wd-line" :class="r.wdLine.tone" :data-tip="r.wdLine.tip || undefined">{{ r.wdLine.text }}</span></td>
    <td class="col-hist"><div v-if="r.enabled" class="ticks mini" :data-tip="TICK_TIP"><TickCells :pick="pickState" /></div><span v-else class="dash">—</span></td>
    <td class="col-cpu num"><span v-if="r.cpu" class="metric"><SparkLine :points="cpuPoints" :floor="10" /><span class="metric-val">{{ r.cpu }}</span></span><span v-else class="dash">—</span></td>
    <td class="col-mem num"><span v-if="r.mem" class="metric" :data-tip="r.overTip || undefined"><SparkLine :points="memPoints" :floor="0.1" /><span class="metric-val" :class="{ bad: r.over }">{{ r.mem }}</span></span><span v-else class="dash">—</span></td>
    <td class="col-up"><span v-if="r.up" :data-tip="r.upTip">{{ r.up }}</span><span v-else class="dash">—</span></td>
    <td class="col-ver"><ServiceVersionCell :s="s" /></td>
    <td class="col-act"><div :key="r.actsSig" class="row-acts"><button v-if="r.showLog" type="button" class="btn-sm ghost" :data-log="r.name" @click="log.focusLog(r.name)">日志</button><template v-if="r.enabled"><button v-if="r.stopped" type="button" class="btn-sm" data-act="start" :data-svc="r.name" :aria-disabled="r.startOff ? 'true' : undefined" :data-tip="r.startOff ? r.startTip : (r.initTip || undefined)" @click="status.startSingleService(r.name)"><AppIcon name="play" cls="sm" />启动</button><button v-else type="button" class="btn-sm" data-act="restart" :data-svc="r.name" :aria-disabled="r.restartOff ? 'true' : undefined" :data-tip="r.restartOff ? r.restartTip : (r.initTip || undefined)" @click="status.restartSingleService(r.name)"><AppIcon name="restart" cls="sm" />重启</button></template><button type="button" class="btn-sm ghost icon-only" data-act="menu" :data-svc="r.name" aria-haspopup="menu" aria-expanded="false" :aria-label="`${r.title} 的更多操作`" @click="openMenu"><AppIcon name="more" /></button></div></td>
  </tr>
</template>
