import { defineStore } from 'pinia';
import { ref, computed } from 'vue';

export type DashboardViewName =
  | 'overview'
  | 'queue'
  | 'dbnums'
  | 'rooms'
  | 'collab'
  | 'config'
  | 'jobs';

// 面板全局响应式状态仓（与底层领域模块双向同步）
export const useDashboardStore = defineStore('dashboard', () => {
  // 当前激活的主视图页签
  const currentView = ref<DashboardViewName>('overview');
  // 深浅色主题（light / dark）
  const theme = ref<'light' | 'dark'>('light');
  // 左侧站点列表是否折叠
  const sidebarCollapsed = ref<boolean>(false);
  // 当前选中的服务器地址与站点名
  const activeBase = ref<string>('');
  const currentSite = ref<string>('');
  // 顶栏异地协同页签是否可见（由服务器 caps 中的 collab.v1 驱动）
  const collabTabVisible = ref<boolean>(false);
  // 增量任务排队/挂起角标数字
  const queueBadgeCount = ref<number>(0);
  // 首屏总体健康标题与正常服务计数
  const heroTitle = ref<string>('正在读取状态');
  const heroCount = ref<string>('');

  const viewTabs = computed(() => [
    { id: 'overview' as const, label: '概览与日志', visible: true, badge: 0 },
    { id: 'queue' as const, label: '增量任务', visible: true, badge: queueBadgeCount.value },
    { id: 'dbnums' as const, label: '设计库', visible: true, badge: 0 },
    { id: 'rooms' as const, label: '房间', visible: true, badge: 0 },
    { id: 'collab' as const, label: '异地协同', visible: collabTabVisible.value, badge: 0 },
    { id: 'config' as const, label: '设置', visible: true, badge: 0 },
    { id: 'jobs' as const, label: '任务记录', visible: true, badge: 0 }
  ]);

  // 切换主视图并同步触发领域层按需加载逻辑
  function selectView(view: DashboardViewName) {
    currentView.value = view;
    const w = typeof window !== 'undefined' ? (window as any) : null;
    if (w && typeof w.switchView === 'function') {
      w.switchView(view);
    }
  }

  // 从底层领域模块同步最新状态快照到 Pinia
  function syncFromRuntime() {
    const w = typeof window !== 'undefined' ? (window as any) : null;
    if (!w) return;
    if (typeof w.__getDashboardRuntimeState === 'function') {
      const snap = w.__getDashboardRuntimeState();
      if (snap.curView && snap.curView !== currentView.value) {
        currentView.value = snap.curView;
      }
      if (snap.theme) theme.value = snap.theme;
      if (typeof snap.sidebarCollapsed === 'boolean') sidebarCollapsed.value = snap.sidebarCollapsed;
      if (typeof snap.activeBase === 'string') activeBase.value = snap.activeBase;
      if (typeof snap.curSite === 'string') currentSite.value = snap.curSite;
      if (typeof snap.collabTabVisible === 'boolean') collabTabVisible.value = snap.collabTabVisible;
      if (typeof snap.queueBadgeCount === 'number') queueBadgeCount.value = snap.queueBadgeCount;
      if (typeof snap.heroTitle === 'string') heroTitle.value = snap.heroTitle;
      if (typeof snap.heroCount === 'string') heroCount.value = snap.heroCount;
    }
  }

  return {
    currentView,
    theme,
    sidebarCollapsed,
    activeBase,
    currentSite,
    collabTabVisible,
    queueBadgeCount,
    heroTitle,
    heroCount,
    viewTabs,
    selectView,
    syncFromRuntime
  };
});
