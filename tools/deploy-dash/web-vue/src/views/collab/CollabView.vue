<script setup lang="ts">
// 「异地协同」页（旧的 #view-collab 和 renderCollab）。逻辑在 collabStore，这里画外框、摘要、工具栏，按外壳键换内容。
// 视图常驻页面，切页只切换 .hidden（方案 D6）。
//
// 点击和输入照旧在整页上委托（旧的 collabBoot）：按钮带 data-collab-act，灰着的（aria-disabled="true"）不理，
// 其余把按钮和外层的 data-* 交给 collabStore.onAct；库勾选框交给 onDb，其余带 data-collab-field 的交给 onField。
// 输入框的值以页面上的为准（契约 C10）：挂上去时把读写函数登记给 collabStore，它要用时现读。
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { collabShellKey } from '../../domain/collabPlan.js';
import { useCollabStore, type CollabDom } from '../../stores/collabStore';
import { useUiStore } from '../../stores/uiStore';
import CollabOverview from './CollabOverview.vue';
import CollabStatus from './CollabStatus.vue';
import CollabTools from './CollabTools.vue';
import CollabWizard from './CollabWizard.vue';

const ui = useUiStore();
const collab = useCollabStore();
const bodyEl = ref<HTMLElement | null>(null);

const WIZARD = ['members', 'broker', 'assign', 'check', 'precheck', 'progress'];
const shell = computed(() => {
  void collab.paint;
  const s = collab.s;
  return {
    key: collabShellKey({ collabStage: s.stage, collabDraft: s.draft, collabGroupKey: s.groupKey }) as string,
    stage: s.stage,
    summary: collab.summaryText()
  };
});

// 从较长的列表进入组状态或切换向导步骤时，让新页标题和操作栏保持可见。轮询不改变阶段。
watch(() => shell.value.stage, () => {
  const panel = bodyEl.value?.parentElement;
  if (ui.curView !== 'collab' || !panel) return;
  panel.focus({ preventScroll: true });
  panel.scrollIntoView?.({ block: 'start' });
}, { flush: 'post' });

// ---- 委托（旧的 collabBoot 里的三个监听） ----
function onClick(e: Event): void {
  const t = e.target as Element | null;
  const btn = t && t.closest ? t.closest('[data-collab-act]') : null;
  if (!btn || btn.getAttribute('aria-disabled') === 'true') return;
  const near = (sel: string, attr: string): string | undefined => {
    const el = btn.closest(sel);
    return el ? (el.getAttribute(attr) ?? undefined) : undefined;
  };
  const own = (attr: string): string | undefined => btn.getAttribute(attr) ?? undefined;
  void collab.onAct(btn.getAttribute('data-collab-act') || '', {
    project: near('[data-collab-project]', 'data-collab-project'),
    member: near('[data-member]', 'data-member'),
    step: own('data-step'),
    taskId: own('data-task-id'),
    inboxId: own('data-inbox-id'),
    loc: own('data-loc'),
    edgeKey: own('data-edge-key'),
    nodeKey: own('data-node-key')
  });
}
function onKeydown(e: KeyboardEvent): void {
  if ((e.key !== 'Enter' && e.key !== ' ') || !(e.target as Element)?.matches('[data-collab-act="topo-edge"]')) return;
  e.preventDefault();
  if (!e.repeat) onClick(e);
}
function onInput(e: Event): void {
  const el = e.target as HTMLInputElement | null;
  if (!el || !el.getAttribute) return;
  if (el.getAttribute('data-collab-db') != null) {
    // 旧的 collabOnDb(el)：整组勾选框里勾着的库号
    const box = el.closest ? el.closest('[data-collab-dbs]') : null;
    if (!box) return;
    const nums: number[] = [];
    box.querySelectorAll<HTMLInputElement>('[data-collab-db]').forEach((x) => { if (x.checked) nums.push(Number(x.value)); });
    collab.onDb({ member: box.getAttribute('data-collab-dbs') || '', nums });
  } else if (el.getAttribute('data-collab-field')) {
    collab.onField({ field: el.getAttribute('data-collab-field') || '', member: el.getAttribute('data-member') || '', value: el.value, checked: el.checked });
  }
}

// ---- 登记给 collabStore 的读写函数（旧实现在这些地方直接读 #collab-body 和操作弹窗里的输入框） ----
const inputs = (sel: string): HTMLInputElement[] => (bodyEl.value ? [...bodyEl.value.querySelectorAll<HTMLInputElement>(sel)] : []);
const one = (sel: string): HTMLInputElement | null => (bodyEl.value ? bodyEl.value.querySelector<HTMLInputElement>(sel) : null);
const byId = (id: string): HTMLInputElement | null => document.getElementById(id) as HTMLInputElement | null;
const dom: CollabDom = {
  picks: () => inputs('[data-collab-field="pick"]').map((el) => ({ member: el.getAttribute('data-member') || '', checked: el.checked, disabled: el.disabled })),
  groupId: () => { const el = one('[data-collab-field="group-id"]'); return el ? el.value : null; },
  port: () => { const el = one('[data-collab-field="port"]'); return el ? el.value : null; },
  assignFields: () => inputs('[data-collab-field="location"], [data-collab-field="broker-host"], [data-collab-field="advertise"]')
    .map((el) => ({ member: el.getAttribute('data-member') || '', field: el.getAttribute('data-collab-field') || '', value: el.value })),
  assignDbs: () => {
    const out: { member: string; nums: number[] }[] = [];
    if (!bodyEl.value) return out;
    bodyEl.value.querySelectorAll('[data-collab-dbs]').forEach((box) => {
      if (!box.querySelector('[data-collab-db]')) return;
      const nums: number[] = [];
      box.querySelectorAll<HTMLInputElement>('[data-collab-db]').forEach((el) => { if (el.checked) nums.push(Number(el.value)); });
      out.push({ member: box.getAttribute('data-collab-dbs') || '', nums });
    });
    return out;
  },
  opForm: () => {
    const input = byId('collab-dissolve-input');
    const box = byId('collab-remove-rotate');
    return { dissolve: input ? input.value : '', removeRotate: !!(box && box.checked) };
  },
  setOpForm: (v) => {
    const input = byId('collab-dissolve-input');
    const box = byId('collab-remove-rotate');
    if (v.dissolve !== undefined && input) input.value = v.dissolve;
    if (v.removeRotate !== undefined && box) box.checked = v.removeRotate;
  }
};
function visible(): void {
  if (!document.hidden && ui.curView === 'collab' && collab.s.stage === 'status') void collab.refreshStatus();
}
onMounted(() => { collab.bindCollabDom(dom); document.addEventListener('visibilitychange', visible); });
onBeforeUnmount(() => { document.removeEventListener('visibilitychange', visible); collab.bindCollabDom(null); });
</script>

<template>
  <section id="view-collab" tabindex="-1" class="panel-card" :class="{ hidden: ui.curView !== 'collab', 'ct-status-on': shell.stage === 'status' }" aria-label="异地协同" @click="onClick" @keydown="onKeydown" @input="onInput" @change="onInput">
    <div class="card-head">
      <div class="card-head-left">
        <h2 class="card-title">异地协同</h2>
        <span id="collab-summary" class="card-note">{{ shell.summary }}</span>
      </div>
      <div id="collab-tools" class="card-tools"><CollabTools /></div>
    </div>
    <div id="collab-body" ref="bodyEl" :data-key="shell.key">
      <div v-if="shell.stage === 'list'" :key="shell.key" data-collab-slot><CollabOverview /></div>
      <CollabWizard v-else-if="WIZARD.includes(shell.stage)" :key="shell.key" />
      <CollabStatus v-else-if="shell.stage === 'status'" :key="shell.key" />
    </div>
  </section>
</template>
