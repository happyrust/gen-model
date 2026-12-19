<script setup lang="ts">
// 向导第 2 步：给每个成员定 location、地址和自有库，右栏实时做前置校验和拓扑预览（旧的 collabAssignHtml、collabPaintAssignPreview）。
// 卡片标题和输入框只在外壳画出来时取一次（之后由人改，契约 C10）；每张卡片的徽标和错误、前置校验、拓扑预览每次重画都重算。
import { computed, onMounted, ref, watch } from 'vue';
import { vValueAttr } from '../../components/common/valueAttr';
import { collabBuildGroup, collabCodeKey, collabMemberIssueText, collabMemberKey, validateCollabPlan } from '../../domain/collabPlan.js';
import { topoEdges, topoLayout } from '../../domain/collabTopo.js';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabCheckBox from './CollabCheckBox.vue';
import CollabDbs from './CollabDbs.vue';
import CollabPill from './CollabPill.vue';
import CollabSteps from './CollabSteps.vue';
import { useTopoWidth } from './useTopoWidth';
import { topoMount } from './topoMount';

type Loose = CollabData;
const collab = useCollabStore();
const s = collab.s;
const topoHost = ref<HTMLElement | null>(null);
const canvasWidth = useTopoWidth(topoHost);

const pickedNow = (): Loose[] => ((s.draft && s.draft.members) || []).filter((m: Loose) => m.picked);

// ---- 画出来那一刻的样子 ----
const bOrigin: string = collabCodeKey(s.draft && s.draft.brokerOrigin);
const cards = pickedNow().map((m: Loose) => ({
  key: collabMemberKey(m) as string,
  title: m.serverName + ' · ' + (m.site || '默认站点'),
  onBroker: !!(bOrigin && collabCodeKey(m.origin) === bOrigin),
  location: m.location || '',
  brokerHost: m.broker_host || '',
  advertise: m.advertise_base || ''
}));

// ---- 每次重画重算的部分 ----
const live = computed(() => {
  void collab.paint;
  const check = validateCollabPlan(collab.planFromDraft());
  const issues: Record<string, string> = {};
  const stamps: Record<string, string> = {};
  pickedNow().forEach((m: Loose, idx: number) => {
    const key = collabMemberKey(m);
    issues[key] = collabMemberIssueText(idx, check);
    // 旧的 collabFillDbs：库号清单的个数和读取出错的话变了才重画这一组勾选框
    stamps[key] = (m.dbnums ? String(m.dbnums.length) : 'x') + '|' + (m.dbnumsErr || '');
  });
  return { issues, stamps };
});

// 拓扑预览（旧的 collabPaintAssignPreview 后半段）：宿主元素里的东西由 topoMount 管，超限时只写原因
function paintPreview(): void {
  const host = topoHost.value as (HTMLElement & { dataset: DOMStringMap }) | null;
  if (!host || s.stage !== 'assign') return;
  const plan = collab.planFromDraft();
  const groupDoc = collabBuildGroup(plan, { rev: 1 }, '');
  const width = canvasWidth.value || host.clientWidth || 360;
  const layout = topoLayout(groupDoc, { width: width });
  if (layout.overflow) {
    host.dataset.mode = 'overflow';
    host.style.height = '';
    const p = document.createElement('p');
    p.className = 'ct-overflow';
    p.textContent = String(layout.reason);
    host.textContent = '';
    host.appendChild(p);
    return;
  }
  if (host.dataset.mode !== 'canvas') {
    host.dataset.mode = 'canvas';
    host.textContent = '';
  }
  const edges = topoEdges(groupDoc, layout);
  const faces: Record<string, Loose> = Object.create(null);
  (groupDoc.members || []).forEach((m: Loose, i: number) => {
    faces[m.location] = {
      name: m.site || m.location,
      loc: m.location || '',
      dbs: (m.location_dbs || []).join(' ') || '只收不发',
      meta: m.advertise_base || '',
      state: live.value.issues[cards[i].key] ? 'bad' : 'idle'
    };
  });
  topoMount(host, {
    layout: layout,
    edges: edges,
    selected: '',
    faces: faces,
    broker: {
      a: (groupDoc.broker.host || '') + ':' + (groupDoc.broker.port || 1883),
      b: groupDoc.broker.username || '',
      state: 'ok'
    },
    preview: true,
    reducedMotion: true
  });
}
onMounted(paintPreview);
watch([() => collab.paint, canvasWidth], paintPreview, { flush: 'post' });
</script>

<template>
  <div class="ct-page">
    <CollabSteps :stage="s.stage" />
    <div class="ct-main">
      <div class="collab-stack">
        <section v-for="c in cards" :key="c.key" class="ct-card">
          <div class="ct-card-head"><div class="ct-top-left"><h3 class="ct-card-title">{{ c.title }}</h3><span v-if="c.onBroker" class="tag-pill">broker 在这台</span></div><span :data-collab-member-badge="c.key"><CollabPill :tone="live.issues[c.key] ? 'bad' : 'ok'" :text="live.issues[c.key] ? '需修正' : '配置就绪'" /></span></div>
          <div class="ct-pad">
            <div class="ct-field-grid3"><label class="ct-field"><span>站点标识 (location)</span><input v-value-attr="c.location" type="text" data-collab-field="location" :data-member="c.key"></label><label class="ct-field"><span>连接中继的主机</span><input v-value-attr="c.brokerHost" type="text" data-collab-field="broker-host" :data-member="c.key"></label><label class="ct-field"><span>对外下载地址</span><input v-value-attr="c.advertise" type="text" data-collab-field="advertise" :data-member="c.key"></label></div>
            <div :data-collab-dbs="c.key" :data-stamp="live.stamps[c.key]"><CollabDbs :key="live.stamps[c.key]" :member-key="c.key" /></div>
            <p role="status" class="field-msg" :class="{ err: !!live.issues[c.key] }" :data-collab-member-err="c.key">{{ live.issues[c.key] }}</p>
          </div>
        </section>
      </div>
      <div class="ct-side">
        <section class="ct-card" data-collab-assign-check><CollabCheckBox /></section>
        <section class="ct-card">
          <div class="ct-card-head"><h3 class="ct-card-title">拓扑预览</h3></div>
          <div class="ct-topo"><div ref="topoHost" data-collab-assign-topo class="ct-host ct-preview"></div></div>
          <p class="card-note ct-foot-note">改库号或地址后实时更新拓扑预览。</p>
        </section>
      </div>
    </div>
  </div>
</template>
