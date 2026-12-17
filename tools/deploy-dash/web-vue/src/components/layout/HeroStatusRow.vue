<script setup lang="ts">
// 页面最上面三排：结论栏（一句结论、最要紧的问题和修复按钮、连接状态、一键启停、自检）、拿不到状态时的告警条、
// 增量同步开关加几枚标签和外链一排。各页都看得到。接替旧的 heroSet / heroFix / renderHero / renderSubRow / setLink，
// 以及 renderEmpty 里这三排的那一段（还没拿到过状态时的样子）。
import { computed } from 'vue';
import { safeUrl } from '../../domain/core.js';
import {
  RS_FORWARD_MAJORS,
  RS_FORWARD_ROLES,
  formatRsForwardUserLabel
} from '../../domain/rsForward';
import { backendNoDb, backendUnresponsive, enabledSvcs, hasProc, plantUiLinks } from '../../domain/status.js';
import { useFleetStore } from '../../stores/fleetStore';
import { useJobsStore } from '../../stores/jobsStore';
import { useRsForwardStore } from '../../stores/rsForwardStore';
import { useSiteStore } from '../../stores/siteStore';
import { useStatusStore, type ProblemAct } from '../../stores/statusStore';
import { useUiStore } from '../../stores/uiStore';
import AppIcon from '../icons/AppIcon.vue';
import { vSelectValue } from '../common/selectValue';
import DriftListPop from '../pops/DriftListPop.vue';
import NoticeListPop from '../pops/NoticeListPop.vue';
import ProblemListPop from '../pops/ProblemListPop.vue';

const ui = useUiStore();
const fleet = useFleetStore();
const status = useStatusStore();
const jobs = useJobsStore();
const rsForward = useRsForwardStore();

interface Off {
  off: boolean;
  tip: string;
}

// ── 结论：图标、一句话、几个服务里几个正常 ──
const o = computed(() => {
  if (status.ctx) return status.ctx.o;
  const cs = status.connNow;
  return cs === 'error' ? { key: cs, word: '拿不到状态', icon: 'x', tone: 'bad', count: '' }
    : cs === 'token' ? { key: cs, word: '需要访问令牌', icon: 'key', tone: 'warn', count: '' }
    : { key: 'loading', word: '正在读取状态', icon: 'dashed', tone: '', count: '' };
});

// ── 最要紧的那个问题（只在「部分异常」时写出来）和「另 N 项」 ──
const top = computed(() => {
  const c = status.ctx;
  return c && c.o.key === 'partial' ? c.problems[0] || null : null;
});
const moreN = computed(() => {
  const c = status.ctx;
  return c && c.o.key === 'partial' ? c.problems.length - 1 : 0;
});
function openProblems(e: MouseEvent): void {
  ui.popOpen(e.currentTarget as HTMLElement, ProblemListPop, { problems: status.ctx ? status.ctx.problems : [] });
}

// ── 修复按钮：没配置时是「开始配置」，配置不合法时是「改配置」，其余是最要紧那个问题自带的动作 ──
const fix = computed(() => {
  const c = status.ctx;
  if (!c) return null;
  let act: ProblemAct | null = null, off = false, tip = '', setup = false;
  if (c.o.key === 'unconfigured') { act = { label: '开始配置…' }; setup = true; }
  else if (c.o.key === 'badconfig') act = { label: '改配置…', kind: 'view', view: 'config' };
  else if (top.value && top.value.act) {
    act = top.value.act;
    // 有任务在跑时不能再动手；只是打开一个网页的不受这个限制
    if (c.busy && !act.href) { off = true; tip = c.busyTip; }
    else if (act.kind === 'restart-service' || act.kind === 'rebuild-rooms') {
      const dec = status.decide(act.kind === 'rebuild-rooms' ? 'rebuild_rooms' : 'restart', act.svc);
      if (!dec.allowed) { off = true; tip = dec.message || ''; }
    }
  }
  if (!act) return null;
  const href: string = act.href ? safeUrl(act.href, fleet.origin) : '';
  if (act.href && !href) return null;
  return { act, off, tip, ext: !!href, setup };
});
function runFix(): void {
  const f = fix.value;
  if (!f) return;
  if (f.setup) void useSiteStore().openSiteModal();
  else status.runAct(f.act);
}

// ── 打开网页、一键启动、全部停止、自检：能不能点，不能点时停上去看到的原因 ──
const btns = computed(() => {
  const c = status.ctx, st = status.lastStatus;
  if (!c || !st) {
    const none: Off = { off: true, tip: status.connNow === 'loading' ? '' : '现在拿不到状态' };
    return { up: none, down: none, doctor: none, web: none, upPrimary: false };
  }
  const key = c.o.key;
  const anyProc: boolean = enabledSvcs(st).some(hasProc);
  let upOff = false, upTip = '', downOff = false, downTip = '', docOff = false, docTip = '';
  if (c.down) { upOff = downOff = docOff = true; upTip = downTip = docTip = '现在拿不到状态'; }
  else if (c.busy && !c.initCancel) {
    upOff = downOff = docOff = true; upTip = downTip = docTip = c.busyTip;
    if (key === 'starting' && c.job) downTip = '启动任务不能中途取消';
  }
  else if (key === 'unconfigured') { upOff = downOff = true; upTip = downTip = '先完成配置'; }
  else if (key === 'badconfig') { upOff = true; upTip = '配置不合法，先改配置'; downOff = !anyProc; downTip = anyProc ? '' : '已经都停了'; }
  else if (key === 'stopped') { downOff = true; downTip = '已经都停了'; }
  else if (key === 'ok') { upOff = true; upTip = '都在运行'; }
  else { downOff = !anyProc; downTip = anyProc ? '' : '已经都停了'; }
  if (c.initCancel && !c.down) {
    docOff = true; docTip = c.busyTip;
    const why = `会先取消${c.busyTip.replace(/^正在跑：/, '正在跑的')}`;
    if (!upOff) upTip = why;
    if (!downOff) downTip = why;
  }
  const dUp = status.decide('up'), dDown = status.decide('down');
  if (!dUp.allowed && !upOff) { upOff = true; upTip = dUp.message || ''; }
  if (!dDown.allowed && !downOff) { downOff = true; downTip = dDown.message || ''; }
  const fe = (st.services || []).find((s: { name: string }) => s.name === 'frontend');
  const feOk = !!(fe && fe.state === 'ok') && !c.down;
  return {
    up: { off: upOff, tip: upTip },
    down: { off: downOff, tip: downTip },
    doctor: { off: docOff, tip: docTip || '检查配置和运行环境，看现在能不能启动' },
    web: { off: !feOk, tip: feOk ? (((st.urls && safeUrl(st.urls.frontend, fleet.origin)) || '') as string) : '前端没在跑' },
    upPrimary: key === 'stopped' && !upOff
  };
});

// ── 增量同步开关 ──
const queue = computed(() => {
  const c = status.ctx, st = status.lastStatus;
  if (!c || !st) return { on: false, off: true, tip: '', desc: '—' };
  const bh = st.backend;
  if (!bh || c.down) {
    const tip = c.down ? '现在拿不到状态' : backendNoDb(st) ? '后端连不上数据库，现在改不了' : backendUnresponsive(st) ? '后端健康检查未响应，现在改不了' : '后端没在跑，现在改不了';
    return { on: false, off: true, tip, desc: '—' };
  }
  const on = !bh.queue_paused;
  return { on, off: false, tip: on ? '开着：队列正常出队。点一下暂停。' : '已暂停：排队的任务先不跑。点一下恢复。', desc: on ? '开' : '已暂停' };
});

// ── 几枚标签：配置不一致、自检没过、通知、别处占着启停的锁 ──
// sig：哪一枚的内容变了，整排标签就整个重画（旧实现是整段替换）：从某一枚打开的清单会跟着收起，不留一份过时的
const chips = computed(() => {
  const c = status.ctx, st = status.lastStatus;
  if (!c || !st) return { sig: '', drift: 0, doctor: null, notices: 0, lock: null };
  const drift: number = (st.drift || []).length;
  const df = jobs.doctorFinding;
  const doctor = df ? { job: Number(df.jobId), n: df.n } : null;
  const notices = status.recentNotices.length;
  const lock = c.extLock ? { cmd: String(c.extLock.command || '命令'), tip: c.busyTip + '\n等它结束后才能启停。' } : null;
  return { sig: [drift, doctor ? doctor.job + ':' + doctor.n : '', notices, lock ? lock.cmd + lock.tip : ''].join('|'), drift, doctor, notices, lock };
});
function openDrift(e: MouseEvent): void {
  ui.popOpen(e.currentTarget as HTMLElement, DriftListPop, { drift: (status.lastStatus && status.lastStatus.drift) || [] });
}
function openNotices(e: MouseEvent): void {
  ui.popOpen(e.currentTarget as HTMLElement, NoticeListPop, { notices: status.recentNotices });
}

// ── 外链：plant3d-web、plant-ui、后端界面。地址不安全或还没有时置灰；给了原因的，置灰的链接也接鼠标和键盘焦点，停上去看到原因 ──
interface LinkView {
  href: string;
  cls: string;
  off?: 'true';
  tabindex?: string;
  tip?: string;
}
function linkView(url: unknown, why = ''): LinkView {
  const safe: string = safeUrl(url, fleet.origin);
  return safe
    ? { href: safe, cls: '', tip: safe }
    : { href: '#', cls: why ? 'off why' : 'off', off: 'true', tabindex: why ? undefined : '-1', tip: why || undefined };
}
const links = computed(() => {
  const st = status.lastStatus;
  if (!status.ctx || !st) return { web: linkView(''), api: linkView(''), be: linkView(''), beOn: false };
  const pui = plantUiLinks(st, fleet.origin);
  const rs = ((st.services) || []).find((s: { name: string }) => s.name === 'rs_server');
  const viaRs = !!(rs && rs.enabled !== false && rs.state !== 'disabled' && safeUrl(st.urls && st.urls.rs_server, fleet.origin));
  const apiUrl = viaRs && pui.plantUi ? rsForward.resolveRsUrl(pui.plantUi) : pui.plantUi;
  const apiView = linkView(apiUrl, pui.why);
  if (viaRs && pui.plantUi && rsForward.selectedUser) {
    const uLabel = formatRsForwardUserLabel(rsForward.selectedUser);
    const mLabel = RS_FORWARD_MAJORS.find((m) => m.value === rsForward.major)?.label || rsForward.major;
    apiView.tip = `${apiUrl}\n带入测试人员：${uLabel} · ${mLabel} · ${rsForward.role}`;
  }
  return { web: linkView(st.urls && st.urls.frontend), api: apiView, be: linkView(pui.backend), beOn: !!pui.backend };
});

const rsForwardBar = computed(() => {
  const st = status.lastStatus;
  if (!status.ctx || !st) return { show: false, rsOk: false, userTip: '', hasUser: false };
  const rs = ((st.services) || []).find((s: { name: string }) => s.name === 'rs_server');
  const show = !!(rs && rs.enabled !== false && rs.state !== 'disabled' && safeUrl(st.urls && st.urls.rs_server, fleet.origin));
  if (!show) return { show: false, rsOk: false, userTip: '', hasUser: false };
  const rsOk = rs.state === 'ok';
  const hasUser = !!rsForward.selectedUser;
  const parts: string[] = [];
  if (rsForward.error) parts.push(rsForward.error);
  else if (rsForward.fallbackReason) parts.push(rsForward.fallbackReason);
  else if (rsForward.source) parts.push(`来源：${rsForward.source === 'puhua' ? '普华人员库' : 'PDMS USER'}（共 ${rsForward.users.length} 人）`);
  else if (rsForward.loading) parts.push('正在加载测试人员…');
  else if (!rsOk) parts.push('rs-server 未就绪，起好后自动拉取人员列表');
  if (rsForward.selectedUser) {
    parts.push(`跳转携带：${formatRsForwardUserLabel(rsForward.selectedUser)} · ${rsForward.major} · ${rsForward.role}`);
  } else {
    parts.push('选择人员后，点击 plant-ui 或 rs-server 将通过 /forward 带入人员信息');
  }
  return { show, rsOk, userTip: parts.join('\n'), hasUser };
});

function onForwardUserChange(e: Event): void {
  rsForward.setSelectedCode((e.target as HTMLSelectElement).value);
}
function onForwardMajorChange(e: Event): void {
  rsForward.setMajor((e.target as HTMLSelectElement).value);
}
function onForwardRoleChange(e: Event): void {
  rsForward.setRole((e.target as HTMLSelectElement).value);
}
</script>

<template>
  <div class="hero-row">
    <div class="hero-state">
      <span id="hero-icon" class="hero-icon" :class="o.tone" aria-hidden="true"><span v-if="o.tone === 'busy'" class="spin"></span><AppIcon v-else :name="o.icon || 'dashed'" /></span>
      <h1 class="hero-title"><span id="hero-title">{{ o.word }}</span><span id="hero-count" class="hero-count">{{ o.count || '' }}</span></h1>
      <span id="hero-problem" class="hero-problem" :class="[top ? top.sev : '', { hidden: !top || !top.text }]" :data-tip="(top && top.sub) || undefined">{{ top ? top.text : '' }}</span>
      <button id="hero-fix-btn" class="primary" :class="{ hidden: !fix }" :aria-disabled="fix && fix.off ? 'true' : undefined" :data-tip="(fix && fix.tip) || undefined" @click="runFix"><template v-if="fix">{{ fix.act.label }}<AppIcon v-if="fix.ext" name="ext" cls="sm" /></template></button>
      <button id="hero-more" class="link-btn" :class="{ hidden: !(moreN > 0) }" aria-haspopup="true" aria-expanded="false" @click="openProblems">{{ moreN > 0 ? `另 ${moreN} 项` : '' }}</button>
    </div>
    <div class="hero-actions">
      <span id="live-stamp" class="live-stamp" :class="status.connView.stampCls" tabindex="0" :data-tip="status.connView.tip || undefined"><span id="conn-dot" class="dot" :class="status.connView.dotCls"></span><span id="conn-text">{{ status.connView.text }}</span></span>
      <button id="btn-open-web" :aria-disabled="btns.web.off ? 'true' : undefined" :data-tip="btns.web.tip || undefined" @click="status.openFrontend()">打开网页<AppIcon name="ext" cls="sm" /></button>
      <button id="btn-up" :class="{ primary: btns.upPrimary }" :aria-disabled="btns.up.off ? 'true' : undefined" :data-tip="btns.up.tip || undefined" @click="status.startStack()"><AppIcon name="play" cls="sm" />一键启动</button>
      <button id="btn-down" :aria-disabled="btns.down.off ? 'true' : undefined" :data-tip="btns.down.tip || undefined" @click="status.confirmDown()"><AppIcon name="square" cls="sm" />全部停止…</button>
      <button id="btn-doctor" :aria-disabled="btns.doctor.off ? 'true' : undefined" :data-tip="btns.doctor.tip || undefined" @click="jobs.runJob('doctor', {}, false)">自检</button>
      <button id="btn-refresh" class="icon-btn" aria-label="立即刷新" data-tip="立即重新检查一遍" @click="status.refreshNow()"><AppIcon name="restart" /></button>
    </div>
  </div>

  <div id="page-alert" class="page-alert" :class="{ hidden: !status.connView.alertOn }" role="alert">
    <AppIcon name="alert" />
    <span id="page-alert-text" class="pa-text">{{ status.connView.alertText }}</span>
    <button id="page-alert-btn" class="btn-sm" @click="status.retryNow()">{{ status.connView.alertBtn }}</button>
  </div>

  <div class="sub-row">
    <div class="sub-left">
      <button id="queue-toggle" type="button" class="toggle-wrap" role="switch" :aria-checked="queue.on ? 'true' : 'false'" :aria-disabled="queue.off ? 'true' : undefined" :data-tip="queue.tip || undefined" @click="status.toggleQueue()">
        <span id="queue-switch" class="switch" :class="{ on: queue.on }"></span>
        <span>增量同步</span>
        <span id="queue-desc" class="toggle-desc">{{ queue.desc }}</span>
      </button>
      <button @click="ui.switchView('dbnums')">生成模型…</button>
      <span id="hero-chips" class="chips"><button v-if="chips.drift" :key="chips.sig + '/drift'" type="button" class="chip warn" data-chip="drift" aria-haspopup="true" aria-expanded="false" @click="openDrift"><AppIcon name="alert" cls="sm" />配置不一致 {{ chips.drift }}</button><button v-if="chips.doctor" :key="chips.sig + '/doctor'" type="button" class="chip warn" data-chip="doctor" :data-job="chips.doctor.job" @click="jobs.showJob(chips.doctor.job)"><AppIcon name="alert" cls="sm" />自检 {{ chips.doctor.n }} 项</button><button v-if="chips.notices" :key="chips.sig + '/notices'" type="button" class="chip" data-chip="notices" aria-haspopup="true" aria-expanded="false" @click="openNotices"><AppIcon name="info" cls="sm" />通知 {{ chips.notices }}</button><span v-if="chips.lock" :key="chips.sig + '/lock'" class="chip" tabindex="0" :data-tip="chips.lock.tip"><AppIcon name="clock" cls="sm" />另一个 {{ chips.lock.cmd }} 在跑</span></span>
    </div>
    <div class="sub-right">
      <div v-if="rsForwardBar.show" id="rs-forward-bar" class="rs-forward-bar">
        <div class="select-wrap rs-forward-user-wrap" :data-tip="rsForwardBar.userTip || undefined">
          <select id="rs-forward-user" v-select-value="rsForward.selectedUser ? rsForward.selectedCode : ''" aria-label="rs-server 测试人员" :disabled="rsForward.loading && !rsForward.users.length" @change="onForwardUserChange">
            <option value="">不带人员</option>
            <option v-for="u in rsForward.users" :key="u.code" :value="u.code">{{ formatRsForwardUserLabel(u) }}</option>
          </select>
        </div>
        <div class="select-wrap rs-forward-opt-wrap" data-tip="rs-server 跳转专业">
          <select id="rs-forward-major" v-select-value="rsForward.major" aria-label="rs-server 测试专业" :disabled="!rsForwardBar.hasUser" @change="onForwardMajorChange">
            <option v-for="m in RS_FORWARD_MAJORS" :key="m.value" :value="m.value">{{ m.label }}</option>
          </select>
        </div>
        <div class="select-wrap rs-forward-opt-wrap" data-tip="rs-server 跳转角色">
          <select id="rs-forward-role" v-select-value="rsForward.role" aria-label="rs-server 测试角色" :disabled="!rsForwardBar.hasUser" @change="onForwardRoleChange">
            <option v-for="r in RS_FORWARD_ROLES" :key="r.value" :value="r.value">{{ r.label }}</option>
          </select>
        </div>
        <button id="rs-forward-refresh" type="button" class="btn-sm ghost icon-only" aria-label="刷新 rs-server 测试人员" :disabled="rsForward.loading || !rsForwardBar.rsOk" :data-tip="rsForwardBar.rsOk ? '刷新 rs-server 测试人员' : 'rs-server 起好后可刷新人员列表'" @click="rsForward.loadUsers(true)"><AppIcon name="restart" cls="sm" /></button>
      </div>
      <a id="link-web" class="ext-link" :class="links.web.cls" :href="links.web.href" target="_blank" rel="noopener" :aria-disabled="links.web.off" :tabindex="links.web.tabindex" :data-tip="links.web.tip">plant3d-web<AppIcon name="ext" cls="sm" /></a>
      <a id="link-api" class="ext-link" :class="links.api.cls" :href="links.api.href" target="_blank" rel="noopener" :aria-disabled="links.api.off" :tabindex="links.api.tabindex" :data-tip="links.api.tip">plant-ui<AppIcon name="ext" cls="sm" /></a>
      <a id="link-be" class="ext-link" :class="[links.be.cls, { hidden: !links.beOn }]" :href="links.be.href" target="_blank" rel="noopener" :aria-disabled="links.be.off" :tabindex="links.be.tabindex" :data-tip="links.be.tip">后端界面<AppIcon name="ext" cls="sm" /></a>
    </div>
  </div>
</template>
