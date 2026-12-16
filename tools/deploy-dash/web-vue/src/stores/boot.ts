// 启动顺序与全页循环，接替旧分片 i-init.js 的 startLoops() 和文件末尾那几行启动语句，以及 c1-core.js saveToken() 里登录成功以后的那一段。
// 地址栏里的 #token= 和 #import= 不在这里取：fleetStore 一创建就取走了，排在第一个请求之前。
import { watch } from 'vue';
import { useCollabStore } from './collabStore';
import { useConfigStore } from './configStore';
import { useDataStore } from './dataStore';
import { useDbMigrationStore } from './dbMigrationStore';
import { useDbnumsStore } from './dbnumsStore';
import { useFleetStore, type ParsedShare } from './fleetStore';
import { useHexStore } from './hexStore';
import { useJobsStore } from './jobsStore';
import { useLogStore } from './logStore';
import { useMetaRulesStore } from './metaRulesStore';
import { useNameDiffStore } from './nameDiffStore';
import { useProjectStore } from './projectStore';
import { useRoomsStore } from './roomsStore';
import { backendRuleCheckRefreshKey, useRuleCheckStore } from './ruleCheckStore';
import { useStatusStore } from './statusStore';
import { useUiStore } from './uiStore';
import { useUpgradeStore } from './upgradeStore';

let booted = false;
let loopsStarted = false;
let probeTicks = 0;

/**
 * 起（或重起）取数：状态轮询重起，代理信息和版本重读。日志轮询、每秒的时刻和 10 秒一次的巡检只起一次。
 * 启动时调一次，登录成功以后再调一次。
 */
export function startLoops(): void {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const status = useStatusStore();
  const upgrade = useUpgradeStore();
  status.restartStatusPoll();
  if (!loopsStarted) {
    loopsStarted = true;
    useLogStore().startPolling();
    // 标签页在后台时不跳，切回来那一刻补一次（见 bootApp 里的 visibilitychange）
    setInterval(() => {
      if (document.hidden) return;
      everySecond();
    }, 1000);
    // 标签页在后台时巡检放慢到每分钟一次
    setInterval(() => {
      if (document.hidden && (++probeTicks % 6 !== 0)) return;
      void fleet.probeAll();
    }, 10000);
  }
  void fleet.loadAgentInfo();
  void upgrade.loadServiceVersions(true);
  void upgrade.loadPeerServerVersions(true);
}

/** 旧的 tick()：采一个历史点（满 5 秒才真采），再让跟时间走的文字（「几秒前」「已用」「等了多久」）重算 */
function everySecond(): void {
  useStatusStore().tick();
  useUiStore().tick();
  useFleetStore().refreshSaved();
}

/** 页面挂载完成后调一次 */
export function bootApp(): void {
  if (booted) return;
  booted = true;
  const ui = useUiStore();
  const fleet = useFleetStore();
  const status = useStatusStore();
  const jobs = useJobsStore();
  const log = useLogStore();
  const upgrade = useUpgradeStore();
  const dbnums = useDbnumsStore();
  const rooms = useRoomsStore();
  const config = useConfigStore();
  const data = useDataStore();
  const metaRules = useMetaRulesStore();
  const project = useProjectStore();
  const names = useNameDiffStore();
  const hex = useHexStore();
  const ruleCheck = useRuleCheckStore();

  // 切换目标时各 store 要做的事，顺序照旧实现的 switchTargetServer()：
  // 先存好旧目标的历史；清状态、日志、版本、「自己下的任务」和任务盯守；然后重起状态轮询、让代理马上检查一遍，
  // 读代理信息，读版本并重新对比，正看着任务记录页就重读列表。后面的里程碐在这几条中间接着登记（设置、设计库、房间）
  fleet.onTargetSwitch(status.targetHooks);
  fleet.onTargetSwitch({ resetForTarget: log.resetForTarget });
  fleet.onTargetSwitch({ resetForTarget: upgrade.resetForTarget });
  fleet.onTargetSwitch({ resetForTarget: jobs.resetForTarget });
  fleet.onTargetSwitch({ resetForTarget: dbnums.resetForTarget });
  fleet.onTargetSwitch({ resetForTarget: rooms.resetForTarget });
  fleet.onTargetSwitch({ resetForTarget: project.resetForTarget });
  fleet.onTargetSwitch({ resetForTarget: names.resetForTarget });
  fleet.onTargetSwitch({ resetForTarget: data.resetForTarget });
  fleet.onTargetSwitch({ beforeSwitch: useDbMigrationStore().resetForTarget });
  fleet.onTargetSwitch({ resetForTarget: metaRules.resetForTarget });
  fleet.onTargetSwitch({ resetForTarget: hex.resetForTarget });
  fleet.onTargetSwitch({ resetForTarget: ruleCheck.resetForTarget });
  fleet.onTargetSwitch({ afterSwitch: () => { void fleet.loadAgentInfo(); } });
  fleet.onTargetSwitch({ afterSwitch: config.afterSwitch });
  fleet.onTargetSwitch({ afterSwitch: upgrade.afterSwitch });
  fleet.onTargetSwitch({ afterSwitch: dbnums.afterSwitch });
  fleet.onTargetSwitch({ afterSwitch: rooms.afterSwitch });
  fleet.onTargetSwitch({ afterSwitch: project.afterSwitch });
  fleet.onTargetSwitch({ afterSwitch: jobs.afterSwitch });
  fleet.onTargetSwitch({ afterSwitch: data.afterSwitch });
  fleet.onTargetSwitch({ afterSwitch: metaRules.afterSwitch });
  // 从列表里移除一台服务器：它的升级密钥、升级状态和历史丢掉，版本对比选的正是它就清掉，再重新对比
  fleet.onServerRemoved({ forget: upgrade.forgetServer, afterListChange: () => { void upgrade.loadPeerServerVersions(true); } });
  // 连接、导入服务器以后：对比服务器存好了就改选它；编辑时改了地址，升级密钥跟着挪过去；导入了就重新对比（读不到要说）；
  // 导入时换了本页所在那台的令牌、又正看着它，就像刚登录一样重新取数
  fleet.onServerEdit({
    compareAdded: upgrade.pickCompareServer,
    moved: upgrade.moveUpgradeKey,
    imported: () => { void upgrade.loadPeerServerVersions(false); },
    selfTokenChanged: () => {
      status.needsToken = false;
      void status.refreshNow();
      void fleet.loadAgentInfo();
      void config.loadConfig();
      void upgrade.loadServiceVersions(true);
      if (ui.isModalOpen('binary-hex-modal') && hex.needLogin) hex.jumpAuto();
      if (fleet.agentInfo !== null && ruleCheck.supported) ruleCheck.refresh();
    }
  });

  // 进页时取数
  ui.onEnterView('jobs', () => { void jobs.loadJobs(); });
  ui.onEnterView('dbnums', () => { void dbnums.loadDbnums(); });
  ui.onEnterView('rooms', rooms.enterRooms);
  ui.onEnterView('project', project.enter);
  ui.onEnterView('config', () => { void config.loadConfig(); });
  ui.onEnterView('data', data.enter);
  ui.onEnterView('meta-rules', metaRules.enter);
  ui.onEnterView('rule-check', ruleCheck.enter);
  ui.onGotoConfigGroup(config.gotoConfigGroup);
  ui.onEnterView('overview', () => {
    log.onEnterOverview();
    ruleCheck.enter();
  });

  ui.installGlobalListeners();

  document.addEventListener('visibilitychange', () => {
    if (document.hidden) return;
    everySecond();
    void fleet.probeAll();
    if (!status.needsToken) void status.refreshNow();
  });
  window.addEventListener('hashchange', () => {
    // 页面开着时地址栏又带来一个 #token=：正看着本页所在的那台就换上新令牌
    if (fleet.takeTokenFromHash()) {
      status.needsToken = false;
      void status.refreshNow();
      if (ui.isModalOpen('binary-hex-modal') && hex.needLogin) hex.jumpAuto();
    }
    openPendingImport();
  });
  // 离开页面（刷新、关标签）时把近 15 分钟的历史存一次，刷新以后曲线接得上
  window.addEventListener('pagehide', status.histSave);

  // 异地协同：登记进页取数，先问一遍各台能力决定页签显不显示，起 10 秒和 2 秒两个定时器。
  // 旧页面的 collabBoot() 在 j-collab.js 载入时就跑，比 i-init.js 末尾那几句启动语句早
  useCollabStore().boot();

  status.histLoad();
  void fleet.probeAll();
  startLoops();
  bindRuleCheckWatchers();
  openPendingImport();
}

/** 绑定规范校验概览的首次加载与后端状态变化自动刷新监听，返回卸载清理函数。 */
export function bindRuleCheckWatchers(): () => void {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const status = useStatusStore();
  const ruleCheck = useRuleCheckStore();
  const stopInitial = watch(
    [() => fleet.agentInfo, () => Boolean(status.lastStatus)],
    ([info, hasStatus]) => {
      if (!info) return;
      if (!ruleCheck.supported) {
        ruleCheck.resetForTarget();
        return;
      }
      if (hasStatus && !ruleCheck.overview && !ruleCheck.loading && !ruleCheck.err && (ui.curView === 'overview' || ui.curView === 'rule-check')) {
        ruleCheck.enter();
      }
    }
  );
  const stopTransition = watch(
    () => backendRuleCheckRefreshKey(status.lastStatus),
    (nextState, prevState) => {
      if (!prevState || !nextState || nextState === prevState) return;
      if (fleet.agentInfo !== null && ruleCheck.supported && (ui.curView === 'overview' || ui.curView === 'rule-check')) {
        ruleCheck.refresh();
      }
    }
  );
  return () => {
    stopInitial();
    stopTransition();
  };
}

// 地址栏带着 #import= 打开：分享内容已经取走并从地址栏擦掉，这里打开导入弹窗让人核对
function openPendingImport(): void {
  const fleet = useFleetStore();
  const res = fleet.takePendingImport() as ParsedShare | null;
  if (!res) return;
  fleet.openImportSitesModal('', res);
}

/** 账号登录框点「登录」：登录当前服务器，成功后关框并从头同步。登录不了时抛出错误，由登录框显示 */
export async function signIn(username: string, password: string): Promise<void> {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const status = useStatusStore();
  await fleet.signIn(username, password);
  ui.closeTokenModal();
  status.resetAfterLogin();
  // 日志从头取；页面上原来的那句（比如「读不到日志」）留到新的一批回来再换掉，和旧实现一样
  useLogStore().resetLogs();
  void fleet.probeAll();
  startLoops();
  const hex = useHexStore();
  if (ui.isModalOpen('binary-hex-modal') && hex.needLogin) hex.jumpAuto();
}
