import { defineStore } from 'pinia';
import { ref } from 'vue';

// 异地协同响应式状态仓（跟踪向导阶段、列表/拓扑模式、教学向导步骤与实况统计）
export const useCollabStore = defineStore('collab', () => {
  const stage = ref<string>('list');
  const viewMode = ref<'list' | 'topo'>('list');
  const guideOpen = ref<boolean>(true);
  const guideStep = ref<number>(0);
  const livePaused = ref<boolean>(false);
  const liveOnlyActive = ref<boolean>(false);
  const groupCount = ref<number>(0);
  const projectCount = ref<number>(0);
  const ongoingSyncCount = ref<number>(0);

  function syncFromRuntime() {
    const w = typeof window !== 'undefined' ? (window as any) : null;
    if (!w || typeof w.__getCollabRuntimeState !== 'function') return;
    const snap = w.__getCollabRuntimeState();
    if (snap.stage) stage.value = snap.stage;
    if (snap.viewMode === 'topo' || snap.viewMode === 'list') viewMode.value = snap.viewMode;
    if (typeof snap.guideOpen === 'boolean') guideOpen.value = snap.guideOpen;
    if (typeof snap.guideStep === 'number') guideStep.value = snap.guideStep;
    if (typeof snap.livePaused === 'boolean') livePaused.value = snap.livePaused;
    if (typeof snap.liveOnlyActive === 'boolean') liveOnlyActive.value = snap.liveOnlyActive;
    if (typeof snap.groupCount === 'number') groupCount.value = snap.groupCount;
    if (typeof snap.projectCount === 'number') projectCount.value = snap.projectCount;
    if (typeof snap.ongoingSyncCount === 'number') ongoingSyncCount.value = snap.ongoingSyncCount;
  }

  return {
    stage,
    viewMode,
    guideOpen,
    guideStep,
    livePaused,
    liveOnlyActive,
    groupCount,
    projectCount,
    ongoingSyncCount,
    syncFromRuntime
  };
});
