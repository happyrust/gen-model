<script setup lang="ts">
// 向导第 3 步：密钥卡、逐台预检、右栏的下发步骤和要放行的端口（旧的 collabPrecheckHtml）。
// 密钥只看有没有，两段值永远画成圆点。
import { computed } from 'vue';
import { collabDraftMember, collabFirewallText, collabIntendGroupId, collabMemberKey, collabUsername } from '../../domain/collabPlan.js';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabBtn from './CollabBtn.vue';
import CollabPill from './CollabPill.vue';
import CollabSteps from './CollabSteps.vue';

type Loose = CollabData;
const collab = useCollabStore();

// 旧的 collabMemberLabel(key)：草稿里有就写「服务器 / location」，没有就到下发计划里找
function memberLabel(key: string): string {
  const s = collab.s;
  const m = (s.draft && collabDraftMember(s.draft, key)) || (s.result && null);
  if (m) return (m.serverName ? m.serverName + ' / ' : '') + (m.location || m.site || key);
  const planMembers = (s.draft && s.draft._plan && s.draft._plan.members) || [];
  for (let i = 0; i < planMembers.length; i++) if (collabMemberKey(planMembers[i]) === key) return planMembers[i].location || planMembers[i].site || key;
  return key;
}

const v = computed(() => {
  void collab.paint;
  const s = collab.s;
  const rows = (s.precheckRows && s.precheckRows.rows) || [];
  const user = collabUsername(collabIntendGroupId(s.draft));
  const passCount = rows.filter((r: Loose) => r.ok).length;
  return {
    stage: s.stage,
    hasKey: collab.hasSecrets(),
    user,
    rows: rows.map((r: Loose, i: number) => ({ i, who: r.kind === 'broker' ? '中继' : memberLabel(r.member), ok: !!r.ok, message: r.message || '' })),
    pass: { tone: passCount === rows.length ? 'ok' : 'bad', text: passCount + ' / ' + rows.length + ' 通过' },
    fw: collabFirewallText(s.draft, s.fleet) as string
  };
});
</script>

<template>
  <div class="ct-page">
    <CollabSteps :stage="v.stage" />
    <div v-if="!v.rows.length" class="collab-stack">
      <section class="ct-card">
        <div class="ct-card-head"><h3 class="ct-card-title">密钥</h3><CollabPill :tone="v.hasKey ? 'ok' : 'warn'" :text="v.hasKey ? '已生成' : '未生成'" /></div>
        <div class="ct-define-row"><span>共享密钥（64 位十六进制）</span><span class="cell-mono">••••••••••••••••</span></div>
        <div class="ct-define-row"><span>broker 口令（48 位 · 账号 {{ v.user }}）</span><span class="cell-mono">••••••••••••</span></div>
        <p class="card-note ct-foot-note">口令和共享密钥经这台面板下发，和访问令牌一样是明文，只留在这次打开的页面里。页面上不显示这两段值。</p>
      </section>
      <p class="empty-cell">正在预检…</p>
    </div>
    <div v-else class="ct-main">
      <div class="collab-stack">
        <section class="ct-card">
          <div class="ct-card-head"><h3 class="ct-card-title">密钥</h3><CollabPill :tone="v.hasKey ? 'ok' : 'warn'" :text="v.hasKey ? '已生成' : '未生成'" /></div>
          <div class="ct-define-row"><span>共享密钥（64 位十六进制）</span><span class="cell-mono">••••••••••••••••</span></div>
          <div class="ct-define-row"><span>broker 口令（48 位 · 账号 {{ v.user }}）</span><span class="cell-mono">••••••••••••</span></div>
          <p class="card-note ct-foot-note">口令和共享密钥经这台面板下发，和访问令牌一样是明文，只留在这次打开的页面里。页面上不显示这两段值。</p>
        </section>
        <section class="ct-card">
          <div class="ct-card-head"><h3 class="ct-card-title">逐台预检</h3><CollabPill :tone="v.pass.tone" :text="v.pass.text" /></div>
          <div class="table-scroll">
            <table class="data-table">
              <thead><tr><th>对象</th><th>结果</th><th>说明</th></tr></thead>
              <tbody>
                <tr v-for="r in v.rows" :key="r.i"><td><b>{{ r.who }}</b></td><td><CollabPill :tone="r.ok ? 'ok' : 'bad'" :text="r.ok ? '通过' : '没过'" /></td><td>{{ r.message }}</td></tr>
              </tbody>
            </table>
          </div>
        </section>
      </div>
      <div class="ct-side">
        <section class="ct-card">
          <div class="ct-card-head"><h3 class="ct-card-title">下发步骤</h3></div>
          <div class="ct-pad"><ol class="ct-op-steps"><li>在 broker 创建或更新账号 {{ v.user }} 并启动</li><li>并发向各成员写配置、写组定义、测 broker、激活</li><li>轮询等待全组连通与对端收敛（最多 120 秒）</li></ol></div>
        </section>
        <section v-if="v.fw" class="ct-card">
          <div class="ct-card-head"><h3 class="ct-card-title">需放行的端口</h3><CollabBtn act="copy-fw" label="复制命令" kind="btn-sm" /></div>
          <div class="ct-pad"><div class="collab-fw"><textarea readonly rows="2" v-text="v.fw"></textarea></div></div>
        </section>
      </div>
    </div>
  </div>
</template>
