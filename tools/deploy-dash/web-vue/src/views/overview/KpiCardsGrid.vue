<script setup lang="ts">
// 概览页顶上的四张卡：服务、后端任务、磁盘、内存。接替旧的 renderKpis，以及 renderEmpty 里四张卡的那一段
// （还没拿到过状态：正在读时是闪动的占位块，拿不到时是「—」）。
//
// 旧实现有几处「这块内容没有了，但它上一次的悬停提示没清」：后端没在跑时「后端任务」卡上空着的那一条还带着上次的提示，
// 代理没报磁盘或内存时也一样。这里照样留着（kept），和旧页面的结构保持一致；只有「还没拿到过状态」时不显示任何旧提示
// （有意的差别，和顶栏站点名上的提示一样处理，见 dom-contract.md）。
import { computed } from 'vue';
import { fmtDur, fmtGb, fmtMem, parseTs, srvNow } from '../../domain/core.js';
import { isDataPhase, qBars, qClock, qIntentWord, qStageWord } from '../../domain/queue.js';
import {
  SEV, TICK_TIP, backendNoDb, backendUnresponsive, enabledSvcs, recentFails, rootDisk, svcActing, svcBusyWord, systemDisk
} from '../../domain/status.js';
import FlagText from '../../components/common/FlagText.vue';
import SparkLine from '../../components/common/SparkLine.vue';
import TickCells from '../../components/common/TickCells.vue';
import AppIcon from '../../components/icons/AppIcon.vue';
import FailListPop from '../../components/pops/FailListPop.vue';
import { useStatusStore, type HistPoint } from '../../stores/statusStore';
import { useUiStore } from '../../stores/uiStore';

const ui = useUiStore();
const status = useStatusStore();

// 代理答复里的一项（服务、队列里的一行）：字段按接口约定取，这一层不逐个定类型
type Svc = any;

const blank = computed(() => (status.connNow === 'loading' ? '00.0' : '—'));
const skel = computed(() => !status.ctx && status.connNow === 'loading');
const now = (): number => srvNow(status.clockOffset);

// 旧实现没清的提示：给了新值（空串也算，算清掉）就记下并用新值；没给（undefined）就还用上一次的
const kept: Record<string, string> = {};
function keep(id: string, tip?: string): string | undefined {
  if (tip !== undefined) kept[id] = tip;
  return kept[id] || undefined;
}

// ── 服务 ──
const svc = computed(() => {
  const st = status.lastStatus, c = status.ctx;
  if (!st || !c) return null;
  const unconf = c.o.key === 'unconfigured';
  const en: Svc[] = enabledSvcs(st);
  const okN = en.filter((s) => s.state === 'ok').length;
  const names = new Set<string>(en.map((s) => s.name));
  const acting = en.filter((s) => svcActing(s, c.job));
  const idle = (s: Svc) => !acting.includes(s);
  const badSvc = en.filter((s) => s.state === 'bad' && idle(s)), waitSvc = en.filter((s) => s.state === 'waiting' && idle(s));
  const ttl = (list: Svc[]) => list.map((s) => s.title || s.name).join('、');
  let f1 = '', f1tone = '';
  if (unconf) f1 = '还没配置';
  else if (badSvc.length) { f1 = ttl(badSvc) + ' 异常'; f1tone = 'bad'; }
  else if (acting.length) {
    const cur = acting.filter((s) => svcBusyWord(s, c.job) !== '排队');
    const word: string = cur.length ? svcBusyWord(cur[0], c.job) : '启动中';
    f1 = cur.length === 1 ? `${ttl(cur)} ${word}` : word;
  }
  else if (c.o.key === 'stopped') f1 = '都停着';
  else if (waitSvc.length) f1 = ttl(waitSvc) + ' 在等';
  else if (en.length && okN === en.length) f1 = '全部正常';
  else f1 = ttl(en.filter((s) => s.state !== 'ok')) + ' 没在跑';
  const ups: number[] = en.filter((s) => s.state === 'ok').map((s) => parseTs(s.started_at)).filter((t: number) => !isNaN(t));
  const sev = SEV as Record<string, number>;
  return {
    val: unconf ? '—' : `${okN} / ${en.length}`,
    unit: unconf ? '' : '正常',
    // 每格取启用着的服务里最差的状态
    pick: (p: HistPoint): string => {
      let w = '';
      for (const n in p.s) if (names.has(n) && (!w || sev[p.s[n]] > sev[w])) w = p.s[n];
      return w;
    },
    f1, f1tone,
    f2: en.length && ups.length === en.length ? '已运行 ' + fmtDur(now() - Math.max(...ups)) : '',
    tone: badSvc.length ? 'bad' : ''
  };
});

// ── 后端任务 ──
interface MiniBar {
  label: string;
  cls: string;
  vague: boolean;
  fill: number;
  pct: string;
}
const job = computed(() => {
  const st = status.lastStatus, c = status.ctx;
  if (!st || !c) return null;
  const unconf = c.o.key === 'unconfigured';
  const js = st.jobs_summary;
  if (!js || unconf) {
    return {
      val: '—', unit: '', unitTip: undefined, hint: '', hintTip: undefined, bars: [] as MiniBar[], spark: false, vizTip: keep('job-viz'),
      f1: unconf ? '还没配置' : backendNoDb(st) ? '后端连不上数据库' : backendUnresponsive(st) ? '后端健康检查未响应' : '后端没在跑',
      failKind: '', failN: 0, tone: ''
    };
  }
  const fails: unknown[] = recentFails(js);
  const dc = js.done_24h;
  const failN = Math.max(fails.length, (dc && dc.failed) || 0);
  const row = (js.rows || []).find((r: Svc) => r.state === 'running');
  // 在跑的那个库报了进度就画两根小条（解析、模型），否则画近 15 分钟在跑加排队的任务数
  const bars: MiniBar[] = [];
  if (row) {
    const b = qBars(row.progress);
    const one = (label: string, x: Svc, cls: string) => {
      if (x) bars.push({ label, cls, vague: !!x.vague, fill: x.fill, pct: x.pct === null ? '—' : x.pct + '%' });
    };
    one('解析', b.data, '');
    one('模型', b.units, 'ok');
  }
  let f1 = '空闲';
  if (js.upgrade && js.upgrade.total > 0) f1 = `库升级 ${js.upgrade.done}/${js.upgrade.total}`;
  else if (row) {
    const t0: number = parseTs((row.progress && row.progress.started_at) || row.since);
    const phaseFallback = (row.progress && row.progress.stage ? qStageWord(row.progress.stage) : '') || (!isDataPhase(row.phase) ? row.phase : '');
    f1 = [`库 ${row.dbnum}`, qIntentWord(row.intent), isNaN(t0) ? phaseFallback : '已用 ' + qClock(now() - t0)].filter(Boolean).join(' · ');
  }
  else if ((js.queued || 0) > 0) f1 = js.paused ? '排着队，暂停中' : '排着队';
  return {
    val: String(js.running || 0),
    unit: `在跑 · ${js.queued || 0} 排队` + (js.held > 0 ? ` · ${js.held} 挂起` : ''),
    unitTip: js.held > 0 ? `${js.held} 批挂起：巡检发现的变更，等对应的库来一次真实变更、或者后端空闲时才跑。` : undefined,
    hint: js.paused ? '已暂停出队' : '',
    hintTip: js.paused ? '增量同步暂停中：只有节点带出的库照样出队' : undefined,
    bars, spark: !bars.length,
    vizTip: keep('job-viz', bars.length ? `库 ${row.dbnum} 的解析保存与生成模型进度` : '近 15 分钟在跑加排队的任务数'),
    f1,
    // list：有失败的明细，点开是失败清单；go：只有件数，点了去增量任务页
    failKind: fails.length ? 'list' : failN > 0 ? 'go' : '', failN,
    tone: failN ? 'bad' : ''
  };
});
const jobSpark = computed(() => status.hist.map((p) => ({ t: p.t, v: p.q })));
function openFails(e: MouseEvent): void {
  ui.popOpen(e.currentTarget as HTMLElement, FailListPop, {}, { align: 'end' });
}

// ── 磁盘（运行目录所在的盘） ──
const disk = computed(() => {
  const st = status.lastStatus, c = status.ctx;
  if (!st || !c) return null;
  const g = st.guard || {};
  const root = rootDisk(st), sys = systemDisk(st);
  const diskP = c.problems.filter((p) => p.key === 'disk' || p.key === 'sysdisk');
  if (!root || typeof root.free_gb !== 'number') {
    return {
      label: '磁盘', labelTip: keep('disk-label'), hint: '', hintTip: keep('disk-hint'), val: '—', unit: '', refs: null, barTip: keep('disk-bar'),
      f1: '代理没报磁盘', f1tone: '', f2: '', f2tone: '', tone: ''
    };
  }
  const red: number = g.min_disk_free_gb > 0 ? g.min_disk_free_gb : 2;
  const tr = c.trend;
  let df1 = '', dtone = '';
  if (root.free_gb < red) { df1 = '低于红线'; dtone = 'bad'; }
  else if (tr && tr.rate > 0) {
    const eta = (root.free_gb - red) / tr.rate;
    if (eta <= 360) { df1 = eta <= 90 ? `约 ${Math.round(eta)} 分钟到红线` : `约 ${(eta / 60).toFixed(1)} 小时到红线`; if (eta <= 60) dtone = 'warn'; }
  }
  if (!df1 && tr) {
    const m = Math.max(1, Math.round(tr.spanMin));
    df1 = Math.abs(tr.delta) < 0.05 ? `近 ${m} 分钟没变` : `近 ${m} 分钟 ${tr.delta > 0 ? '+' : '−'}${Math.abs(tr.delta).toFixed(1)} GB`;
  }
  if (!dtone && root.free_gb >= red && root.free_gb < 10) { dtone = 'warn'; if (!df1) df1 = '不到 10 GB'; }
  const sysP = diskP.find((p) => p.key === 'sysdisk');
  return {
    label: `磁盘 ${root.drive}`,
    labelTip: keep('disk-label', '运行目录所在的盘' + (sys ? `\n系统盘 ${sys.drive} 还剩 ${fmtGb(sys.free_gb)} GB` : (String(root.role || '').includes('system') ? '，也是系统盘' : ''))),
    hint: `红线 ${fmtGb(red)} GB`,
    hintTip: keep('disk-hint', g.min_disk_free_gb > 0 ? '这台服务器配的磁盘护栏线：可用空间低于它就是红色' : '这台没配磁盘护栏线，按缺省的 2 GB 算'),
    val: fmtGb(root.free_gb) as string,
    unit: 'GB 可用',
    refs: [{ v: red, cls: 'bad' }],
    barTip: keep('disk-bar', '近 15 分钟的可用空间；红色虚线是红线'),
    f1: df1, f1tone: dtone,
    f2: sysP ? `系统盘 ${sys.drive} 剩 ${fmtGb(sys.free_gb)} GB` : (root.total_gb > 0 ? `已用 ${Math.round((1 - root.free_gb / root.total_gb) * 100)}%` : ''),
    f2tone: sysP ? sysP.sev : '',
    tone: diskP.some((p) => p.sev === 'bad') ? 'bad' : (diskP.length ? 'warn' : '')
  };
});
const diskSpark = computed(() => status.hist.map((p) => ({ t: p.t, v: p.d })));

// ── 内存（可提交余量） ──
const mem = computed(() => {
  const st = status.lastStatus, c = status.ctx;
  if (!st || !c) return null;
  const g = st.guard || {};
  const cf = st.host && st.host.commit_free_gb;
  const memP = c.problems.filter((p) => p.key === 'mem' || p.key === 'bemem');
  const minL: number = g.min_commit_free_gb > 0 ? g.min_commit_free_gb : 0, abortL: number = g.abort_commit_free_gb > 0 ? g.abort_commit_free_gb : 0;
  if (typeof cf !== 'number') {
    return {
      val: '—', unit: '', unitTip: keep('mem-unit'), hint: '', hintTip: keep('mem-hint'), refs: null, barTip: keep('mem-bar'),
      f1: '代理没报内存', f1tone: '', f2: '', tone: ''
    };
  }
  const be = (st.services || []).find((s: Svc) => s.name === 'backend');
  const beOver = memP.some((p) => p.key === 'bemem');
  const memLow = memP.find((p) => p.key === 'mem');
  let f1: string, f1tone = '';
  if (memLow) { f1 = memLow.sub.replace(/（.*$/, ''); f1tone = memLow.sev; }
  else if (be && be.pid > 0 && typeof be.mem_gb === 'number') { f1 = '后端 ' + fmtMem(be.mem_gb) + (beOver ? `，超过上限 ${fmtGb(g.max_backend_gb)} GB` : ''); f1tone = beOver ? 'bad' : ''; }
  else f1 = '后端没在跑';
  return {
    val: fmtGb(cf) as string,
    unit: 'GB 可提交',
    unitTip: keep('mem-unit', '可提交余量：系统还能再答应出去多少内存（物理内存加页面文件，减去已经答应的）。后端按它决定开不开工。'),
    hint: minL || abortL ? (minL ? `开工线 ${fmtGb(minL)} GB` : `收摊线 ${fmtGb(abortL)} GB`) : '提醒线 4 GB',
    hintTip: keep('mem-hint', minL || abortL
      ? [minL ? `开工线 ${fmtGb(minL)} GB：余量低于它，新任务先不开工。` : '', abortL ? `收摊线 ${fmtGb(abortL)} GB：余量低于它，在跑的任务会停下来。` : ''].filter(Boolean).join('\n')
      : '这台没配内存护栏线，这是面板缺省的提醒线。'),
    refs: minL || abortL ? [{ v: minL, cls: 'warn' }, { v: abortL, cls: 'bad' }] : [{ v: 4, cls: 'warn' }],
    barTip: keep('mem-bar', '近 15 分钟的可提交余量；琥珀虚线是开工线，红色虚线是收摊线'),
    f1, f1tone,
    f2: st.host.mem_total_gb > 0 ? `全机 ${fmtGb(st.host.mem_total_gb)} GB` : '',
    tone: memP.some((p) => p.sev === 'bad') ? 'bad' : (memP.length ? 'warn' : '')
  };
});
const memSpark = computed(() => status.hist.map((p) => ({ t: p.t, v: p.cf })));
</script>

<template>
  <div id="kpi-grid" class="kpi-grid">
    <div id="kpi-svc" class="kpi-card" :class="svc ? svc.tone : ''">
      <div class="kpi-top"><span class="kpi-label">服务</span><span class="kpi-hint">近 15 分钟</span></div>
      <div class="kpi-val-row"><span id="kpi-svc-val" class="kpi-val" :class="{ skel }">{{ svc ? svc.val : blank }}</span><span id="kpi-svc-unit" class="kpi-unit">{{ svc ? svc.unit : '' }}</span></div>
      <div class="kpi-viz"><div id="kpi-svc-ticks" class="ticks" :data-tip="svc ? TICK_TIP : undefined"><TickCells v-if="svc" :pick="svc.pick" /></div></div>
      <div class="kpi-foot"><span id="kpi-svc-f1"><FlagText v-if="svc" :text="svc.f1" :tone="svc.f1tone" /></span><span id="kpi-svc-f2" :data-tip="svc ? '整套一起运行了多久：从最晚起来的那个服务算起' : undefined">{{ svc ? svc.f2 : '' }}</span></div>
    </div>
    <div id="kpi-job" class="kpi-card" :class="job ? job.tone : ''">
      <div class="kpi-top"><span class="kpi-label">后端任务</span><span class="kpi-top-r"><span id="kpi-job-hint" class="kpi-hint" :data-tip="job ? job.hintTip : undefined">{{ job ? job.hint : '' }}</span><button type="button" class="link-btn" @click="ui.switchView('queue')">看队列 →</button></span></div>
      <div class="kpi-val-row"><span id="kpi-job-val" class="kpi-val" :class="{ skel }">{{ job ? job.val : blank }}</span><span id="kpi-job-unit" class="kpi-unit" :data-tip="job ? job.unitTip : undefined">{{ job ? job.unit : '' }}</span></div>
      <div id="kpi-job-ticks" class="kpi-viz" :data-tip="job ? job.vizTip : undefined"><span v-if="job && job.bars.length" class="kpi-bars"><span v-for="b in job.bars" :key="b.label" class="kpi-bar">{{ b.label }}<span class="q-bar"><span class="q-bar-fill" :class="[b.cls, { vague: b.vague }]" :style="{ width: b.fill + '%' }"></span></span><b>{{ b.pct }}</b></span></span><SparkLine v-else-if="job && job.spark" :points="jobSpark" :floor="3" /></div>
      <div class="kpi-foot"><span id="kpi-job-f1">{{ job ? job.f1 : '' }}</span><span id="kpi-job-f2"><button v-if="job && job.failKind === 'list'" :key="'list' + job.failN" type="button" class="flag bad" data-act="fails" aria-haspopup="true" aria-expanded="false" @click="openFails"><AppIcon name="x" cls="sm" />24 小时失败 {{ job.failN }}</button><button v-else-if="job && job.failKind === 'go'" :key="'go' + job.failN" type="button" class="flag bad" @click="ui.switchView('queue')"><AppIcon name="x" cls="sm" />24 小时失败 {{ job.failN }}</button></span></div>
    </div>
    <div id="kpi-disk" class="kpi-card" :class="disk ? disk.tone : ''">
      <div class="kpi-top"><span id="kpi-disk-label" class="kpi-label" :data-tip="disk ? disk.labelTip : undefined">{{ disk ? disk.label : '磁盘' }}</span><span id="kpi-disk-hint" class="kpi-hint" :data-tip="disk ? disk.hintTip : undefined">{{ disk ? disk.hint : '' }}</span></div>
      <div class="kpi-val-row"><span id="kpi-disk-val" class="kpi-val" :class="{ skel }">{{ disk ? disk.val : blank }}</span><span id="kpi-disk-unit" class="kpi-unit">{{ disk ? disk.unit : '' }}</span></div>
      <div id="kpi-disk-bar" class="kpi-viz" :data-tip="disk ? disk.barTip : undefined"><SparkLine v-if="disk && disk.refs" :points="diskSpark" :refs="disk.refs" /></div>
      <div class="kpi-foot"><span id="kpi-disk-f1"><FlagText v-if="disk" :text="disk.f1" :tone="disk.f1tone" /></span><span id="kpi-disk-f2"><FlagText v-if="disk" :text="disk.f2" :tone="disk.f2tone" /></span></div>
    </div>
    <div id="kpi-mem" class="kpi-card" :class="mem ? mem.tone : ''">
      <div class="kpi-top"><span class="kpi-label">内存</span><span id="kpi-mem-hint" class="kpi-hint" :data-tip="mem ? mem.hintTip : undefined">{{ mem ? mem.hint : '' }}</span></div>
      <div class="kpi-val-row"><span id="kpi-mem-val" class="kpi-val" :class="{ skel }">{{ mem ? mem.val : blank }}</span><span id="kpi-mem-unit" class="kpi-unit" :data-tip="mem ? mem.unitTip : undefined">{{ mem ? mem.unit : '' }}</span></div>
      <div id="kpi-mem-bar" class="kpi-viz" :data-tip="mem ? mem.barTip : undefined"><SparkLine v-if="mem && mem.refs" :points="memSpark" :refs="mem.refs" /></div>
      <div class="kpi-foot"><span id="kpi-mem-f1"><FlagText v-if="mem" :text="mem.f1" :tone="mem.f1tone" /></span><span id="kpi-mem-f2">{{ mem ? mem.f2 : '' }}</span></div>
    </div>
  </div>
</template>
