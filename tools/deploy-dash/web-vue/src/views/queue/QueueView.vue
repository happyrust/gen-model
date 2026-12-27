<script setup lang="ts">
// 「增量任务」页（旧的 renderQueue / qRowHtml）：暂停时的说明、四张卡（在跑、排队、挂起、近 24 小时）、「正在跑」卡片、
// 队列表、最近完成、怎么读。数都来自状态里的 jobs_summary；格子缺席就不画那一块，不猜。
// 视图常驻页面，切页只切换 .hidden（方案 D6）。
// 批次与按名称两页常驻，增量筛选按需挂载，离开后取消本次查询。
// 增量校核仅在页签可见时轮询。切换视图不影响已有的校核任务。
import { computed, ref } from 'vue';
import IncrementView from './IncrementView.vue';
import { parseTs, srvNow } from '../../domain/core.js';
import { qClock, qIntentWord, qLinkWait, qSourceWord, qTableRows } from '../../domain/queue.js';
import { backendNoDb, backendUnresponsive, fmtShortTime, recentFails } from '../../domain/status.js';
import FlagText from '../../components/common/FlagText.vue';
import AppIcon from '../../components/icons/AppIcon.vue';
import FailListPop from '../../components/pops/FailListPop.vue';
import { type QueueMode, useNameDiffStore } from '../../stores/nameDiffStore';
import { useStatusStore } from '../../stores/statusStore';
import { useUiStore } from '../../stores/uiStore';
import QueueNamesView from './QueueNamesView.vue';
import { useVerificationStore } from '../../stores/verificationStore';
import VerificationView from './VerificationView.vue';
import QueueRecentList from './QueueRecentList.vue';
import QueueRunningCard from './QueueRunningCard.vue';

// 代理答复里的一项：字段按接口约定取，这一层不逐个定类型
type Data = any;

const ui = useUiStore();
const status = useStatusStore();
const names = useNameDiffStore();
const filterSelected = ref(false);
const filtering = computed(() => filterSelected.value && names.mode === 'batch');
function verifyTask(task: string) {
  useVerificationStore().focusTask(task);
  showQueue('verify');
}
const showBatch = computed(() => !filtering.value && names.mode === 'batch');
const dbnums = computed(() => [...new Set(names.batches.map((b) => b.dbnum))].sort((a, b) => a - b));
function showQueue(mode: QueueMode | 'filter') {
  filterSelected.value = mode === 'filter';
  names.setMode(mode === 'filter' ? 'batch' : mode);
}

const q = computed(() => {
  const c = status.ctx;
  const st: Data = c ? status.lastStatus : null;
  // 还没拿到过状态：正在读的时候不算「拿不到」
  const down = c ? c.down : status.connNow !== 'loading';
  const js: Data = st && !down ? st.jobs_summary || null : null;
  const now: number = srvNow(status.clockOffset);
  const paused = !!(js && js.paused), noDb: boolean = !down && backendNoDb(st), unresponsive: boolean = backendUnresponsive(st);
  const why = down ? '现在拿不到状态' : !st ? '正在读取…' : noDb ? '后端连不上数据库' : unresponsive ? '后端健康检查未响应' : '后端没在跑';

  const rows: Data[] = (js && js.rows) || [];
  const run: Data = rows.find((r) => r.state === 'running') || null;
  const waiting = rows.filter((r) => r.state === 'queued'), held = rows.filter((r) => r.state === 'held');
  const nGo = paused ? waiting.filter((r) => r.pause_release).length : waiting.length;

  // 在跑
  const t0: number = run ? parseTs((run.progress && run.progress.started_at) || run.since) : NaN;
  const runF1 = !js ? '' : run
    ? [`库 ${run.dbnum}`, qIntentWord(run.intent), qSourceWord(run.source), paused && run.pause_release ? '暂停中放行' : ''].filter(Boolean).join(' · ')
    : '空闲';

  // 排队
  const oldest = Math.min(...(paused ? waiting.filter((r) => !r.pause_release) : waiting).map((r) => parseTs(r.since) as number).filter((t) => !isNaN(t)));
  const link = waiting.map((r) => r.waiting_on_link).find(Boolean);
  const waitF1: string = !js ? '' : !waiting.length ? '没有排队的' : link ? qLinkWait(link)
    : isFinite(oldest) ? `${paused ? '暂停中最早' : '最早'}一批已等 ${qClock(now - oldest)}` : '';

  // 挂起：写头一批在等什么
  const h0 = held[0];
  const hBlocked: string[] | null = h0 && Array.isArray(h0.waiting_on_blocked) && h0.waiting_on_blocked.length ? h0.waiting_on_blocked : null;
  const heldF1 = !js ? '' : h0
    ? (hBlocked ? `${h0.dbnum} 前置库 ${hBlocked.join('、')} 失败停跑`
      : (h0.waiting_on && h0.waiting_on.length ? `${h0.dbnum} 等系统库 ${h0.waiting_on.join('、')} 跑完` : `${h0.dbnum} 等这个库来一次真实变更`))
    : js.held > 0 ? '' : '没有挂起的';

  // 近 24 小时
  const dc: Data = (js && js.done_24h) || null, fails: Data[] = recentFails(js);
  const lf = fails[0];
  const hasFail = !!(lf || (dc && dc.failed > 0));
  const dayF1 = lf ? { text: [`库 ${lf.dbnum} 失败`, fmtShortTime(lf.at)].filter(Boolean).join(' · '), tone: 'bad' }
    : dc && dc.failed > 0 ? { text: `近 24 小时有 ${dc.failed} 次失败`, tone: 'bad' }
    : { text: !js ? '' : dc ? '没有失败的' : '还没读到后端的任务列表', tone: '' };

  // 队列表
  const list: Data[] = qTableRows(js, now);
  const chips: Array<{ cls: string; text: string }> = !js ? []
    : paused ? [{ cls: 'accent', text: `放行 ${nGo}` }, { cls: '', text: `暂停中 ${waiting.length - nGo}` }] : [{ cls: '', text: `排队 ${waiting.length}` }];
  if (js && held.length) chips.push({ cls: 'warn', text: `挂起 ${held.length}` });

  return {
    js: !!js, why, paused, now,
    resumeOff: !(st && st.backend),
    resumeTip: noDb ? '后端连不上数据库，现在改不了' : unresponsive ? '后端健康检查未响应，现在改不了' : '后端没在跑，现在改不了',
    run,
    runVal: js ? String(js.running || 0) : '—', runF1, runF2: isNaN(t0) ? '' : '已用 ' + qClock(now - t0),
    waitHint: paused ? `放行 ${nGo} · 暂停中 ${waiting.length - nGo}` : '按出队顺序',
    waitVal: js ? String(js.queued || 0) : '—', waitF1,
    heldVal: js ? String(js.held || 0) : '—', heldF1,
    dayVal: dc ? String(dc.ok) : '—', dayUnit: dc ? `完成 · ${Math.max(dc.failed, fails.length)} 失败` : '', dayF1,
    dayGo: fails.length > 0, dayTone: hasFail ? 'bad' : '',
    chips,
    rule: noDb ? '后端连不上数据库：不开新批次，排着的库留在队里、不记失败，连上并稳定后按原顺序出队'
      : paused ? '暂停中只有节点带出的库出队，其余原样留在队里' : '同一个库只有一行，新的变更会并进去；系统库先于设计库',
    list,
    footL: paused ? '恢复增量同步后，暂停中的批次按原顺序出队；暂停期间新来的变更会并进各库那一行'
      : '排到的库会跳到「正在跑」；挂起的等这个库来一次真实变更、或者后端空闲时再跑',
    footR: js ? `每库一行 · 共 ${list.length} 行` : '',
    recentN: dc ? `近 24 小时 ${dc.ok} / ${dc.failed}` : '',
    recent: js ? (js.recent as Data[]) : null, counted: !!dc
  };
});

function openFails(e: MouseEvent): void {
  ui.popOpen(e.currentTarget as HTMLElement, FailListPop, {}, { align: 'end' });
}
</script>

<template>
  <div id="view-queue" :class="{ hidden: ui.curView !== 'queue' }">
    <div class="q-head">
      <h2 class="q-title">增量任务</h2><span class="q-note">{{ names.mode === 'verify' ? '从设计源核对实际落库的每个增量批次' : filtering ? '按保存时间查看净变化' : names.on ? '同库内按真实名称和类型配对' : '文件变了先解析保存，再生成模型' }}</span>
      <div id="q-mode" class="seg-tabs" role="group" aria-label="增量查看方式">
        <button type="button" class="seg-btn" :class="{ active: showBatch }" data-q-mode="batch" :aria-pressed="showBatch" @click="showQueue('batch')">批次</button>
        <button type="button" class="seg-btn" :class="{ active: names.on }" data-q-mode="names" :aria-pressed="names.on ? 'true' : 'false'" @click="showQueue('names')">按名称</button>
        <button type="button" class="seg-btn" :class="{ active: filtering }" data-q-mode="filter" :aria-pressed="filtering" @click="showQueue('filter')">增量筛选</button>
        <button type="button" class="seg-btn" :class="{ active: names.mode === 'verify' }" data-q-mode="verify" :aria-pressed="names.mode === 'verify'" @click="showQueue('verify')">RVM 校核</button>
      </div>
    </div>
    <div id="q-paused" class="q-paused" :class="{ hidden: !q.paused }" role="status">
      <AppIcon name="clock" />
      <strong>增量同步已暂停</strong>
      <span class="q-paused-text">巡检和人工排的批次停在队里不出队；有人在模型里点了缺数据的节点，那个库照样跑</span>
      <button id="q-resume" type="button" class="primary" :aria-disabled="q.resumeOff ? 'true' : undefined" :data-tip="q.resumeTip" @click="status.toggleQueue()"><AppIcon name="play" cls="sm" />恢复增量同步</button>
    </div>
    <IncrementView v-if="filtering" :dbnums="dbnums" :batches="names.batches" />
    <div class="kpi-grid" :class="{ hidden: !showBatch }">
      <div id="q-k-run" class="kpi-card">
        <div class="kpi-top"><span class="kpi-label"><span class="q-dot accent"></span>在跑</span><span class="kpi-hint">一次一个库</span></div>
        <div class="kpi-val-row"><span id="q-k-run-val" class="kpi-val">{{ q.runVal }}</span><span class="kpi-unit">个库</span></div>
        <div class="kpi-foot"><span id="q-k-run-f1">{{ q.runF1 }}</span><span id="q-k-run-f2">{{ q.runF2 }}</span></div>
      </div>
      <div id="q-k-wait" class="kpi-card">
        <div class="kpi-top"><span class="kpi-label">排队</span><span id="q-k-wait-hint" class="kpi-hint">{{ q.waitHint }}</span></div>
        <div class="kpi-val-row"><span id="q-k-wait-val" class="kpi-val">{{ q.waitVal }}</span><span class="kpi-unit">批</span></div>
        <div class="kpi-foot"><span id="q-k-wait-f1">{{ q.waitF1 }}</span></div>
      </div>
      <div id="q-k-held" class="kpi-card" tabindex="0" data-tip="挂起：巡检发现的变更，这个库来一次真实变更、或者后端空闲时才跑">
        <div class="kpi-top"><span class="kpi-label"><span class="q-dot warn"></span>挂起</span><span class="kpi-hint">等真实变更</span></div>
        <div class="kpi-val-row"><span id="q-k-held-val" class="kpi-val">{{ q.heldVal }}</span><span class="kpi-unit">批</span></div>
        <div class="kpi-foot"><span id="q-k-held-f1">{{ q.heldF1 }}</span></div>
      </div>
      <div id="q-k-day" class="kpi-card" :class="q.dayTone">
        <div class="kpi-top"><span class="kpi-label">近 24 小时</span><span class="kpi-hint">完成 / 失败</span></div>
        <div class="kpi-val-row"><span id="q-k-day-val" class="kpi-val">{{ q.dayVal }}</span><span id="q-k-day-unit" class="kpi-unit">{{ q.dayUnit }}</span></div>
        <div class="kpi-foot"><span id="q-k-day-f1"><FlagText :text="q.dayF1.text" :tone="q.dayF1.tone" /></span><button id="q-k-day-go" type="button" class="link-btn" :class="{ hidden: !q.dayGo }" aria-haspopup="true" @click="openFails">看失败</button></div>
      </div>
    </div>
    <div class="q-cols" :class="{ hidden: !showBatch }">
      <div class="q-main">
        <section id="q-run" class="panel-card q-run" :class="{ on: !!q.run }" aria-label="正在跑"><QueueRunningCard v-if="q.js" :run="q.run" :paused="q.paused" :now="q.now" /><div v-else class="q-note">{{ q.why }}</div></section>
        <section class="panel-card" aria-label="队列">
          <div class="card-head">
            <div class="card-head-left"><h3 class="card-title">队列</h3><span id="q-chips" class="chips"><span v-for="(c, i) in q.chips" :key="i" class="chip" :class="c.cls">{{ c.text }}</span></span></div>
            <span id="q-rule" class="q-note">{{ q.rule }}</span>
          </div>
          <div class="table-scroll">
            <table class="data-table q-table">
              <thead><tr><th>位次</th><th>库</th><th>类型</th><th>要做的</th><th>会话区间</th><th>来源</th><th>状态</th><th class="num">已等</th></tr></thead>
              <tbody id="q-body">
                <tr v-if="!q.js"><td colspan="8" class="empty-cell">{{ q.why }}</td></tr>
                <tr v-else-if="!q.list.length"><td colspan="8" class="empty-cell">队里没有等着的库</td></tr>
                <template v-else>
                  <tr v-for="(x, i) in q.list" :key="i" :class="x.tone || undefined"><td class="num">{{ x.pos }}</td><td class="num"><b>{{ x.dbnum }}</b></td><td>{{ x.type }}</td><td><span class="chip" :class="x.intentTone">{{ x.intent }}</span></td><td class="num">{{ x.range }}</td><td>{{ x.source || '—' }}<span v-if="x.prereq" class="q-sub-text">{{ x.prereq }}</span></td><td><span class="chip" :class="x.status.tone" :tabindex="x.status.tip ? '0' : undefined" :data-tip="x.status.tip || undefined">{{ x.status.word }}</span><span v-if="x.status.sub" class="q-sub-text" :class="x.status.tone">{{ x.status.sub }}</span></td><td class="num">{{ x.wait }}</td></tr>
                </template>
              </tbody>
            </table>
          </div>
          <div class="q-foot"><span id="q-foot-l">{{ q.footL }}</span><span id="q-foot-r">{{ q.footR }}</span></div>
        </section>
      </div>
      <div class="q-side">
        <section class="panel-card" aria-label="最近完成">
          <div class="card-head"><h3 class="card-title">最近完成</h3><span id="q-recent-n" class="q-note">{{ q.recentN }}</span></div>
          <div id="q-recent" class="q-recent"><QueueRecentList v-if="q.js" :list="q.recent" :counted="q.counted" @verify="verifyTask" /><div v-else class="q-empty">—</div></div>
        </section>
        <section class="panel-card" aria-label="怎么读">
          <div class="card-head"><h3 class="card-title">怎么读</h3></div>
          <dl class="q-dl">
            <dt>增量</dt><dd>只解析新保存的会话，再重算变了的模型</dd>
            <dt>首次导入</dt><dd>库里还没有数据，从头解析整个库</dd>
            <dt>整库重建</dt><dd>清掉这个库重来；上次写库中途断了时会自动排</dd>
            <dt>只生成模型</dt><dd>数据不动，只把模型重新生成一遍</dd>
            <dt>节点带出</dt><dd>有人在模型里点了缺数据的节点；增量同步暂停时只有它照样跑</dd>
            <dt>挂起</dt><dd>巡检发现的变更，等这个库来一次真实变更、或者后端空闲时再跑</dd>
            <dt>等系统库</dt><dd>设计库用到的系统库还在队里，等它跑完自动放行</dd>
          </dl>
        </section>
      </div>
    </div>
    <QueueNamesView />
    <VerificationView v-if="names.mode === 'verify' && ui.curView === 'queue'" />
  </div>
</template>
