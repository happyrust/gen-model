<script setup lang="ts">
// 工程列表顶上可切换的 5 步组网教学向导（旧的 collabGuideCardHtml）。内容由 domain/collabLive.js 的 collabGuideModel 算，
// 没建过组时自己展开，人点过收起 / 展开就听人的（s.guideOpen）。
import { computed } from 'vue';
import { collabGuideModel } from '../../domain/collabLive.js';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabPill from './CollabPill.vue';

type Loose = CollabData;
const collab = useCollabStore();

const g = computed(() => {
  void collab.paint;
  const s = collab.s;
  const model = collabGuideModel(s.fleet, s.projects, s.guideStep);
  const autoOpen = model.groupCount === 0;
  const isOpen = s.guideOpen == null ? autoOpen : !!s.guideOpen;
  if (!isOpen) return null;
  const cur = model.current;
  const tabs = model.steps.map((st: Loose) => {
    const dot = st.tone === 'ok' ? '✓ ' : (st.tone === 'warn' ? '• ' : '');
    return { index: st.index as number, cur: st.index === model.activeStep, text: dot + st.shortTitle };
  });
  return {
    cur,
    tabs,
    prev: model.activeStep > 0,
    next: model.activeStep < model.steps.length - 1 ? String(model.steps[model.activeStep + 1].shortTitle) : '',
    badgeTone: cur.tone === 'ok' ? 'ok' : (cur.tone === 'warn' ? 'warn' : 'off')
  };
});
</script>

<template>
  <section v-if="g" class="ct-card ct-guide-card" data-collab-guide>
    <div class="ct-card-head"><div class="ct-top-left"><h3 class="ct-card-title">组网教程</h3><CollabPill :tone="g.badgeTone" :text="g.cur.badge" /></div><button type="button" class="btn-sm" data-collab-act="toggle-guide">收起教程</button></div>
    <div class="ct-guide-tabs"><button v-for="t in g.tabs" :key="t.index" type="button" class="ct-guide-tab" :class="{ 'ct-guide-tab-on': t.cur }" data-collab-act="guide-step" :data-step="t.index" :aria-current="t.cur ? 'step' : undefined"><span class="ct-guide-num">{{ t.index + 1 }}</span>{{ t.text }}</button></div>
    <div class="ct-guide-body">
      <div class="ct-guide-left">
        <div class="ct-guide-title">{{ g.cur.title }}</div>
        <p class="card-note">{{ g.cur.summary }}</p>
        <ul class="ct-guide-points"><li v-for="(pt, i) in g.cur.points" :key="i">{{ pt }}</li></ul>
        <div class="ct-guide-foot"><button v-if="g.prev" type="button" class="btn-sm" data-collab-act="guide-prev">← 上一步</button><button v-if="g.next" type="button" class="btn-sm" data-collab-act="guide-next">下一步：{{ g.next }} →</button><button v-if="g.cur.act" type="button" class="primary btn-sm" :data-collab-act="g.cur.act" :data-collab-project="g.cur.targetKey">{{ g.cur.actLabel }}</button></div>
      </div>
      <div class="ct-guide-right"><div class="ct-card-head"><h3 class="ct-card-title">{{ g.cur.exampleTitle }}</h3></div><div v-for="(r, i) in g.cur.exampleRows" :key="i" class="ct-define-row"><span><b>{{ r[0] }}</b></span><span>{{ r[1] }}</span></div></div>
    </div>
  </section>
</template>
