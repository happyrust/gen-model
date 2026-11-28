<script setup lang="ts">
// 向导第 4 步：逐个进度、收敛与证据（旧的 collabProgressHtml）。中继一行加每个成员一行，成员行里是四步流水线；
// 失败的行本页还有密钥就能单独重试，没有就只能轮换并重试。
import { computed } from 'vue';
import { collabMemberKey, collabOpLabel } from '../../domain/collabPlan.js';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabBtn from './CollabBtn.vue';
import CollabPill from './CollabPill.vue';
import CollabSteps from './CollabSteps.vue';

type Loose = CollabData;
interface Btn { act: string; label: string }
const collab = useCollabStore();
const PIPE_OPS = ['config', 'group', 'test-broker', 'activate'];

const v = computed(() => {
  void collab.paint;
  const s = collab.s;
  const result = s.result;
  const hasKey = collab.hasSecrets();
  if (!result && s.busy) return { stage: s.stage, empty: s.live || '正在下发…' };
  if (!result) return { stage: s.stage, empty: '还没有下发' };
  // 中继一行
  const broker = result.brokerError
    ? { bad: true, step: collabOpLabel(result.brokerError.op) as string, message: String(result.brokerError.message), retry: (hasKey ? { act: 'retry-broker', label: '重试中继' } : { act: 'rotate', label: '轮换并重试' }) as Btn }
    : { bad: false, step: '启动中继', message: '账号与进程已就绪', retry: null };
  // 每个成员一行
  const members = (s.draft && s.draft._plan && s.draft._plan.members) || [];
  const rows = members.map((m: Loose) => {
    const key = collabMemberKey(m);
    const info = (result.members || {})[key] || { ok: true, message: '' };
    const mSteps = (result.steps || []).filter((x: Loose) => x.member === key);
    const last = mSteps.slice(-1)[0];
    const activated = !!(result.activated_at && result.activated_at[key]);
    const word = info.ok ? (last ? '完成' : (activated ? '已激活' : '未开始')) : '失败';
    const cls = info.ok ? ((last || activated) ? 'ok' : 'dis') : 'bad';
    const stepLabel = last ? collabOpLabel(last.op) : (activated ? collabOpLabel('activate') : '—');
    const pipe = PIPE_OPS.map((op) => {
      const done = mSteps.some((x: Loose) => x.op === op && x.ok !== false) || (op === 'activate' && activated && info.ok);
      const failed = !info.ok && info.failedOp === op;
      return { op, cls: failed ? 'ct-step ct-step-bad' : (done ? 'ct-step ct-step-done' : 'ct-step'), label: collabOpLabel(op) as string };
    });
    const retry: Btn | null = !info.ok ? (hasKey ? { act: 'retry-member', label: '重试这一台' } : { act: 'rotate', label: '轮换并重试' }) : null;
    return {
      key, name: m.location || m.site, cls, word, stepLabel, pipe, retry,
      errBox: !info.ok && info.message ? String(info.message) : '',
      note: info.message || '正常'
    };
  });
  // 收敛的结论、没收敛时各成员的预检问题
  let banner: { warn: boolean; text: string } | null = null;
  if (s.converge && !s.converge.ok) banner = { warn: true, text: '120 秒内还没收敛。' + (s.converge.reasons || []).join('；') };
  else if (s.converge && s.converge.ok) banner = { warn: false, text: '各成员的两条连接都已连上，对端也齐了。' };
  const doctors = ((s.snap && s.snap.doctors) || []).map((d: Loose) => ({ tone: d.status === 'fail' ? 'bad' : 'warn', status: String(d.status), text: (d.location || '') + ' ' + (d.message || d.id || '') }));
  const evi = ((s.snap && s.snap.rows) || []).map((r: Loose) => {
    const st = r && r.status;
    const up = !!(st && st.publisher && st.publisher.state === 'connected' && st.subscriber && st.subscriber.state === 'connected');
    const peerN = r && r.peers && r.peers.total != null ? r.peers.total : 0;
    return { loc: (r && r.location) || '', text: up ? ('已连上 · 对端 ' + peerN) : '未连上' };
  });
  return { stage: s.stage, empty: '', busy: s.busy, broker, rows, banner, doctors, evi };
});
</script>

<template>
  <template v-if="v.empty">
    <CollabSteps :stage="v.stage" />
    <p class="empty-cell">{{ v.empty }}</p>
  </template>
  <div v-else class="ct-page">
    <CollabSteps :stage="v.stage" />
    <div v-if="v.banner" class="collab-banner" :class="{ 'collab-banner-warn': v.banner.warn }">{{ v.banner.text }}</div>
    <ul v-if="v.doctors && v.doctors.length" class="collab-check"><li v-for="(d, i) in v.doctors" :key="i"><CollabPill :tone="d.tone" :text="d.status" /> {{ d.text }}</li></ul>
    <div class="ct-main">
      <section class="ct-card">
        <div class="ct-card-head"><h3 class="ct-card-title">逐个进度</h3></div>
        <div class="table-scroll">
          <table class="data-table">
            <thead><tr><th>成员</th><th>结果</th><th>步骤</th><th>说明</th><th></th></tr></thead>
            <tbody>
              <tr v-if="v.broker && v.broker.bad"><td>中继</td><td><CollabPill tone="bad" text="失败" /></td><td>{{ v.broker.step }}</td><td>{{ v.broker.message }}</td><td><CollabBtn v-if="v.broker.retry" :act="v.broker.retry.act" :label="v.broker.retry.label" kind="btn-sm" :off="v.busy" /></td></tr>
              <tr v-else><td>中继</td><td><CollabPill tone="ok" text="完成" /></td><td>启动中继</td><td>账号与进程已就绪</td><td></td></tr>
              <tr v-for="r in v.rows" :key="r.key" :data-member="r.key"><td>{{ r.name }}</td><td><CollabPill :tone="r.cls" :text="r.word" /></td><td>{{ r.stepLabel }}<div class="ct-steps"><span v-for="p in r.pipe" :key="p.op" :class="p.cls">{{ p.label }}</span></div></td><td><div v-if="r.errBox" class="ct-op-bad">{{ r.errBox }}</div><template v-else>{{ r.note }}</template></td><td><CollabBtn v-if="r.retry" :act="r.retry.act" :label="r.retry.label" kind="btn-sm" :off="v.busy" /></td></tr>
            </tbody>
          </table>
        </div>
      </section>
      <div class="ct-side">
        <section class="ct-card">
          <div class="ct-card-head"><h3 class="ct-card-title">收敛与证据</h3></div>
          <template v-if="v.evi && v.evi.length"><div v-for="(e, i) in v.evi" :key="i" class="ct-define-row"><span>{{ e.loc }}</span><span>{{ e.text }}</span></div></template>
          <p v-else class="card-note ct-foot-note">正在等待收敛快照…</p>
          <p class="card-note ct-foot-note">刷新页面会丢失本页内存里的临时密钥，之后重试需走全组轮换。</p>
        </section>
      </div>
    </div>
  </div>
</template>
