// 创建站点向导：闸门、工程与 MDB 下拉、端口预设、首次配置和新建站点、新建进度和完成页。接替旧分片 f3-site.js，逐个函数对照。
//
// 表单里的值以页面上的为准（契约 C10）：弹窗登记一对读写函数（bindSiteForm），这里要用时现读、要改时立刻写进输入框，
// 和旧实现的 byId(...).value 一样。弹窗里其余会变的东西（提示、按钮、哪一块收着）在 view 里。
//
// 向导的请求一律指明默认站点（site: ''），只有建好以后读新站点自己配置的那一次指新站点。这些请求都指明了服务器，不绑定纪元；
// 和旧实现一样在每次等完以后核对 fleetStore.epoch，面板换了服务器就不再改界面。
import { defineStore } from 'pinia';
import { resourceForm, onlyMemoryFailure } from '../domain/resources';
import { reactive, ref } from 'vue';
import { isLocalServiceRunning, validateProjectAndPorts } from '../domain/config.js';
import { fmtFileSize, hostOf, sleep } from '../domain/core.js';
import { defaultHostIp, normalizeServerBase } from '../domain/servers.js';
import { siteCreateGate, siteCreateSummary, siteFwCommand, siteJobActive } from '../domain/siteGate.js';
import { siteNameOf } from '../domain/status.js';
import { api, type ApiData, type ApiError, type ApiOptions } from '../services/apiClient';
import { copyText } from '../services/clipboard';
import { useConfigStore } from './configStore';
import { useFleetStore } from './fleetStore';
import { useJobsStore } from './jobsStore';
import { useStatusStore } from './statusStore';
import { useUiStore } from './uiStore';

/** 向导表单里各输入框的值（从页面上读的）。端口保留输入框里的原样（字符串） */
export interface SiteFormValues {
  targetHost: string;
  targetToken: string;
  e3dRoot: string;
  name: string;
  dir: string;
  code: string;
  version: string;
  mdb: string;
  /** 访问范围下拉框：'true' 只有本机，'false' 全部网卡 */
  loopback: string;
  dbHost: string;
  dbUser: string;
  dbPass: string;
  portDb: string;
  portBe: string;
  portRs: string;
  portFe: string;
  roomEnabled: boolean;
  /** 建好以后那一页的防火墙命令（只读的文本框） */
  doneCmd: string;
}
type SiteFormWrite = Partial<Omit<SiteFormValues, 'portDb' | 'portBe' | 'portRs' | 'portFe'>> & { portDb?: string | number; portBe?: string | number; portRs?: string | number; portFe?: string | number };

/** 站点闸门的结果（domain/siteGate.js 的 siteCreateGate，加上写到一半接着做的 resumed） */
export interface SiteGate {
  ok: boolean;
  /** first 首次配置，new 新建站点 */
  mode?: string;
  /** configured 已有站点、unknown 没能确认 */
  reason?: string;
  siteName?: string;
  resumed?: boolean;
}

/** 正在跟的新建站点任务 */
interface SiteRun {
  /** 创建请求没有附带启动。重新接管他人的任务时不代为启动。 */
  startAfterCheck?: boolean;
  base: string;
  tok: string | undefined;
  id: unknown;
  site: string;
  /** 建好以后要列出来的那三个端口；接着跟的任务（重新打开向导时它已经在跑）不知道，是 null */
  ports: { backend: number; rs_server: number; frontend: number } | null;
  loopback: boolean;
  ep: number;
  cancelling?: boolean;
}

/** 「E3D 版本」下拉框里原有的两项；那台服务器报了别的就追加（旧的 setSelectValueWithFallback） */
const SITE_VERSIONS = ['e3d31', 'e3d210'];
export const SITE_JOB_NOTE = '关掉这个窗口不影响新建，任务在那台服务器上接着做；再点「创建站点」可以回来看进度。';

function autoInitProblem(cfg: ApiData): string {
  const init = cfg?.init;
  if (!init || !Array.isArray(init.dbnums) || typeof init.auto_new !== 'boolean') {
    return '未能核对启动时的初始化范围。请检查面板服务版本和站点配置。';
  }
  if (init.auto_new || init.dbnums.length) {
    return '启动会自动初始化' + (init.auto_new ? '所有新设计库' : '设计库 ' + init.dbnums.join('、'))
      + '。请先在该站点的 stack.toml 中设置 auto_new = false 和 dbnums = []，再按向导选择设计库。';
  }
  return '';
}

const EMPTY_FORM: SiteFormValues = {
  targetHost: '', targetToken: '', e3dRoot: '', name: '', dir: '', code: '', version: 'e3d31', mdb: '', loopback: 'false',
  dbHost: '', dbUser: '', dbPass: '', portDb: '', portBe: '', portRs: '', portFe: '', roomEnabled: true, doneCmd: ''
};

export const useSiteStore = defineStore('site', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();

  // =========================================================================
  // 弹窗登记的读写函数。没登记时（测试里只用 store）读写一份内存里的表单
  // =========================================================================
  let mem: SiteFormValues = { ...EMPTY_FORM };
  let readForm: () => SiteFormValues = () => ({ ...mem });
  let writeForm: (v: SiteFormWrite) => void = (v) => { mem = { ...mem, ...stringPorts(v) }; };
  function bindSiteForm(io: { read: () => SiteFormValues; write: (v: SiteFormWrite) => void }): void {
    readForm = io.read;
    writeForm = io.write;
  }
  const stringPorts = (v: SiteFormWrite): Partial<SiteFormValues> => {
    const out: Record<string, unknown> = { ...v };
    for (const k of ['portDb', 'portBe', 'portRs', 'portFe']) if (k in out) out[k] = String(out[k] ?? '');
    return out as Partial<SiteFormValues>;
  };

  // =========================================================================
  // 弹窗里会变的东西
  // =========================================================================
  const view = reactive({
    guided: false,
    loadingDefaults: false,
    advanced: false,
    review: '',
    /** 没放行：表单各栏不显示（.gated） */
    gated: false,
    /** 新建站点（.mode-new） */
    modeNew: false,
    /** 下半截是进度或完成页（.busy） */
    busy: false,
    heading: '创建站点',
    desc: '配好并启动一个站点：校验工程目录，写入配置，再把全套服务重新启动。',
    descHidden: false,
    nameMsg: '',
    gateTitle: '',
    gateText: '',
    gateHidden: true,
    gateConfigHidden: true,
    createText: '创建站点并启动',
    createOff: false,
    createTip: '',
    /** 提交过程中主按钮灰着 */
    createBusy: false,
    createHidden: false,
    jobHidden: true,
    doneHidden: true,
    cancelJobHidden: true,
    siteDoneHidden: true,
    closeHidden: false,
    closeText: '取消',
    msgCls: 'form-msg',
    msgText: '',
    targetMsgCls: 'field-msg',
    targetMsgText: '',
    probeMsgCls: 'field-msg',
    probeMsgText: '',
    mdbMsgCls: 'field-msg',
    mdbMsgText: '',
    /** 「工程名称」右边的下拉框：选项（第一项是提示）、选中哪一项、出不出 */
    namePick: { items: [] as [string, string][], value: '', hidden: true },
    mdbPick: { items: [] as [string, string][], value: '', hidden: true },
    versionOpts: [...SITE_VERSIONS],
    placeholders: { dbHost: '默认本机 IP', dbUser: '如 root', dbPass: '留空保留原有或按模板默认' },
    /** 「本站点有房间」置灰和原因 */
    roomOff: false,
    roomTip: '',
    jobText: '',
    jobCount: '',
    jobFill: '0%',
    cancelOff: false,
    cancelTip: '',
    jobNote: '',
    doneTitle: '',
    donePorts: '',
    /** 加一：焦点放到「完成」上 */
    doneFocusSeq: 0,
    /** 加一：选中防火墙命令（复制不了时让人自己按 Ctrl+C） */
    doneSelectSeq: 0
  });
  /** 向导现在摆的是哪一种表单：'first' 首次配置，'new' 新建站点，'' 还没放行。走查场景读它（全局名 siteMode） */
  const siteMode = ref('');
  const guidedStarted = ref(0);
  let guidedEpoch = 0;
  // 打开向导、点「连接并读取」各判一次，记个序号：晚到的旧结果不再改界面
  let siteGateSeq = 0;
  // 这次打开向导后已经放行、开始写入的那台服务器（'' 是本页所在的这台），null 是还没有。
  // 服务端口一写进去，那台服务器就算「已配置」了；首次配置写到一半失败，要能在同一次打开里接着提交，所以对它不再按「已有站点」拦
  let sitePassedBase: string | null = null;
  /** 正在跟的新建站点任务，null 是没有在跟 */
  let siteRun: SiteRun | null = null;
  // 「工程名称」「MDB 名称」右边下拉框的清单和序号
  let siteProjSeq = 0, siteMdbSeq = 0;
  let siteProjects: string[] = [];
  let siteMdbs: string[] = [];

  const resources = resourceForm();
  let resourceBase = '';
  function refreshResources() {
    if (!resources.state.advice) return;
    const { base, tok } = getSiteTarget();
    if (base !== resourceBase) return;
    const path = siteMode.value === 'new' ? '/v1/sites/new-defaults' : '/v1/config';
    const host = readForm().dbHost.trim();
    return resources.refresh(n => call(path + '?simultaneous_sites=' + n + (host ? '&database_host=' + encodeURIComponent(host) : ''), { site: '' }, base, tok));
  }

  const pageHost = location.host;
  const origin = location.origin;
  const defIpFor = (base: string): string => view.guided
    ? defaultHostIp('', null, '')
    : defaultHostIp(base, fleet.agentInfo, location.hostname);
  const badTarget = (t: { base: string; raw: string }): boolean => !!t.raw && !t.base && t.raw !== 'local' && t.raw !== 'current';
  const call = (path: string, opts: ApiOptions, base: string, tok?: string): Promise<ApiData> => api(path, opts, { base, token: tok });

  // =========================================================================
  // 目标服务器与闸门
  // =========================================================================
  function getSiteTarget(): { base: string; tok: string; raw: string } {
    if (view.guided) return { base: fleet.activeBase, tok: fleet.getActiveToken(), raw: '' };
    const f = readForm();
    const raw = f.targetHost.trim();
    let base: string = raw ? normalizeServerBase(raw) : fleet.activeBase;
    if (base === origin) base = '';
    const tokVal = f.targetToken.trim();
    const tok = tokVal || fleet.getTokenForBase(base);
    return { base, tok, raw };
  }

  function siteGateNow(st: ApiData, info: ApiData, base: string): SiteGate {
    const g: SiteGate = siteCreateGate(st, info);
    const configured = g.mode === 'new' || g.reason === 'configured';
    if (configured && sitePassedBase !== null && sitePassedBase === base) return { ok: true, mode: 'first', resumed: true };
    return g;
  }

  // 读目标服务器这一刻的状态，判一次。已经有站点的再读它的能力表（看它会不会管多个站点）；
  // 这次打开里已经放行、写到一半的那台不用读。哪一步没读到都算没能确认
  async function readSiteGate(base: string, tok: string | undefined, silent: boolean): Promise<{ st: ApiData; why: string; g: SiteGate }> {
    const opts = (): ApiOptions => (silent ? { silentAuth: true, site: '' } : { site: '' });
    let st: ApiData = null, info: ApiData = null, why = '';
    try {
      st = await call('/v1/status', opts(), base, tok);
      const configured = !!(st && st.stack && st.stack.first_run === false);
      if (configured && sitePassedBase !== base) info = await call('/v1/info', opts(), base, tok);
    } catch (e) {
      st = null;
      why = (e as Error).message;
    }
    return { st, why, g: siteGateNow(st, info, base) };
  }

  // 向导的几种样子：还在判定（g 为 null）、放行（首次配置或新建站点）、拦下。不放行时表单各栏不显示、主按钮不可用，
  // 只留「目标服务器」那几行，好换一台再读。base 是判定的那台服务器，why 是状态没取到时的原因
  function renderSiteGate(g: SiteGate | null, base: string, why?: string): void {
    const open = !!(g && g.ok);
    const host = base ? hostOf(base) : pageHost;
    siteMode.value = open && g ? (g.mode || '') : '';
    const fresh = siteMode.value === 'new';
    let title = '', text = '', tip = '';
    if (!g) {
      tip = '正在确认目标服务器的配置状态';
    } else if (g.reason === 'configured') {
      title = '这台服务器已经有站点了';
      text = host + ' 上已经有站点' + (g.siteName ? '「' + g.siteName + '」' : '') + '。'
        + '它上面的面板服务还不能在同一台机器上管几个站点（版本较旧）；从这里提交会改写现有站点，所以不再写入。'
        + '把那台服务器升级到新版本以后，就能从这里再建站点。'
        + (base === fleet.activeBase ? '要改现有站点，请到「设置」页。' : '要管理这台服务器，请用「连接 / 导入站点…」把它加进来。')
        + '要给另一台还没配置过的服务器做首次配置，把上面的「目标服务器」换成它，再点「连接并读取」。';
      tip = '目标服务器已经有站点，不能从这里提交';
    } else if (!open) {
      title = '没能确认这台服务器的配置状态';
      text = '没读到 ' + host + ' 的配置状态' + (why ? '（' + why + '）' : '') + '，不能确定它是不是已经有站点，所以不写入。'
        + '请检查地址和令牌，再点「连接并读取」。';
      tip = '没能确认目标服务器的配置状态，不能提交';
    }
    view.gated = !open;
    view.modeNew = fresh;
    view.heading = fresh ? '新建站点' : '创建站点';
    view.desc = fresh
      ? '在 ' + host + ' 上再建一个站点：程序从现有安装里拷一份，放进它自己的文件夹；端口、数据和配置都和已有的站点分开，已有的站点不受影响。'
      : '配好并启动一个站点：校验工程目录，写入配置，再把全套服务重新启动。';
    view.nameMsg = fresh ? '站点就用这个名字，建好以后不能改。' : '';
    view.createText = fresh ? '新建站点并启动' : '创建站点并启动';
    view.gateTitle = title;
    view.gateText = text;
    view.gateHidden = open || !g;
    view.gateConfigHidden = !(g && g.reason === 'configured' && base === fleet.activeBase);
    setCreateOff(!open, tip);
  }
  // 旧的 setOff('btn-create-site', off, tip)：置灰时提示换成原因，不置灰时清掉
  function setCreateOff(off: boolean, tip: string): void {
    view.createOff = off;
    view.createTip = off ? tip : '';
  }

  // 向导下半截的三种样子：'' 表单，'job' 新建任务的进度，'done' 建好以后要放行的端口。后两种表单收起；
  // 建好以后顶上那句「再建一个站点」的说明也收起
  function renderSiteStage(stage: '' | 'job' | 'done'): void {
    view.busy = !!stage;
    view.descHidden = stage === 'done';
    view.jobHidden = stage !== 'job';
    view.doneHidden = stage !== 'done';
    view.cancelJobHidden = stage !== 'job';
    view.createHidden = !!stage;
    view.siteDoneHidden = stage !== 'done';
    view.closeHidden = stage === 'done';
    view.closeText = stage === 'job' ? '关闭' : '取消';
  }

  function siteGateGoConfig(): void {
    closeSiteModal();
    ui.switchView('config');
  }
  function siteGateGoImport(): void {
    closeSiteModal();
    fleet.openImportSitesModal();
  }

  // rooms 是那台代理报的房间配置：undefined 是还没读到（照常可勾），null 是老代理不报（勾了也设不上，置灰）
  function setSiteRooms(rooms: ApiData | undefined): void {
    writeForm({ roomEnabled: view.guided || !rooms || rooms.enabled !== false });
    view.roomOff = rooms === null;
    view.roomTip = rooms === null ? '那台服务器上的面板服务版本较旧，不能在这里设房间开关' : '';
  }
  // 旧的 setSelectValueWithFallback('site-version', v, d)：下拉框里没有这一项就追加
  function setVersion(v: unknown, def: string): void {
    const want = String(v || def || '');
    if (want && !view.versionOpts.includes(want)) view.versionOpts.push(want);
    writeForm({ version: want });
  }

  // 首次配置的表单：照那台服务器默认站点现在的配置填（还没配置过，里面是发布包带的缺省值）
  function fillSiteFormFromConfig(cfg: ApiData): void {
    const p = (cfg && cfg.project) || {};
    const svcs: Record<string, number> = {};
    for (const s of ((cfg && cfg.services) || [])) svcs[s.name] = s.port;
    writeForm({ e3dRoot: p.e3d_root || '', name: p.name || '', dir: p.dir || '', code: p.code || '' });
    setVersion(p.e3d_version, 'e3d31');
    writeForm({ mdb: p.mdb || 'ALL', loopback: String(!view.guided && !!cfg?.listen?.loopback_only) });
    const db = (cfg && cfg.database) || {};
    const defIp = defIpFor(getSiteTarget().base);
    writeForm({ dbHost: view.guided ? defIp : db.host || defIp, dbUser: db.user || '', dbPass: '' });
    view.placeholders = {
      dbHost: `默认本机 IP（如 ${defIp}）`,
      dbUser: '如 root',
      dbPass: db.password_set ? '已设置（留空保留原密码）' : '输入数据库密码（如 root）'
    };
    writeForm({ portDb: svcs.database || 8009, portBe: svcs.backend || 8022, portRs: svcs.rs_server || 9098, portFe: svcs.frontend || 3100 });
    setSiteRooms((cfg && cfg.rooms) || null);
  }

  // 新建站点的表单：只用那台服务器给的缺省值（GET /v1/sites/new-defaults）——一组空闲端口，和发布包里带的缺省设置。
  // 工程那几项、数据库的地址和登录信息都留空（后三项留空就是发布包里的缺省），哪个现有站点的值都不带进来。
  // d 为空是还没读到：先把上一次留在表单里的值清掉
  function fillSiteFormFromDefaults(dIn: ApiData): void {
    const d = dIn || {};
    writeForm({ e3dRoot: '', name: '', dir: '', code: '', dbHost: '', dbUser: '' });
    setVersion(d.e3d_version, 'e3d31');
    writeForm({ mdb: d.mdb || 'ALL', loopback: String(!view.guided && !!d.loopback_only) });
    const defIp = defIpFor(getSiteTarget().base);
    writeForm({ dbHost: view.guided || defIp !== '127.0.0.1' ? defIp : '', dbPass: '' });
    view.placeholders = { dbHost: `留空默认本机 IP（如 ${defIp}）`, dbUser: '留空用发布包里的默认', dbPass: '留空用发布包里的默认' };
    const ports = d.ports || {};
    writeForm({ portDb: ports.database || '', portBe: ports.backend || '', portRs: ports.rs_server || '', portFe: ports.frontend || '' });
    setSiteRooms({ enabled: d.room_enabled !== false });
  }

  // 新建站点的缺省值里还带着那台服务器现在能不能新建。不能：把它的话摆出来（它自己没说「不能新建站点」的补上这半句），
  // 主按钮不可用。能：说一句新建前要空出多少磁盘。d 为空是没读到（why 是原因），表单照样能填能提交
  function renderSiteDefaults(d: ApiData, why: string): void {
    if (!d) {
      setMsg('form-msg field-msg warn', '没读到新站点的默认值' + (why ? '（' + why + '）' : '') + '，四个端口请自己填。');
      return;
    }
    if (d.can_create === false) {
      const said = String(d.message || '');
      setMsg('form-msg field-msg err', said.startsWith('不能新建站点') ? said : '那台服务器现在不能新建站点' + (said ? '：' + said : ''));
      setCreateOff(true, '那台服务器现在不能新建站点');
      return;
    }
    const bits: string[] = [];
    if (d.disk_needed_bytes > 0) {
      bits.push('新站点要拷一份程序，连余量要空出 ' + fmtFileSize(d.disk_needed_bytes) + (d.disk_free_bytes > 0 ? '，磁盘还剩 ' + fmtFileSize(d.disk_free_bytes) : ''));
    }
    if (!d.ports) bits.push('没找到一组空闲端口，四个端口请自己填');
    setMsg('form-msg field-msg', bits.length ? bits.join('；') + '。' : '');
  }
  function setMsg(cls: string, text: string): void {
    view.msgCls = cls;
    view.msgText = text;
  }

  // 读新建站点的缺省值。读不到不算错（表单照样能填），把原因带回去
  async function readSiteDefaults(base: string, tok: string | undefined, silent: boolean): Promise<{ d: ApiData; why: string }> {
    try {
      return { d: await call('/v1/sites/new-defaults', silent ? { silentAuth: true, site: '' } : { site: '' }, base, tok), why: '' };
    } catch (e) {
      return { d: null, why: (e as Error).message };
    }
  }

  async function connectSiteTarget(): Promise<void> {
    const { base, tok, raw } = getSiteTarget();
    if (badTarget({ base, raw })) {
      view.targetMsgCls = 'field-msg err';
      view.targetMsgText = '✕ 目标服务器地址格式不对';
      return;
    }
    const ep = fleet.epoch, seq = ++siteGateSeq;
    resources.reset();
    view.targetMsgCls = 'field-msg';
    view.targetMsgText = '正在连接 ' + (base || origin) + ' …';
    try {
      const t0 = performance.now();
      const ping = await call('/v1/ping', { silentAuth: true, site: '' }, base, tok);
      if (ep !== fleet.epoch || seq !== siteGateSeq) return;
      if (!ping || ping.schema !== 1) {
        throw new Error(`代理协议版本不兼容（schema=${ping ? ping.schema : '?'}，需要 1）`);
      }
      const info = await call('/v1/info', { silentAuth: true, site: '' }, base, tok);
      const st = await call('/v1/status', { silentAuth: true, site: '' }, base, tok);
      if (ep !== fleet.epoch || seq !== siteGateSeq) return;
      if (!info || info.schema !== 1 || !st || st.schema !== 1) {
        throw new Error('服务端返回了不兼容的协议版本');
      }
      const g = siteGateNow(st, info, base);
      const fresh = g.ok && g.mode === 'new';
      // 已有站点的配置不读进表单：首次配置才读配置，新建站点只读那台服务器给的缺省值
      const cfg = g.ok && !fresh ? await call('/v1/config', { silentAuth: true, site: '' }, base, tok) : null;
      const defs = fresh ? await readSiteDefaults(base, tok, true) : null;
      if (ep !== fleet.epoch || seq !== siteGateSeq) return;
      renderSiteStage('');
      renderSiteGate(g, base);
      resourceBase = base;
      resources.reset(fresh ? defs?.d : cfg, true);
      if (fresh && defs) {
        fillSiteFormFromDefaults(defs.d);
        renderSiteDefaults(defs.d, defs.why);
        resetSitePicks();
      } else if (g.ok) {
        fillSiteFormFromConfig(cfg);
        void loadSiteProjects();
      }
      const rtt = Math.max(1, Math.round(performance.now() - t0));
      view.targetMsgCls = g.ok ? 'field-msg ok' : 'field-msg';
      view.targetMsgText = `${g.ok ? '✓ ' : ''}已连接 (${base || origin} · agent ${ping.agent_version || ''} · ${info.backend || ''} · ${rtt} ms)，${fresh ? '已读取新站点的默认值' : g.ok ? '已读取配置' : '没有读取配置'}`;
      if (fresh) resumeSiteJob(st, base, tok);
    } catch (e) {
      if (ep !== fleet.epoch || seq !== siteGateSeq) return;
      renderSiteGate({ ok: false, reason: 'unknown' }, base);
      view.targetMsgCls = 'field-msg err';
      view.targetMsgText = '✕ 连接失败: ' + (e as Error).message;
    }
  }

  const openSiteModal = () => showSiteModal(false);
  const openGuidedSite = () => showSiteModal(true);

  async function showSiteModal(guided: boolean): Promise<void> {
    if (guided && fleet.activeBase) {
      ui.toast('快速部署仅用于本机，请先回到当前面板。', 'info');
      return;
    }
    if (view.createBusy && !siteRun) {
      ui.toast('正在提交站点配置，请等待完成。', 'info');
      return;
    }
    guidedEpoch = fleet.epoch;
    view.loadingDefaults = guided;
    view.guided = guided;
    resources.reset();
    resourceBase = fleet.activeBase;
    view.review = '';
    view.advanced = false;
    const seq = ++siteGateSeq;
    try {
      await loadSiteModal(guided, seq);
    } finally {
      if (seq === siteGateSeq) view.loadingDefaults = false;
    }
  }

  async function loadSiteModal(guided: boolean, seq: number): Promise<void> {
    const base = fleet.activeBase, ep = fleet.epoch;
    const status = useStatusStore();
    setMsg('form-msg', '');
    view.probeMsgCls = 'field-msg';
    view.probeMsgText = '';
    view.targetMsgCls = 'field-msg';
    view.targetMsgText = '';
    if (guided) writeForm(EMPTY_FORM);
    else writeForm({ targetHost: fleet.activeBase ? hostOf(fleet.activeBase) : '', targetToken: fleet.activeBase ? fleet.getActiveToken() : '' });
    setSiteRooms(undefined);
    resetSitePicks();
    sitePassedBase = null;
    siteRun = null;
    renderSiteStage('');
    // 先按面板手上的状态摆样子，免得闪一下；放不放行以下面刚取到的为准，提交时还要再判一次。
    // 面板看的是这台服务器上别的站点时，手上的状态不是默认站点的，不拿来摆
    const seen: SiteGate = fleet.curSite ? { ok: false, reason: 'unknown' } : siteCreateGate(status.lastStatus, fleet.agentInfo);
    renderSiteGate(seen.reason === 'unknown' ? null : seen, base);
    if (seen.mode === 'new') fillSiteFormFromDefaults(null);
    if (seen.reason === 'unknown') view.targetMsgText = '正在确认这台服务器的配置状态…';
    ui.showModal('site-modal', guided ? '#site-e3d-root' : undefined);
    const { st, why, g } = await readSiteGate(base, undefined, false);
    if (base !== fleet.activeBase || ep !== fleet.epoch || seq !== siteGateSeq) return;
    view.targetMsgText = '';
    renderSiteGate(g, base, why);
    if (!g.ok) return;
    if (g.mode === 'new') {
      fillSiteFormFromDefaults(null);
      const defs = await readSiteDefaults(base, undefined, false);
      if (base !== fleet.activeBase || ep !== fleet.epoch || seq !== siteGateSeq) return;
      fillSiteFormFromDefaults(defs.d);
      resources.reset(defs.d, true);
      renderSiteDefaults(defs.d, defs.why);
      if (guided && !defs.d?.ports) view.advanced = true;
      resumeSiteJob(st, base, fleet.getTokenForBase(base));
      return;
    }
    try {
      const cfg = await call('/v1/config', { site: '' }, base);
      if (base !== fleet.activeBase || ep !== fleet.epoch || seq !== siteGateSeq) return;
      fillSiteFormFromConfig(cfg);
      resources.reset(cfg, true);
      const problem = guided ? autoInitProblem(cfg) : '';
      if (problem) {
        setMsg('form-msg field-msg err', problem);
        setCreateOff(true, '请先检查启动时的自动初始化设置');
      }
      void loadSiteProjects();
    } catch (_) {
      if (guided && ep === fleet.epoch && seq === siteGateSeq) {
        setMsg('form-msg field-msg err', '读取配置失败，无法检查自动初始化范围。请检查连接后重新打开向导。');
        setCreateOff(true, '请重新读取配置');
      }
      // 配置没读到：表单留着发布包里的样子，人自己填
    }
  }

  // 关掉向导就不再跟新建任务的进度了：任务在那台服务器上接着做，再打开向导会接着跟
  function closeSiteModal(): void {
    siteRun = null;
    siteGateSeq++;
    if (view.guided) {
      writeForm({ dbPass: '', targetToken: '' });
      view.review = '';
      view.loadingDefaults = false;
    }
    ui.hideModal('site-modal');
  }

  function applySitePreset(mode: 'local' | 'net'): void {
    const defIp = defIpFor(getSiteTarget().base);
    if (mode === 'local') {
      writeForm({ loopback: 'false', dbHost: defIp, portDb: 8009, portBe: 8022, portRs: 9098, portFe: 3100 });
    } else {
      writeForm({ loopback: 'false' });
      if (!readForm().dbHost.trim()) writeForm({ dbHost: defIp });
    }
  }

  async function probeSitePath(): Promise<void> {
    const p = readForm().e3dRoot.trim();
    if (!p) {
      setFieldMsg('probe', 'err', '请先输入 E3D 根目录');
      return;
    }
    const { base, tok, raw } = getSiteTarget();
    if (badTarget({ base, raw })) {
      setFieldMsg('probe', 'err', '目标服务器地址格式不对');
      return;
    }
    const ep = fleet.epoch;
    try {
      const r = await call('/v1/fs/probe?path=' + encodeURIComponent(p), { silentAuth: true, site: '' }, base, tok);
      if (ep !== fleet.epoch) return;
      if (r.exists && r.is_dir && r.readable) {
        setFieldMsg('probe', 'ok', '✓ 目标服务器目录存在且可读');
        void loadSiteProjects();
      } else if (r.exists && !r.is_dir) {
        setFieldMsg('probe', 'err', '✕ 该路径是文件而不是目录');
      } else {
        setFieldMsg('probe', 'err', '✕ 目标服务器目录不存在或不可读');
      }
    } catch (e) {
      if (ep !== fleet.epoch) return;
      setFieldMsg('probe', 'err', '检测失败: ' + (e as Error).message);
    }
  }

  // =========================================================================
  // 「工程名称」「MDB 名称」右边的下拉框：E3D 根目录里认得出的工程、所选工程系统库里的 MDB（GET /v1/e3d/*）。
  // 两个输入框照旧能手填；目标代理太老、没有这两个接口（404）时不出下拉框
  // =========================================================================
  // 旧的 setSiteFieldMsg(id, cls, text)：三行提示分别是目标服务器、根目录、MDB
  function setFieldMsg(which: 'probe' | 'mdb', cls: string, text: string): void {
    const c = cls ? 'field-msg ' + cls : 'field-msg';
    if (which === 'probe') { view.probeMsgCls = c; view.probeMsgText = text; } else { view.mdbMsgCls = c; view.mdbMsgText = text; }
  }
  function fillSitePick(which: 'name' | 'mdb', items: [string, string][], head: string): void {
    const pick = which === 'name' ? view.namePick : view.mdbPick;
    pick.items = ([['', head]] as [string, string][]).concat(items);
    pick.value = '';
    pick.hidden = !items.length;
  }
  function siteProjectFolder(): string {
    const f = readForm();
    return f.dir.trim() || f.name.trim();
  }
  function clearSiteMdbs(): void {
    siteMdbSeq++;
    siteMdbs = [];
    fillSitePick('mdb', [], '');
    setFieldMsg('mdb', '', '');
  }
  function resetSitePicks(): void {
    siteProjSeq++;
    siteProjects = [];
    fillSitePick('name', [], '');
    clearSiteMdbs();
  }

  async function loadSiteProjects(): Promise<void> {
    const seq = ++siteProjSeq;
    siteProjects = [];
    fillSitePick('name', [], '');
    const root = readForm().e3dRoot.trim();
    const { base, tok, raw } = getSiteTarget();
    if (!root || badTarget({ base, raw })) return loadSiteMdbs();
    const ep = fleet.epoch;
    // 根目录里一个工程都认不出、或根目录本身不对（4xx）时，所填工程也读不出 MDB，MDB 那行就不再跟着报一遍
    let readMdbs = true;
    try {
      const r = await call('/v1/e3d/projects?root=' + encodeURIComponent(root), { silentAuth: true, site: '' }, base, tok);
      if (seq !== siteProjSeq || ep !== fleet.epoch) return;
      const list: Array<{ name: string; code?: string }> = Array.isArray(r && r.projects) ? r.projects : [];
      siteProjects = list.map((p) => p.name);
      fillSitePick('name', list.map((p) => [p.name, p.code ? `${p.name}（${p.code}）` : p.name] as [string, string]), `选工程（${list.length} 个）`);
      syncSiteProjectPick();
      if (list.length) setFieldMsg('probe', 'ok', `✓ 找到 ${list.length} 个 E3D 工程，可在「工程名称」右边下拉选`);
      else {
        readMdbs = false;
        setFieldMsg('probe', 'warn', '这个目录下没找到 E3D 工程（工程文件夹里要有 xxx000\\xxxsys）；E3D 根目录要填各工程文件夹的上一级');
      }
    } catch (e) {
      if (seq !== siteProjSeq || ep !== fleet.epoch) return;
      const err = e as ApiError;
      if (!(err && err.status === 404)) setFieldMsg('probe', 'err', '✕ 列工程失败: ' + err.message);
      readMdbs = !(err && err.status !== undefined && err.status >= 400 && err.status < 500);
    }
    if (readMdbs) void loadSiteMdbs();
    else {
      clearSiteMdbs();
      syncSiteMdbPick();
    }
  }
  function syncSiteProjectPick(): void {
    const folder = siteProjectFolder().toLowerCase();
    view.namePick.value = siteProjects.find((n) => n.toLowerCase() === folder) || '';
  }
  function onSiteProjectEdited(): void {
    syncSiteProjectPick();
    void loadSiteMdbs();
  }
  function pickSiteProject(name: string): void {
    if (!name) return;
    view.namePick.value = name;
    writeForm({ name, dir: '' });
    void loadSiteMdbs();
  }

  async function loadSiteMdbs(): Promise<void> {
    clearSiteMdbs();
    const seq = siteMdbSeq;
    const root = readForm().e3dRoot.trim();
    const folder = siteProjectFolder();
    const { base, tok, raw } = getSiteTarget();
    // 读不了清单的时候（没填全、目标地址不对、下面老代理的 404）这一行没有别的话要说：名称里带斜杠的照样当场说
    if (!root || !folder || badTarget({ base, raw })) return syncSiteMdbPick();
    const ep = fleet.epoch;
    setFieldMsg('mdb', '', `正在读 ${folder} 的 MDB …`);
    try {
      const q = '?root=' + encodeURIComponent(root) + '&project=' + encodeURIComponent(folder);
      const r = await call('/v1/e3d/mdbs' + q, { silentAuth: true, site: '' }, base, tok);
      if (seq !== siteMdbSeq || ep !== fleet.epoch) return;
      siteMdbs = Array.isArray(r && r.mdbs) ? r.mdbs : [];
      fillSitePick('mdb', siteMdbs.map((m) => [m, m] as [string, string]), `选 MDB（${siteMdbs.length} 个）`);
      if (siteMdbs.length) syncSiteMdbPick();
      else setFieldMsg('mdb', 'warn', `${folder} 的系统库里没有 MDB`);
    } catch (e) {
      if (seq !== siteMdbSeq || ep !== fleet.epoch) return;
      const err = e as ApiError;
      if (err && err.status === 404) {
        setFieldMsg('mdb', '', '');
        syncSiteMdbPick();
      } else setFieldMsg('mdb', 'err', '✕ 读 MDB 失败: ' + err.message);
    }
  }

  // MDB 名字不分大小写（后端也这么认）。名称里带斜杠的提交时不收，所以填完当场就说；只多写了前导 / 的（E3D 里习惯写成 /ALL），
  // 去掉以后到清单里对，把该写成什么也说出来。带斜杠时下拉框不跟着选中，留在「选 MDB」那一项上。
  // 清单没读到（没填全、老代理、读失败）时核对不了：这一行只管斜杠这一件事，别的话不动
  function syncSiteMdbPick(): void {
    const said = '✕ MDB 名称不能包含斜杠';
    const raw = readForm().mdb.trim();
    const slash = /[\\/]/.test(raw);
    const cur = raw.replace(/^\/+/, '');
    const hit = siteMdbs.find((m) => m.toUpperCase() === cur.toUpperCase()) || '';
    if (siteMdbs.length) view.mdbPick.value = slash ? '' : hit;
    if (slash) {
      const want = hit || (siteMdbs.length || /[\\/]/.test(cur) ? '' : cur);
      setFieldMsg('mdb', 'err', said + (want ? '，请写成 ' + want : siteMdbs.length ? '，请从右边下拉选' : ''));
      return;
    }
    if (!siteMdbs.length) {
      if (view.mdbMsgText.startsWith(said)) setFieldMsg('mdb', '', '');
      return;
    }
    const folder = siteProjectFolder();
    if (hit || !cur) setFieldMsg('mdb', 'ok', `✓ ${folder} 里有 ${siteMdbs.length} 个 MDB，可在右边下拉选`);
    else setFieldMsg('mdb', 'warn', `${folder} 的系统库里没有叫 ${cur} 的 MDB，请从右边下拉选`);
  }
  function pickSiteMdb(name: string): void {
    if (!name) return;
    writeForm({ mdb: name });
    syncSiteMdbPick();
  }
  // 所填的 MDB 这个工程里有没有（空着按 ALL 算）。清单读到了、里面没有才算问题；清单没读到或者是空的，核对不了，不拦
  function siteMdbProblem(mdb: string): string {
    if (!siteMdbs.length) return '';
    const cur = String(mdb || '').trim().replace(/^\/+/, '') || 'ALL';
    if (siteMdbs.some((m) => m.toUpperCase() === cur.toUpperCase())) return '';
    return `${siteProjectFolder()} 的系统库里没有叫 ${cur} 的 MDB，请从右边下拉选`;
  }

  // =========================================================================
  // 提交
  // =========================================================================
  // 表单里的服务设置。首次配置把数据库地址补成本机、把站点名设成工程名；
  // 新建站点（fresh）没填的数据库地址、用户名、密码不带，由那台服务器用发布包里的缺省，站点名也由它按工程名定
  function readSiteServices(fresh: boolean, name: string): Record<string, unknown> {
    const f = readForm();
    const dbHost = f.dbHost.trim();
    const dbUser = f.dbUser.trim();
    const dbPass = f.dbPass;
    const svcs: Record<string, unknown> = {
      database: Number(f.portDb),
      backend: Number(f.portBe),
      rs_server: Number(f.portRs),
      frontend: Number(f.portFe),
      loopback_only: f.loopback === 'true'
    };
    if (fresh) {
      if (dbHost || view.guided) svcs.database_host = dbHost || defIpFor(getSiteTarget().base);
      if (dbUser) svcs.database_user = dbUser;
    } else {
      svcs.database_host = dbHost || defIpFor(getSiteTarget().base);
      svcs.database_user = dbUser;
      svcs.stack_name = name || null;
    }
    svcs.room_enabled = view.guided || f.roomEnabled;
    if (dbPass) svcs.database_password = dbPass;
    return svcs;
  }

  const jobIdOf = (r: ApiData): unknown => (r.job_id != null ? r.job_id : (r.job && r.job.id != null ? r.job.id : r.id));

  async function createAndStartSite(): Promise<void> {
    if (view.createBusy || (view.guided && (view.createOff || view.loadingDefaults || view.busy))) return;
    if (view.guided && guidedEpoch !== fleet.epoch) {
      setMsg('form-msg field-msg err', '目标已切换，请关闭弹窗后重新配置。');
      return;
    }
    const jobs = useJobsStore();
    const { base, tok, raw } = getSiteTarget();
    if (badTarget({ base, raw })) {
      setMsg('form-msg field-msg err', '目标服务器地址格式不对');
      return;
    }
    const fresh = siteMode.value === 'new';
    const f = readForm();
    const proj = {
      e3d_root: f.e3dRoot.trim(),
      name: f.name.trim(),
      dir: f.dir.trim(),
      code: f.code.trim(),
      e3d_version: (f.version || '').trim() || 'e3d31',
      mdb: f.mdb.trim() || 'ALL'
    };
    const svcs = readSiteServices(fresh, proj.name);
    // 端口保护名单：面板手上那份是当前站点的，只有看着默认站点做首次配置时才用得上；新建站点的端口由那台服务器在提交前核对
    const guard = !fresh && base === fleet.activeBase && !fleet.curSite ? useConfigStore().guardCfg : null;
    if (resources.state.advice && resourceBase !== base) {
      setMsg('form-msg field-msg warn', '目标已切换，请连接并读取目标主机配置。');
      return;
    }
    const vErr: string = resources.append(svcs) || validateProjectAndPorts(proj, svcs, true, guard);
    if (vErr) {
      if (view.guided) {
        view.review = '';
        view.advanced = true;
      }
      setMsg('form-msg field-msg err', vErr);
      return;
    }
    const mErr = siteMdbProblem(proj.mdb);
    if (mErr) {
      view.review = '';
      setFieldMsg('mdb', 'err', '✕ ' + mErr);
      setMsg('form-msg field-msg err', mErr);
      return;
    }

    const ep = fleet.epoch;
    const seq = siteGateSeq;
    view.createBusy = true;
    try {
      if (view.guided && !view.review) {
        setMsg('form-msg', '正在检查工程目录…');
        const dir = await call('/v1/fs/probe?path=' + encodeURIComponent(proj.e3d_root), { site: '' }, base, tok);
        if (seq !== siteGateSeq || ep !== fleet.epoch) return;
        if (!dir?.exists || !dir.is_dir || !dir.readable) {
          setMsg('form-msg field-msg err', '目标服务器上找不到可读的 E3D 根目录，请检查路径和访问权限。');
          return;
        }
        await loadSiteMdbs();
        if (seq !== siteGateSeq || ep !== fleet.epoch) return;
        const problem = siteMdbProblem(proj.mdb);
        if (problem || !siteMdbs.length) {
          setMsg('form-msg field-msg err', problem || view.mdbMsgText || '无法读取 MDB 清单，请检查工程目录和代理版本。');
          return;
        }
        view.review = [
          '目标服务器  ' + (base ? hostOf(base) : pageHost),
          (fresh ? '新建站点  ' : '首次配置  ') + proj.name + '（工程代号 ' + proj.code + '）',
          '工程目录  ' + proj.e3d_root + ' / ' + (proj.dir || proj.name),
          'MDB  ' + proj.mdb + '  ·  ' + proj.e3d_version,
          '访问范围  ' + (svcs.loopback_only ? '仅本机' : '本机和外网（全部网卡），请核对防火墙与访问授权'),
          '服务端口  数据库 ' + svcs.database + '  ·  后端 ' + svcs.backend + '  ·  rs-server ' + svcs.rs_server + '  ·  前端 ' + svcs.frontend,
          ...(svcs.resources ? [resources.summary()] : []),
          '已启用房间计算。初始化完成后，到监控部署面板看房间、选库和打开模型。'
        ].join('\n');
        setMsg('form-msg', '');
        return;
      }
      // 放不放行、按哪一种做，只认这一刻从要写入的那台服务器取到的状态，不看面板缓存的，也不看打开向导时判过的
      const { st, why, g } = await readSiteGate(base, tok, true);
      if (ep !== fleet.epoch || seq !== siteGateSeq) return;
      if (!g.ok) {
        view.review = '';
        siteGateSeq++;
        renderSiteGate(g, base, why);
        setMsg('form-msg', '');
        return;
      }
      if (g.mode !== siteMode.value) {
        view.review = '';
        // 表单是按另一种情况摆的（换了目标没点「连接并读取」，或者那台服务器的情况变了）：不写，按它现在的情况重新读一遍
        await connectSiteTarget();
        if (ep !== fleet.epoch) return;
        setMsg('form-msg field-msg warn', '目标服务器现在的情况和刚才的表单对不上，已经重新读过，请核对后再提交。');
        return;
      }
      if (g.mode === 'new') {
        await createNewSite({ base, tok }, proj, svcs, ep);
        return;
      }
      if (view.guided) {
        const problem = autoInitProblem(await call('/v1/config', { site: '' }, base, tok));
        if (ep !== fleet.epoch || seq !== siteGateSeq) return;
        if (problem) {
          setMsg('form-msg field-msg err', problem);
          return;
        }
      }
      const anyUp = (st.services || []).some(isLocalServiceRunning);
      if (anyUp) {
        const ok = await ui.askConfirm({
          title: `确认在 ${base ? hostOf(base) : pageHost} 创建站点并启动？`,
          body: '会先停止目标服务器上正在运行的服务。',
          okLabel: '继续创建并启动',
          danger: true
        });
        if (!ok || ep !== fleet.epoch) return;
      }
      sitePassedBase = base;

      const target = { base, token: tok, bind: true };
      if (anyUp) {
        setMsg('form-msg', '1/4 正在停止目标服务器当前服务…');
        const dj = await call('/v1/jobs', {
          method: 'POST', silentAuth: true, site: '',
          body: JSON.stringify({ kind: 'down', args: { force: false }, confirm: true, note: 'create-site' })
        }, base, tok);
        if (ep !== fleet.epoch) return;
        await jobs.waitJobDone(jobIdOf(dj), 90000, '', target);
        if (ep !== fleet.epoch) return;
      }
      setMsg('form-msg', '2/4 正在配置目标服务器端口与工作区…');
      await call('/v1/config/services', { method: 'PUT', silentAuth: true, site: '', body: JSON.stringify(svcs) }, base, tok);
      if (ep !== fleet.epoch) return;

      view.msgText = '3/4 正在写入目标服务器工程参数并自检…';
      const cj = await call('/v1/config/project', {
        method: 'PUT', silentAuth: true, site: '',
        body: JSON.stringify(Object.assign({}, proj, { confirm: true, note: 'create-site' }))
      }, base, tok);
      if (ep !== fleet.epoch) return;
      let lowMemory = false;
      try { await jobs.waitJobDone(jobIdOf(cj), 90000, '', target); }
      catch (e) {
        if (!resources.state.advice || !onlyMemoryFailure(e)) throw e;
        lowMemory = true;
      }
      if (ep !== fleet.epoch) return;

      view.msgText = '4/4 正在启动目标服务器全栈服务…';
      if (view.guided) {
        fleet.switchTarget(base, undefined, '');
        closeSiteModal();
        await enterGuidedSite(true, lowMemory);
        return;
      }
      const approval = await useStatusStore().memoryApproval(st, lowMemory, !!resources.state.advice);
      if (ep !== fleet.epoch || seq !== siteGateSeq) return;
      if (!approval) {
        setMsg('form-msg field-msg warn', '配置已保存，已取消启动。');
        return;
      }
      await call('/v1/jobs', {
        method: 'POST', silentAuth: true, site: '',
        body: JSON.stringify({ kind: 'up', ...approval, note: 'create-site' })
      }, base, tok);
      if (ep !== fleet.epoch) return;

      if (base && base !== origin) fleet.saveServerEntry(base, tok);
      // 刚配好的是那台服务器的默认站点：切过去就看它，不看以前在那台服务器上记着的别的站点
      fleet.switchTarget(base, tok, '');
      closeSiteModal();
      ui.switchView('overview');
    } catch (e) {
      if (ep !== fleet.epoch) return;
      setMsg('form-msg field-msg err', '创建站点失败: ' + (e as Error).message);
    } finally {
      view.createBusy = false;
    }
  }

  // 新站点的初始化范围只能在登记后读取。核对新站点自己的配置，再走「一键启动」的存储版本检查。
  async function enterGuidedSite(start: boolean, lowMemory = false): Promise<void> {
    const ep = fleet.epoch;
    if (ui.curView !== 'wizard') ui.switchView('wizard');
    guidedStarted.value++;
    if (start) {
      try {
        const cfg = await api('/v1/config');
        if (ep !== fleet.epoch) return;
        const problem = autoInitProblem(cfg);
        if (problem) ui.toast('站点已创建，未启动。' + problem, 'bad');
        else {
          if (!fleet.agentInfo) await fleet.loadAgentInfo();
          if (ep !== fleet.epoch) return;
          if (fleet.agentInfo) await useStatusStore().startStack(lowMemory);
          else ui.toast('站点已创建，无法读取代理能力，请检查连接后手动启动。', 'bad');
        }
      } catch (_) {
        if (ep === fleet.epoch) ui.toast('站点已创建，未启动。请检查站点配置后重试启动。', 'bad');
      }
    }
  }

  // =========================================================================
  // 新建站点（Spec 042）：在已经有站点的服务器上再建一个，跟着任务走到结束
  // =========================================================================
  // 先请那台服务器只核对、不新建（check_only）：站点名、文件夹、工程代号、端口、磁盘。哪一项不过就把它的话摆出来，
  // 这时那台机器上什么都没写。核对过了问一次，再真的提交，然后跟着任务走
  async function createNewSite(t: { base: string; tok: string }, proj: Record<string, string>, svcs: Record<string, unknown>, ep: number): Promise<void> {
    const guided = view.guided;
    const seq = siteGateSeq;
    const post = (extra: Record<string, unknown>) => call('/v1/sites', {
      method: 'POST', silentAuth: true, site: '',
      body: JSON.stringify(Object.assign({ project: proj, services: svcs, start: !guided, note: 'create-site' }, extra))
    }, t.base, t.tok);
    let name = proj.name;
    let acc: ApiData = null;
    try {
      setMsg('form-msg', '正在请目标服务器核对站点名、工程代号、端口和磁盘空间…');
      const checked = await post({ check_only: true });
      if (ep !== fleet.epoch || seq !== siteGateSeq) return;
      setMsg('form-msg', '');
      name = String((checked && checked.site) || name);
      const ok = await ui.askConfirm({
        title: `在 ${t.base ? hostOf(t.base) : pageHost} 上新建站点「${name}」？`,
        body: siteCreateSummary(checked, svcs) + (guided ? '\n启动前会先核对新站点的自动初始化范围，配置冲突时保留新站点并暂停启动。' : ''),
        okLabel: '新建并启动'
      });
      if (!ok || ep !== fleet.epoch) return;
      setMsg('form-msg', '正在提交…');
      acc = await post({});
      if (ep !== fleet.epoch || seq !== siteGateSeq) return;
      if (!acc || (acc.job_id == null && !(acc.job && acc.job.id != null))) throw new Error('服务器未返回任务编号');
    } catch (e) {
      if (ep !== fleet.epoch) return;
      setMsg('form-msg field-msg err', '没有新建：' + (e as Error).message);
      return;
    }
    setMsg('form-msg', '');
    await followSiteJob({
      startAfterCheck: guided,
      base: t.base,
      tok: t.tok,
      id: acc.job_id != null ? acc.job_id : acc.job.id,
      site: String(acc.site || name),
      ports: { backend: svcs.backend as number, rs_server: svcs.rs_server as number, frontend: svcs.frontend as number },
      loopback: !!svcs.loopback_only,
      ep
    }, acc.job);
  }

  // 任务的进度：拷好的文件数 / 要拷的文件数，step 是正在做的那一步。只有拷程序的那一段能取消：
  // 拷完了（数到头了）就把「取消新建」置灰；到底收不收以那台服务器答的为准
  function renderSiteJob(run: SiteRun, j: ApiData): void {
    const p = j && j.progress, hasBar = !!(p && p.total > 0);
    const what = j && j.state === 'queued' ? '：排队中' : (p && p.step ? '：' + p.step : '…');
    view.jobText = '正在新建站点「' + run.site + '」' + what;
    view.jobCount = hasBar ? `${p.done}/${p.total}` : '';
    view.jobFill = (hasBar ? Math.round(Math.min(1, p.done / p.total) * 100) : 0) + '%';
    if (run.cancelling) return;
    const copied = hasBar && p.done >= p.total;
    view.cancelOff = copied;
    view.cancelTip = copied ? '程序已经拷完，往后的步骤不能取消' : '';
  }

  // 跟着新建任务走到结束：一秒问一次，进度摆在向导里。任务记在那台服务器默认站点的任务表里，所以请求指明默认站点。
  // 连着几次问不到就不跟了（任务不受影响）。run 不再是 siteRun（关了向导）或者面板换了服务器，就悄悄停下
  async function followSiteJob(run: SiteRun, first: ApiData): Promise<void> {
    siteRun = run;
    renderSiteStage('job');
    setMsg('form-msg', '');
    view.jobNote = SITE_JOB_NOTE;
    renderSiteJob(run, first || null);
    const gone = () => run !== siteRun || run.ep !== fleet.epoch;
    let fails = 0;
    for (;;) {
      let j: ApiData = null;
      try {
        const res = await call('/v1/jobs/' + encodeURIComponent(String(run.id)), { silentAuth: true, site: '' }, run.base, run.tok);
        j = (res && res.job) || res;
        fails = 0;
      } catch (e) {
        if (gone()) return;
        if (++fails >= 5) {
          siteRun = null;
          renderSiteStage('');
          setMsg('form-msg field-msg warn', `连着几次没问到任务 #${run.id} 的进度（${(e as Error).message}）。新建不受影响，还在那台服务器上做；稍后再点「创建站点」回来看。`);
          return;
        }
      }
      if (gone()) return;
      if (j && j.state) {
        renderSiteJob(run, j);
        if (!siteJobActive(j)) {
          await finishSiteJob(run, j);
          return;
        }
      }
      await sleep(1000);
      if (gone()) return;
    }
  }

  // 那台服务器上正有一个新建站点的任务在跑（比如刚才关掉了向导）：接着摆它的进度，照样能取消。
  // 站点名从任务记着的工程参数里取，取不到再从任务的叫法（新建站点「X」）里取
  function resumeSiteJob(st: ApiData, base: string, tok: string | undefined): boolean {
    const j = st && st.job;
    if (!siteJobActive(j) || j.kind !== 'create_site') return false;
    const named = (j.args && j.args.project && j.args.project.name) || (/「(.+)」/.exec(j.label || '') || [])[1] || '';
    void followSiteJob({ base, tok, id: j.id, site: String(named), ports: null, loopback: false, ep: fleet.epoch }, j);
    return true;
  }

  // 取消新建：只在拷程序的那一段收（别的时候那台服务器回 501）。收下以后它停下来、删掉这次建的文件夹，任务才算结束
  async function cancelSiteCreate(): Promise<void> {
    const run = siteRun;
    if (!run || run.cancelling) return;
    run.cancelling = true;
    view.cancelOff = true;
    view.cancelTip = '已经请它停下';
    try {
      await call('/v1/jobs/' + encodeURIComponent(String(run.id)) + '/cancel', { method: 'POST', silentAuth: true, site: '' }, run.base, run.tok);
      if (run !== siteRun) return;
      view.jobNote = '已经请它停下：它会把这次建的文件夹删掉，已有的站点不受影响。';
    } catch (e) {
      run.cancelling = false;
      if (run !== siteRun) return;
      view.cancelOff = false;
      view.cancelTip = '';
      view.jobNote = (e as ApiError).status === 501 ? '现在这一步不能取消：只有拷程序的那一段可以取消。' : '取消没发出去：' + (e as Error).message;
    }
  }

  // 新建任务结束了。没建成或者被取消：回到表单，把那台服务器给的话摆出来（填的值都还在，改了可以再提交）。
  // 建成了：记下这台服务器、切到新站点；只让本机访问的直接收起向导，要让别的机器访问的先把防火墙要放行的端口列出来
  async function finishSiteJob(run: SiteRun, j: ApiData): Promise<void> {
    if (!(j.state === 'done' && j.exit_code === 0)) {
      siteRun = null;
      renderSiteStage('');
      const cancelled = j.state === 'cancelled';
      setMsg(cancelled ? 'form-msg field-msg' : 'form-msg field-msg err', j.message || (cancelled ? `新建站点「${run.site}」已取消` : `新建站点「${run.site}」没建成（任务 #${run.id}）`));
      return;
    }
    let ports = run.ports, loopback = run.loopback;
    if (!ports) {
      // 接着跟的任务：端口和访问范围从新站点自己的配置里读，读不到就不列端口
      try {
        const cfg = await call('/v1/config', { silentAuth: true, site: run.site }, run.base, run.tok);
        const got: Record<string, number> = {};
        for (const s of ((cfg && cfg.services) || [])) got[s.name] = s.port;
        if (got.backend && got.rs_server && got.frontend) ports = { backend: got.backend, rs_server: got.rs_server, frontend: got.frontend };
        loopback = !!(cfg && cfg.listen && cfg.listen.loopback_only);
      } catch (_) {
        // 读不到新站点的配置：不列端口，直接收起向导
      }
      if (run !== siteRun || run.ep !== fleet.epoch) return;
    }
    siteRun = null;
    if (view.guided) {
      fleet.switchTarget(run.base, undefined, run.site);
      await enterGuidedSite(!!run.startAfterCheck);
      if (fleet.activeBase !== run.base || fleet.curSite !== run.site) return;
    } else {
      if (run.base && run.base !== origin) fleet.saveServerEntry(run.base, run.tok);
      fleet.switchTarget(run.base, run.tok, run.site);
      ui.switchView('overview');
    }
    const said = j.message || `站点「${run.site}」建好了`;
    if (!ports || loopback) {
      closeSiteModal();
      ui.toast(said, 'ok');
      return;
    }
    renderSiteDone(run.site, ports, said);
  }

  // 建好以后的那一页：面板不代办防火墙（要管理员权限），只列出要放行的端口和一条现成的命令。
  // said 是那台服务器给的结果（建在哪个文件夹、启动任务提交上没有），当这一页的第一句
  function renderSiteDone(site: string, ports: { backend: number; rs_server: number; frontend: number }, said: string): void {
    renderSiteStage('done');
    setMsg('form-msg', '');
    view.doneTitle = said;
    view.donePorts = `后端 ${ports.backend} · rs-server ${ports.rs_server} · 前端 ${ports.frontend}`;
    writeForm({ doneCmd: siteFwCommand(site, ports) });
    view.doneFocusSeq++;
  }

  async function copySiteFwCommand(): Promise<void> {
    if (await copyText(readForm().doneCmd)) {
      ui.toast('已复制放行端口的命令', 'ok');
      return;
    }
    view.doneSelectSeq++;
    ui.toast('浏览器限制自动复制，已为您全选内容，请按 Ctrl+C 复制', 'info');
  }

  /** 只给用例用：在跟的新建任务还在不在、MDB 清单替换 */
  const probe = {
    running: (): boolean => siteRun !== null,
    setMdbs: (list: string[]): void => { siteMdbs = list; }
  };

  return {
    view, siteMode, bindSiteForm, probe, openGuidedSite, guidedStarted,
    getSiteTarget, siteGateNow, renderSiteGate, siteGateGoConfig, siteGateGoImport,
    resourceState: resources.state, refreshResources,
    connectSiteTarget, openSiteModal, closeSiteModal, applySitePreset, probeSitePath,
    loadSiteProjects, onSiteProjectEdited, pickSiteProject, loadSiteMdbs, syncSiteMdbPick, pickSiteMdb, siteMdbProblem, resetSitePicks,
    readSiteServices, createAndStartSite, cancelSiteCreate, copySiteFwCommand
  };
});
