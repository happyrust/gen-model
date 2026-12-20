<script setup lang="ts">
// 向导第 4 步：下发进度、连接确认（旧的 collabProgressHtml）。中继和成员分别显示实际执行的步骤；
// 失败的行本页还有密钥就能单独重试，没有就只能轮换并重试。
import { computed } from 'vue';
import { collabMemberKey, collabMemberOps, collabOpLabel } from '../../domain/collabPlan.js';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabBtn from './CollabBtn.vue';
import CollabPill from './CollabPill.vue';
import CollabSteps from './CollabSteps.vue';

type Loose = CollabData;
interface Btn { act: string; label: string }
const collab = useCollabStore();

const v = computed(() => {
  void collab.paint;
  const s = collab.s;
  const result = s.result;
  const hasKey = collab.hasSecrets();
  const plan = s.draft?._plan;
  const rotating = (plan?.retryMode || plan?.mode) === 'rotate';
  const stage = rotating ? '' : s.stage;
  if (!result && s.busy) return { stage, empty: s.live || '正在下发…' };
  if (!result || result.error) return { stage, empty: result?.error || '还没有下发' };
  const broker = result.brokerError;
  const members = plan?.members || [];
  const rows = members.map((m: Loose) => {
    const key = collabMemberKey(m);
    const info = (result.members || {})[key] || { ok: false, skipped: true, message: '' };
    const mSteps = (result.steps || []).filter((x: Loose) => x.member === key);
    const last = mSteps.slice(-1)[0];
    const activated = !!(result.activated_at && result.activated_at[key]);
    const word = info.skipped ? '未执行' : info.ok ? (last ? '完成' : (activated ? '已激活' : '未开始')) : '失败';
    const cls = info.skipped ? 'dis' : info.ok ? ((last || activated) ? 'ok' : 'dis') : 'bad';
    const stepLabel = collabOpLabel(info.failedOp || last?.op);
    const pipe = collabMemberOps(plan, m).map((op) => {
      const done = mSteps.some((x: Loose) => x.op === op && x.ok !== false) || (op === 'activate' && activated && info.ok);
      const failed = !info.ok && info.failedOp === op;
      return { op, cls: failed ? 'ct-step ct-step-bad' : (done ? 'ct-step ct-step-done' : 'ct-step'), label: collabOpLabel(op) as string };
    });
    const retry: Btn | null = !info.ok && !info.skipped && !result.preflightError ? (hasKey ? { act: 'retry-member', label: '重试这一台' } : { act: 'rotate', label: '轮换并重试' }) : null;
    return {
      key, name: m.location || m.site, cls, word, stepLabel, pipe, retry,
      message: info.message || ''
    };
  });
  // 收敛的结论、没收敛时各成员的预检问题
  let banner: { warn: boolean; text: string } | null = null;
  if (s.converge && !s.converge.ok) banner = { warn: true, text: (s.converge.timedOut ? '等待超过 120 秒，连接尚未就绪。' : '正在等待全组连接。') + (s.converge.reasons || []).join('；') };
  else if (s.converge?.ok) banner = { warn: false, text: members.length < 2 ? '密钥已轮换，剩余成员已激活。' : '各成员的两条连接都已连上，对端也齐了。' };
  else if (result.preflightError) banner = { warn: true, text: '复核未通过，本次未执行变更。' + result.preflightError.message + '。请返回列表刷新核对。' };
  else if (!result.ok) banner = { warn: true, text: '下发未完成，请检查失败的步骤。' };
  const brokerState = result.brokerReady ? '已确认账号生效并运行' : result.ok ? '本次沿用原账号' : '未确认运行状态';
  const release = result.releasePending?.length ? result.releasePending.join('、') + ' 未确认释放，站点预留最长 5 分钟。' : '';
  const doctors = ((s.snap && s.snap.doctors) || []).map((d: Loose) => ({ tone: d.status === 'fail' ? 'bad' : 'warn', status: String(d.status), text: (d.location || '') + ' ' + (d.message || d.id || '') }));
  const evi = ((s.snap && s.snap.rows) || []).map((r: Loose) => {
    const st = r && r.status;
    const up = !!(st && st.publisher && st.publisher.state === 'connected' && st.subscriber && st.subscriber.state === 'connected');
    const peerN = r?.peers?.items?.filter((item: Loose) => item.outcome === 'ok' && !item.stale && members.some((m: Loose) => m.location === item.location && m.location !== r.location)).length ?? '—';
    return { loc: r?.location, text: up ? ('已连上 · 对端 ' + peerN) : st ? '未连上' : '状态未知' };
  });
  return { stage, empty: '', busy: s.busy, broker, brokerState, release, ready: result.brokerReady, preflight: result.preflightError, hasKey, rows, banner, doctors, evi, waiting: result.ok };
});
</script>

<template>
  <div class="ct-page">
    <CollabSteps v-if="v.stage" :stage="v.stage" />
    <h3 v-else class="ct-card-title">轮换全组密钥</h3>
    <p v-if="v.empty" class="empty-cell" role="status">{{ v.empty }}</p>
    <template v-else>
      <div v-if="v.banner" class="collab-banner" role="status" :class="{ 'collab-banner-warn': v.banner.warn }">{{ v.banner.text }}</div>
      <p v-if="v.release" class="card-note" role="status">{{ v.release }}</p>
      <ul v-if="v.doctors && v.doctors.length" class="collab-check"><li v-for="(d, i) in v.doctors" :key="i"><CollabPill :tone="d.tone" :text="d.status" /> {{ d.text }}</li></ul>
      <div class="ct-main">
        <section class="ct-card">
          <div class="ct-card-head"><h3 class="ct-card-title">下发进度</h3></div>
          <div class="table-scroll ct-progress">
            <table class="data-table">
              <thead><tr><th>成员</th><th>结果</th><th>步骤</th><th>说明</th><th aria-label="操作"></th></tr></thead>
              <tbody>
                <tr v-if="v.broker">
                  <td>中继</td><td><CollabPill tone="bad" text="失败" /></td>
                  <td>{{ collabOpLabel(v.broker.op) }}</td><td class="ct-op-bad">{{ v.broker.message }}</td>
                  <td><CollabBtn v-if="!v.preflight && v.broker.op !== 'validate'" :act="v.hasKey ? 'retry-broker' : 'rotate'" :label="v.hasKey ? '重试中继' : '轮换并重试'" kind="btn-sm" :off="v.busy" /></td>
                </tr>
                <tr v-else><td>中继</td><td><CollabPill :tone="v.ready ? 'ok' : 'dis'" :text="v.ready ? '完成' : '未变更'" /></td><td>中继配置</td><td>{{ v.brokerState }}</td><td></td></tr>
                <tr v-for="r in v.rows" :key="r.key" :data-member="r.key">
                  <td>{{ r.name }}</td><td><CollabPill :tone="r.cls" :text="r.word" /></td>
                  <td><div class="ct-steps"><span v-for="p in r.pipe" :key="p.op" :class="p.cls">{{ p.label }}</span></div></td>
                  <td><div v-if="r.message" class="ct-op-bad">{{ r.stepLabel }} · {{ r.message }}</div></td>
                  <td><CollabBtn v-if="r.retry" :act="r.retry.act" :label="r.retry.label" kind="btn-sm" :off="v.busy" /></td>
                </tr>
              </tbody>
            </table>
          </div>
        </section>
        <div class="ct-side">
          <section class="ct-card">
            <div class="ct-card-head"><h3 class="ct-card-title">连接确认</h3></div>
            <template v-if="v.evi && v.evi.length"><div v-for="(e, i) in v.evi" :key="i" class="ct-define-row"><span>{{ e.loc }}</span><span>{{ e.text }}</span></div></template>
            <p v-else-if="v.waiting" class="card-note ct-foot-note">正在等待连接状态…</p>
            <p class="card-note ct-foot-note">刷新页面会丢失本页内存里的临时密钥，之后重试需走全组轮换。</p>
          </section>
        </div>
      </div>
    </template>
  </div>
</template>
