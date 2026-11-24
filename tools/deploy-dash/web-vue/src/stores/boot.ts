// 启动顺序与全页循环，接替旧分片 i-init.js 的 startLoops() 和文件末尾那几行启动语句，以及 c1-core.js saveToken() 里登录成功以后的那一段。
// 地址栏里的 #token= 和 #import= 不在这里取：fleetStore 一创建就取走了，排在第一个请求之前。
import { useFleetStore } from './fleetStore';
import { useJobsStore } from './jobsStore';
import { useStatusStore } from './statusStore';
import { useUiStore } from './uiStore';

let booted = false;
let loopsStarted = false;
let probeTicks = 0;

/**
 * 起（或重起）取数：状态轮询重起，代理信息重读。每秒的时刻和 10 秒一次的巡检只起一次。
 * 启动时调一次，登录成功以后再调一次。
 */
export function startLoops(): void {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const status = useStatusStore();
  status.restartStatusPoll();
  if (!loopsStarted) {
    loopsStarted = true;
    // 标签页在后台时不跳，切回来那一刻补一次（见 bootApp 里的 visibilitychange）
    setInterval(() => {
      if (document.hidden) return;
      ui.tick();
      fleet.refreshSaved();
    }, 1000);
    // 标签页在后台时巡检放慢到每分钟一次
    setInterval(() => {
      if (document.hidden && (++probeTicks % 6 !== 0)) return;
      void fleet.probeAll();
    }, 10000);
  }
  void fleet.loadAgentInfo();
}

/** 页面挂载完成后调一次 */
export function bootApp(): void {
  if (booted) return;
  booted = true;
  const ui = useUiStore();
  const fleet = useFleetStore();
  const status = useStatusStore();

  // 切换目标时各 store 要做的事，顺序照旧实现的 switchTargetServer()：
  // 先清状态和「自己下的任务」并重起轮询、让代理马上检查一遍，再读代理信息。后面的里程碑在这几条后面接着登记（设置、版本、各页的数据）
  fleet.onTargetSwitch(status.targetHooks);
  fleet.onTargetSwitch({ resetForTarget: useJobsStore().resetForTarget });
  fleet.onTargetSwitch({ afterSwitch: () => { void fleet.loadAgentInfo(); } });

  ui.installGlobalListeners();

  document.addEventListener('visibilitychange', () => {
    if (document.hidden) return;
    ui.tick();
    void fleet.probeAll();
    if (!status.needsToken) void status.refreshNow();
  });
  window.addEventListener('hashchange', () => {
    // 页面开着时地址栏又带来一个 #token=：正看着本页所在的那台就换上新令牌
    if (fleet.takeTokenFromHash()) {
      status.needsToken = false;
      void status.refreshNow();
    }
    openPendingImport();
  });

  void fleet.probeAll();
  startLoops();
  openPendingImport();
}

// 地址栏带着 #import= 打开：分享内容已经取走并从地址栏擦掉，这里打开导入弹窗让人核对。导入弹窗在 M4 做
function openPendingImport(): void {
  const fleet = useFleetStore();
  if (!fleet.takePendingImport()) return;
  useUiStore().notYet('M4', '导入分享的站点');
}

/** 账号登录框点「登录」：登录当前服务器，成功后关框并从头同步。登录不了时抛出错误，由登录框显示 */
export async function signIn(username: string, password: string): Promise<void> {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const status = useStatusStore();
  await fleet.signIn(username, password);
  ui.closeTokenModal();
  status.resetAfterLogin();
  void fleet.probeAll();
  startLoops();
}
