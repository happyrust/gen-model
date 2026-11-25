// 走查场景用到的页面全局名（契约 C5）。旧页面的脚本是一整段，顶层函数和变量天然是全局的，场景直接拿来用；
// 新页面是 ES 模块，要专门转出去。这是唯一允许往 window 上挂东西的文件，只做转出，不写逻辑。
// 场景以后改成不依赖全局名，这个文件就可以删掉。
import { isLocalServiceRunning } from '../domain/config.js';
import { api, type ApiOptions } from '../services/apiClient';
import { useFleetStore } from '../stores/fleetStore';
import { useSiteStore } from '../stores/siteStore';
import { useUiStore } from '../stores/uiStore';

export function installWalkBridge(): void {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const site = useSiteStore();
  const w = window as unknown as Record<string, unknown>;

  // 函数
  w.getActiveToken = () => fleet.getActiveToken();
  // 旧签名 api(path, opts, overrideBase, overrideToken)。场景调的请求和旧页面一样不绑定纪元：答复总是交回给场景
  w.api = (path: string, opts?: ApiOptions, overrideBase: string | null = null, overrideToken: string | null = null) =>
    api(path, opts || {}, { base: overrideBase, token: overrideToken, bind: false });
  w.loadAgentInfo = () => fleet.loadAgentInfo();
  w.switchView = (name: string) => ui.switchView(name);
  w.isLocalServiceRunning = isLocalServiceRunning;
  w.createAndStartSite = () => site.createAndStartSite();

  // 对象
  w.Tip = { hide: () => ui.tipHide(), now: (t: Element | null) => ui.tipNow(t), sync: () => ui.tipSync() };

  // 只读取值：场景里写的是裸名字（curSite、siteRows……），要每次读到当时的值
  const live = (name: string, get: () => unknown) => Object.defineProperty(window, name, { configurable: true, get });
  live('curSite', () => fleet.curSite);
  live('siteRows', () => fleet.siteRows);
  live('agentInfo', () => fleet.agentInfo);
  live('curView', () => ui.curView);
  live('siteMode', () => site.siteMode);
}
