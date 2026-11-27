<script setup lang="ts">
// 向导第 1 步：选成员，右栏选中继和组标识（旧的 collabMembersHtml）。
// 成员表只在外壳画出来时拼一次（勾选框之后由人点）；已勾徽标和页脚只在 collabStore 修补这一栏时换成现在的值。
// 页脚里的 Broker 主机在右栏自动选上第一台中继之前就取好了，所以新建时先写「未选」，和旧页面一样。
import { computed } from 'vue';
import { vCheckedAttr } from '../../components/common/checkedAttr';
import { collabIntendGroupId, collabMemberBlock, collabMemberKey, collabServerNameOf } from '../../domain/collabPlan.js';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabBrokerCard from './CollabBrokerCard.vue';
import CollabPill from './CollabPill.vue';
import CollabSteps from './CollabSteps.vue';

type Loose = CollabData;
const collab = useCollabStore();
const s = collab.s;

// 旧的 collabBackendPill(backend)
const backendPill = (backend: string): { tone: string; text: string } => {
  if (backend === 'up') return { tone: 'ok', text: '后端在跑' };
  if (backend === 'down') return { tone: 'bad', text: '后端没在跑' };
  if (backend === 'unsupported') return { tone: 'dis', text: '后端不支持' };
  return { tone: 'warn', text: '没读到' };
};
// 页脚和徽标的内容（旧实现画外壳和 collabPatchMembersMeta 里是同一种算法）
const meta = (): { picked: number; bName: string } => ({
  picked: ((s.draft && s.draft.members) || []).filter((m: Loose) => m.picked).length,
  bName: collabServerNameOf(s.fleet, s.draft && s.draft.brokerOrigin) || '未选'
});

// ---- 画出来那一刻的样子（要在右栏的中继卡片自动选中继之前取） ----
const gid: string = collabIntendGroupId(s.draft);
const rows = ((s.draft && s.draft.members) || []).map((m: Loose) => {
  const block = m.locked ? '' : collabMemberBlock(m, gid);
  return {
    key: collabMemberKey(m) as string,
    picked: !!m.picked,
    off: !!block || !!m.locked,
    why: block || (m.locked ? '已在这组里' : '支持异地协同'),
    label: '选择 ' + (m.site || m.serverName),
    serverName: m.serverName,
    site: m.site || '默认站点',
    pill: backendPill(m.backend)
  };
});
const meta0 = meta();
const seq0 = s.membersMetaSeq;

const live = computed(() => {
  void collab.paint;
  return s.membersMetaSeq !== seq0 ? meta() : meta0;
});
</script>

<template>
  <div class="ct-page">
    <CollabSteps :stage="s.stage" />
    <div class="ct-main">
      <div class="collab-stack">
        <section class="ct-card">
          <div class="ct-card-head"><h3 class="ct-card-title">选成员</h3><span data-collab-picked-badge><CollabPill :tone="live.picked >= 2 ? 'ok' : 'warn'" :text="'已勾 ' + live.picked + ' 个成员'" /></span></div>
          <div class="table-scroll">
            <table class="data-table">
              <thead><tr><th class="col-check"></th><th>服务器</th><th>站点</th><th>后端状态</th><th>协同能力说明</th></tr></thead>
              <tbody>
                <tr v-for="r in rows" :key="r.key"><td class="col-check"><input v-checked-attr="r.picked" type="checkbox" data-collab-field="pick" :data-member="r.key" :disabled="r.off" :aria-label="r.label"></td><td><b>{{ r.serverName }}</b></td><td class="cell-mono">{{ r.site }}</td><td><CollabPill :tone="r.pill.tone" :text="r.pill.text" /></td><td><span v-if="r.why" class="card-note">{{ r.why }}</span></td></tr>
              </tbody>
            </table>
          </div>
          <p class="card-note ct-foot-note" data-collab-picked-foot>✓ 已勾选成员的后端版本一致 · Broker 主机：<b>{{ live.bName }}</b> · 下一步配置各站分库号与地址</p>
        </section>
      </div>
      <div class="ct-side">
        <section class="ct-card">
          <div class="ct-card-head"><h3 class="ct-card-title">broker 主机与组标识</h3></div>
          <div class="ct-pad"><CollabBrokerCard /></div>
        </section>
      </div>
    </div>
  </div>
</template>
