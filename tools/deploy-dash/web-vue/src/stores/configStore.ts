// 「设置」页（按服务分组）：读设置、「只保存」和「保存并重新部署」、保存前对照这台服务器上别的站点的端口（Spec 042）。
// 接替旧分片 f2-config.js 里房间规则以外的部分（房间规则在 roomsStore）。
// 表单的值不进状态（契约 C10）：读到的设置经 fill 写进输入框，保存那一刻从页面登记的读表单里取。
// 分组按钮条的吸顶偏移、滚动时亮哪组、滚到某一组要量页面，由 ConfigView.vue 登记进来（layout）；
// 这里记着「正在读」的那一次，跳到某一组要等它读完、把提示框摆好再滚。
// 「有服务在运行」的提示、护栏、两边配置差异、各组右上角的状态和旧实现一样只在读到设置时按当时的状态摆一次。
import { defineStore } from 'pinia';
import { resourceForm, onlyMemoryFailure, resourceCap } from '../domain/resources';
import { computed, ref, shallowRef } from 'vue';
import { fmtGb } from '../domain/core.js';
import { isLocalServiceRunning, portsClashWithSites, saveClashNote, validateProjectAndPorts, validateRsServerConfig } from '../domain/config.js';
import { cfgTargetText, defaultHostIp, hasSitesCap } from '../domain/servers.js';
import { errWhy, jobIdOf, stateWord } from '../domain/status.js';
import { api, isStale, type ApiData, type ApiError } from '../services/apiClient';
import { useFleetStore } from './fleetStore';
import { useJobsStore } from './jobsStore';
import { useRoomsStore } from './roomsStore';
import { useStatusStore } from './statusStore';
import { useStorageVersionGateStore } from './storageVersionGate';
import { useUiStore } from './uiStore';

/** 设置页的分组：general 是对整套生效的通用项，其余与服务名一一对应 */
export const CFG_GROUPS = ['general', 'database', 'backend', 'rs_server', 'frontend'];
export type ConfigApplyScope = 'history' | 'resources' | 'all' | 'general' | 'database' | 'backend' | 'rs_server' | 'frontend';

/** 设置页上各栏在动手那一刻的值（契约 C10：从页面上读）。下拉框是选中的 value */
export interface ConfigForm {
  e3d_root: string;
  name: string;
  dir: string;
  code: string;
  version: string;
  mdb: string;
  db_host: string;
  db_user: string;
  db_pass: string;
  port_db: string;
  port_be: string;
  port_rs: string;
  rs_plat_url: string;
  rs_plat_ukey: string;
  rs_puhua_ip: string;
  rs_puhua_port: string;
  rs_puhua_user: string;
  rs_puhua_pass: string;
  rs_mysql_ip: string;
  rs_mysql_port: string;
  rs_mysql_user: string;
  rs_mysql_pass: string;
  port_fe: string;
  loopback: string;
}
/** 要写进表单的值：seq 每读到一次设置加一，页面看到新的 seq 就把各栏写进去（密码栏清空） */
export interface ConfigFill extends ConfigForm {
  seq: number;
}
/** 页面登记的几样要量页面的事：量吸顶偏移、按当前滚动位置亮分组按钮、滚到某一组 */
export interface ConfigLayout {
  syncOffsets: () => void;
  spy: () => void;
  scrollTo: (grp: string) => void;
}
/** 各组右上角的状态（未启用 / 运行中 / 已停止 / 异常 / 别的状态词）；没有就是 null */
export interface GroupState {
  cls: string;
  icon: string;
  text: string;
}

const DEFAULT_VERSIONS = ['e3d31', 'e3d210'];
/** 旧版本把端口写在地址里（`10.0.0.10:3306`），新版本是地址、端口两栏；读的时候拆开兜底 */
function splitPuhuaHostPort(host: string, port: string): { host: string; port: string } {
  const h = host.trim();
  if (port || !h) return { host: h, port: String(port || '').trim() };
  const ipv6 = h.startsWith('[');
  const end = ipv6 ? h.lastIndexOf(']') : h.lastIndexOf(':');
  if (end < 0) return { host: h, port: '' };
  const head = h.slice(0, ipv6 ? end + 1 : end).trim();
  const tail = h.slice(end + 1).replace(/^:/, '').trim();
  const n = Number(tail);
  if (!/^\d+$/.test(tail) || !Number.isInteger(n) || n < 1 || n > 65535) return { host: h, port: '' };
  return { host: head, port: tail };
}
const NAME_LOCK_NOTE = '站点的名字就是工程名，建好以后不能改。要用别的工程，请新建一个站点。';
const SVC_TITLES: Record<string, string> = { database: '数据库', backend: '后端', rs_server: 'rs-server', frontend: '前端' };
const svcTitle = (s: string): string => SVC_TITLES[s] || s;

export const useConfigStore = defineStore('config', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const status = useStatusStore();

  const fill = ref<ConfigFill>({
    seq: 0, e3d_root: '', name: '', dir: '', code: '', version: '', mdb: '',
    db_host: '', db_user: '', db_pass: '', port_db: '', port_be: '', port_rs: '',
    rs_plat_url: '', rs_plat_ukey: '', rs_puhua_ip: '', rs_puhua_port: '', rs_puhua_user: '', rs_puhua_pass: '',
    rs_mysql_ip: '', rs_mysql_port: '', rs_mysql_user: '', rs_mysql_pass: '',
    port_fe: '', loopback: 'false'
  });
  /** E3D 版本下拉框里的项：设置里写的版本不在里面就补一项（旧的 setSelectValueWithFallback） */
  const versions = ref<string[]>(DEFAULT_VERSIONS.slice());
  const passPlaceholder = ref('留空不修改（或按模板默认）');
  const platUkeyPlaceholder = ref('输入平台令牌 plat_ukey');
  const puhuaPassPlaceholder = ref('输入布置平台材料库密码');
  const rsMysqlPassPlaceholder = ref('输入 MySQL 密码');
  /** 工程名锁着（GET …/config 的 project_name_locked === true）：输入框只读，下面说明原因 */
  const nameLocked = ref(false);
  const nameNote = computed(() => (nameLocked.value ? NAME_LOCK_NOTE : ''));
  /** 按钮旁那句话和它的类名 */
  const msgText = ref('');
  const msgCls = ref('form-msg');
  /** 正在保存（两个按钮共用）：「保存并重新部署」置灰，再点哪个都不重复做 */
  const saving = ref(false);
  /** 读到的护栏（保存前校验端口是否在保护名单里） */
  const resources = resourceForm();
  function refreshResources() {
    if (!resources.state.advice) return;
    const host = String(readServicesForm().database_host || '');
    return resources.refresh(n => api('/v1/config?simultaneous_sites=' + n + '&database_host=' + encodeURIComponent(host)));
  }
  const guardCfg = shallowRef<ApiData | null>(null);
  const historyEnabled = ref<boolean>();
  // 读到设置时摆的几样
  const lockBanner = ref({ shown: false, text: '' });
  const drift = shallowRef<{ key: string; want: string; have: string }[]>([]);
  const guardItems = shallowRef<[string, string][] | null>(null);
  const groupStates = shallowRef<Record<string, GroupState | null>>({});

  /** 设置页「目标」那一行：哪台服务器；这台服务器有两个以上站点时接着写明是哪个站点 */
  const targetText = computed<string>(() => cfgTargetText({ activeBase: fleet.activeBase, host: fleet.pageHost, siteRows: fleet.siteRows, curSite: fleet.curSite }));
  const canHotApply = computed<boolean>(() => Array.isArray(fleet.agentInfo?.caps) && fleet.agentInfo.caps.includes('config.apply.v1'));

  let readForm: (() => ConfigForm) | null = null;
  let layout: ConfigLayout | null = null;
  /** 正在进行的那次读取（旧的 cfgLoading）：跳到某一组要等它读完；没有在读就是 null */
  let loading: Promise<void> | null = null;

  function registerForm(read: () => ConfigForm): void {
    readForm = read;
  }
  function registerLayout(l: ConfigLayout | null): void {
    layout = l;
  }
  function setMsg(cls: string, text: string): void {
    msgCls.value = cls;
    msgText.value = text;
  }
  const isLoading = (): boolean => loading !== null;

  // 读到设置时摆一次（旧的 renderConfigExtras）：后端配置已生成或有本机服务在跑时的提示、两边配置差异、护栏
  function takeExtras(cfg: ApiData): void {
    const st = status.lastStatus;
    const bc = (cfg && cfg.backend_config) || {};
    const generated = !!(bc.generated || (st && st.backend_config_generated));
    const anyRun = !!(st && (st.services || []).some(isLocalServiceRunning));
    if (generated || anyRun) {
      const parts: string[] = [];
      if (generated) parts.push('后端配置（DbOption.toml）已生成：保存设置时会同步更新端口、工程参数与数据库连接项。');
      if (anyRun) {
        parts.push(
          canHotApply.value
            ? '当前有本机服务在运行：推荐使用「保存并热更新」或各组「应用本组」（仅重启受影响服务），「只保存」会被代理拒绝。'
            : '当前有本机服务在运行：修改服务端口、数据库或工程参数请先在概览页全部停止，或点下方「保存并重新部署」。'
        );
      }
      lockBanner.value = { shown: true, text: parts.join(' ') };
    } else {
      lockBanner.value = { shown: false, text: lockBanner.value.text };
    }
    const d: ApiData[] = Array.isArray(bc.drift) && bc.drift.length ? bc.drift : (st && st.drift) || [];
    drift.value = d.map((x) => ({ key: String(x.key ?? ''), want: String(x.want ?? ''), have: String(x.have ?? '') }));
    const g = (cfg && cfg.guard) || (st && st.guard) || null;
    guardItems.value = g
      ? [
          ['开工内存线', g.min_commit_free_gb > 0 ? `${fmtGb(g.min_commit_free_gb)} GB` : '未配'],
          ['收摊内存线', g.abort_commit_free_gb > 0 ? `${fmtGb(g.abort_commit_free_gb)} GB` : '未配'],
          ['后端上限', g.max_backend_gb > 0 ? `${fmtGb(g.max_backend_gb)} GB` : '未配'],
          ['磁盘红线', `${fmtGb(g.min_disk_free_gb > 0 ? g.min_disk_free_gb : 2)} GB`],
          ['保护端口', Array.isArray(g.protect_ports) && g.protect_ports.length ? g.protect_ports.join(', ') : '无']
        ]
      : null;
  }

  // 各组右上角的状态（旧的 renderConfigGroupStates）：设置里关掉的算未启用，其余看状态里那个服务
  function takeGroupStates(cfgServices: ApiData[] | undefined): void {
    const enabledOf: Record<string, boolean> = {};
    for (const s of cfgServices || []) enabledOf[s.name] = s.enabled !== false;
    const live: Record<string, ApiData> = {};
    for (const s of (status.lastStatus && status.lastStatus.services) || []) live[s.name] = s;
    const out: Record<string, GroupState | null> = {};
    for (const name of CFG_GROUPS.slice(1)) {
      const s = live[name];
      let v: GroupState | null = null;
      if (enabledOf[name] === false || (s && (s.enabled === false || s.state === 'disabled'))) v = { cls: 'dis', icon: '', text: '未启用' };
      else if (s && s.state === 'ok') v = { cls: 'ok', icon: 'check', text: '运行中' };
      else if (s && s.state === 'stopped') v = { cls: 'off', icon: 'square', text: '已停止' };
      else if (s && s.state === 'bad') v = { cls: 'bad', icon: 'x', text: '异常' };
      else if (s && s.state) v = { cls: 'off', icon: '', text: stateWord(s.state) };
      out[name] = v;
    }
    groupStates.value = out;
  }

  /**
   * 读一遍设置（进设置页、点「重新读取」、切换目标以后、保存成功以后）。keepMsg 为 true：保存成功后紧接着的那次重新读取，
   * 读成功也留着按钮旁的提示（不然「已保存」刚显示就被清掉）。
   */
  async function loadConfig(keepMsg?: boolean): Promise<void> {
    // 进设置页时：按钮条这时才量得到高度；切页不会把滚动位置归零，分组按钮先按当前位置亮一次
    if (layout) {
      layout.syncOffsets();
      layout.spy();
    }
    let loaded: () => void = () => {};
    const mine = new Promise<void>((resolve) => { loaded = resolve; });
    loading = mine;
    historyEnabled.value = undefined;
    try {
      const res = await api('/v1/config');
      if (loading === mine && typeof res.history_archive_enabled === 'boolean') historyEnabled.value = res.history_archive_enabled;
      const p = res.project || {};
      const svcs: Record<string, unknown> = {};
      for (const s of res.services || []) svcs[s.name] = s.port;
      const db = res.database || {};
      const rs = res.rs_server || {};
      const puhua = splitPuhuaHostPort(rs.puhua_database_ip || '', rs.puhua_database_port || '');
      const version = String(p.e3d_version || 'e3d31');
      if (version && !versions.value.includes(version)) versions.value = versions.value.concat(version);
      fill.value = {
        seq: fill.value.seq + 1,
        e3d_root: p.e3d_root || '',
        name: p.name || '',
        dir: p.dir || '',
        code: p.code || '',
        version,
        mdb: p.mdb || 'ALL',
        db_host: db.host || defaultHostIp(fleet.activeBase, fleet.agentInfo, location.hostname),
        db_user: db.user || '',
        db_pass: '',
        port_db: String(svcs.database || 8009),
        port_be: String(svcs.backend || 8022),
        port_rs: String(svcs.rs_server || 9098),
        rs_plat_url: rs.plat_url || '',
        rs_plat_ukey: '',
        rs_puhua_ip: puhua.host,
        rs_puhua_port: puhua.port,
        rs_puhua_user: rs.puhua_database_user || '',
        rs_puhua_pass: '',
        rs_mysql_ip: rs.mysql_ip || '',
        rs_mysql_port: rs.mysql_port || '',
        rs_mysql_user: rs.mysql_user || '',
        rs_mysql_pass: '',
        port_fe: String(svcs.frontend || 3100),
        loopback: String(!!(res.listen && res.listen.loopback_only))
      };
      passPlaceholder.value = db.password_set ? '已设置（留空保留原密码）' : '输入数据库密码（如 root）';
      platUkeyPlaceholder.value = rs.plat_ukey_set ? '已设置（留空保留原令牌）' : '输入平台令牌 plat_ukey';
      puhuaPassPlaceholder.value = rs.puhua_database_password_set ? '已设置（留空保留原密码）' : '输入布置平台材料库密码';
      rsMysqlPassPlaceholder.value = rs.mysql_password_set ? '已设置（留空保留原密码）' : '输入 MySQL 密码';
      guardCfg.value = res.guard || null;
      resources.reset(res);
      nameLocked.value = res.project_name_locked === true;
      takeExtras(res);
      takeGroupStates(res.services);
      useRoomsStore().takeConfigRooms(res.rooms || null);
      if (keepMsg !== true) msgText.value = '';
    } catch (e) {
      if (isStale(e)) return;
      const err = e as ApiError;
      if (err && err.status === 401) return;
      setMsg('form-msg field-msg err', '读取失败: ' + errWhy(err, fleet.activeBase, fleet.pageHost));
    } finally {
      if (loading === mine) loading = null;
      loaded();
    }
  }

  /**
   * 跳到设置页的某一组（服务名或 general）。设置还在读的话等它读完再滚（最多等 1.5 秒）：
   * 读完以后「有服务在运行」的提示、护栏和不一致表才摆出来，先滚的话落点会被它们顶偏
   */
  function gotoConfigGroup(grp: string): void {
    let done = false;
    const go = (): void => {
      if (done) return;
      done = true;
      if (layout) layout.scrollTo(grp);
    };
    const wait = (): void => {
      const pending = loading;
      if (!pending) go();
      else void pending.then(wait);
    };
    wait();
    if (!done) setTimeout(go, 1500);
  }

  /** 保存时要写的工程参数（旧的 readConfigForm） */
  function readConfigForm(): Record<string, string> {
    const f = readForm ? readForm() : null;
    const v = (k: keyof ConfigForm): string => (f ? String(f[k] || '') : '');
    return {
      e3d_root: v('e3d_root').trim(),
      name: v('name').trim(),
      dir: v('dir').trim(),
      code: v('code').trim(),
      e3d_version: v('version').trim() || 'e3d31',
      mdb: v('mdb').trim() || 'ALL'
    };
  }
  /** 保存时要写的服务端口和数据库设置（旧的 readServicesForm）；密码没填就不带 */
  function readServicesForm(): Record<string, unknown> {
    const f = readForm ? readForm() : null;
    const v = (k: keyof ConfigForm): string => (f ? String(f[k] || '') : '');
    const out: Record<string, unknown> = {
      database: Number(v('port_db')),
      backend: Number(v('port_be')),
      rs_server: Number(v('port_rs')),
      frontend: Number(v('port_fe')),
      loopback_only: v('loopback') === 'true',
      database_host: v('db_host').trim() || defaultHostIp(fleet.activeBase, fleet.agentInfo, location.hostname),
      database_user: v('db_user').trim(),
      rs_plat_url: v('rs_plat_url').trim(),
      rs_puhua_database_ip: v('rs_puhua_ip').trim(),
      rs_puhua_database_port: v('rs_puhua_port').trim(),
      rs_puhua_database_user: v('rs_puhua_user').trim(),
      rs_mysql_ip: v('rs_mysql_ip').trim(),
      rs_mysql_port: v('rs_mysql_port').trim(),
      rs_mysql_user: v('rs_mysql_user').trim()
    };
    if (v('db_pass')) out.database_password = v('db_pass');
    if (v('rs_plat_ukey')) out.rs_plat_ukey = v('rs_plat_ukey');
    if (v('rs_puhua_pass')) out.rs_puhua_database_password = v('rs_puhua_pass');
    if (v('rs_mysql_pass')) out.rs_mysql_password = v('rs_mysql_pass');
    return out;
  }

  /**
   * 保存前先对照这台服务器上别的站点：现读一次站点清单，新端口撞了别的站点的服务端口就返回那句话，调用方不往下做。
   * 只有不止一个站点时才问；读不到清单就不拦（写入时那台服务器还会对照一遍）。等答复时换了目标：抛 StaleResponse
   */
  async function sitePortsClashNow(svcs: Record<string, unknown>): Promise<string> {
    const rows = fleet.siteRows;
    if (!hasSitesCap(fleet.agentInfo) || !Array.isArray(rows) || rows.length < 2) return '';
    const mine = fleet.curSite;
    try {
      const res = await api('/v1/sites', { silentAuth: true });
      if (!res || res.schema !== 1 || !Array.isArray(res.sites)) return '';
      return portsClashWithSites(svcs, res.sites, mine);
    } catch (e) {
      if (isStale(e)) throw e;
      return '';
    }
  }

  async function saveConfigOnly(): Promise<void> {
    if (saving.value) return;
    const rooms = useRoomsStore();
    const proj = readConfigForm();
    const svcs = readServicesForm();
    const roomsForm = rooms.readRoomsForm('cfg');
    Object.assign(svcs, roomsForm.body);
    const vErr = resources.append(svcs) || validateProjectAndPorts(proj, svcs, true, guardCfg.value) || validateRsServerConfig(svcs) || roomsForm.err;
    if (vErr) {
      setMsg('form-msg field-msg err', vErr);
      return;
    }
    const ok = await ui.askConfirm({
      title: '保存全部设置？',
      body: '会把各服务分组里的设置一起写入 stack.toml 并运行自检（要求本机服务当前已停止）。',
      okLabel: '保存设置'
    });
    if (!ok || saving.value) return;
    saving.value = true;
    let portsSaved = false;
    try {
      const clash = await sitePortsClashNow(svcs);
      if (clash) {
        setMsg('form-msg field-msg err', clash);
        return;
      }
      setMsg('form-msg', '1/2 正在保存服务端口与数据库设置…');
      await api('/v1/config/services', { method: 'PUT', body: JSON.stringify(svcs) });
      portsSaved = true;
      msgText.value = '2/2 正在保存工程参数并自检…';
      const res = await api('/v1/config/project', { method: 'PUT', body: JSON.stringify(Object.assign({}, proj, { confirm: true, note: 'web-dashboard' })) });
      const jid = jobIdOf(res);
      if (jid) {
        try { await useJobsStore().waitJobDone(jid, 60000); }
        catch (e) {
          if (!resourceCap(fleet.agentInfo) || !onlyMemoryFailure(e)) throw e;
          setMsg('form-msg field-msg warn', '配置已保存。可提交内存低于启动线，可在启动时确认本次继续。');
          void loadConfig(true);
          return;
        }
      }
      setMsg('form-msg field-msg ok', roomsForm.changed ? '设置已保存并同步到底层配置；房间设置在后端下次启动时生效' : '设置已保存并同步到底层配置');
      void status.refreshNow();
      void loadConfig(true);
    } catch (e) {
      if (isStale(e)) return;
      setMsg('form-msg field-msg err', '保存失败: ' + (e as Error).message + saveClashNote(e, portsSaved, false));
    } finally {
      saving.value = false;
    }
  }

  async function saveAndRedeploy(): Promise<void> {
    if (saving.value) return;
    const rooms = useRoomsStore();
    const jobs = useJobsStore();
    const proj = readConfigForm();
    const svcs = readServicesForm();
    const roomsForm = rooms.readRoomsForm('cfg');
    Object.assign(svcs, roomsForm.body);
    const vErr = resources.append(svcs) || validateProjectAndPorts(proj, svcs, true, guardCfg.value) || validateRsServerConfig(svcs) || roomsForm.err;
    if (vErr) {
      setMsg('form-msg field-msg err', vErr);
      return;
    }
    const ok = await ui.askConfirm({
      title: '保存并重新部署？',
      body: '会先停止所有在运行的本机服务，写入端口和工程配置并自检，然后重新启动全套服务。',
      okLabel: '保存并重新部署',
      danger: true
    });
    if (!ok || saving.value) return;
    saving.value = true;
    let stopped = false;
    let portsSaved = false;
    try {
      const clash = await sitePortsClashNow(svcs);
      if (clash) {
        setMsg('form-msg field-msg err', clash);
        return;
      }
      const st = await api('/v1/status');
      const anyUp = (st.services || []).some(isLocalServiceRunning);
      if (anyUp) {
        setMsg('form-msg', '1/4 正在停止运行中的服务…');
        const dj = await api('/v1/jobs', { method: 'POST', body: JSON.stringify({ kind: 'down', args: { force: false }, confirm: true, note: 'web-redeploy' }) });
        await jobs.waitJobDone(jobIdOf(dj), 90000);
        stopped = true;
      }
      setMsg('form-msg', '2/4 正在保存服务端口并同步底层配置…');
      await api('/v1/config/services', { method: 'PUT', body: JSON.stringify(svcs) });
      portsSaved = true;
      msgText.value = '3/4 正在保存工程参数并自检…';
      const cj = await api('/v1/config/project', { method: 'PUT', body: JSON.stringify(Object.assign({}, proj, { confirm: true, note: 'web-redeploy' })) });
      const epoch = fleet.epoch;
      let lowMemory = false;
      try { await jobs.waitJobDone(jobIdOf(cj), 90000); }
      catch (e) {
        if (!resourceCap(fleet.agentInfo) || !onlyMemoryFailure(e)) throw e;
        lowMemory = true;
      }
      if (fleet.epoch !== epoch) return;
      const fresh = resourceCap(fleet.agentInfo) ? await api('/v1/status') : st;
      const approval = await status.memoryApproval(fresh, lowMemory);
      if (fleet.epoch !== epoch) return;
      if (approval == null) {
        setMsg('form-msg field-msg warn', '配置已保存，已取消启动。可调整资源设置后重试。');
        return;
      }
      const gate = useStorageVersionGateStore();
      if (gate.isSupported()) {
        const ep = fleet.epoch;
        msgText.value = '4/4 正在核对数据库存储版本…';
        const ok = await gate.ensureBackendStorageVersionReady({ triggerLabel: '重新部署', ensureDatabaseFirst: true, refreshStatusFirst: true });
        if (fleet.epoch !== ep) return;
        if (!ok) {
          setMsg('form-msg field-msg err', '已取消启动全栈服务，配置已保存');
          return;
        }
      }
      msgText.value = '4/4 正在重新启动全栈服务…';
      const uj = await api('/v1/jobs', { method: 'POST', body: JSON.stringify({ kind: 'up', ...approval, note: 'web-redeploy' }) });
      const uid = jobIdOf(uj);
      if (uid != null) jobs.myJobs.add(String(uid));
      setMsg('form-msg field-msg ok', '已触发重新部署启动，请查看概览状态');
      ui.switchView('overview');
    } catch (e) {
      if (isStale(e)) return;
      setMsg('form-msg field-msg err', '重新部署失败: ' + (e as Error).message + saveClashNote(e, portsSaved, stopped));
    } finally {
      saving.value = false;
    }
  }

  function buildApplyPayload(scope: ConfigApplyScope): { payload: Record<string, unknown>; clashProbe: Record<string, unknown> | null; err: string } {
    if (scope === 'history') {
      const current = historyEnabled.value;
      return { payload: { history_archive_enabled: !current }, clashProbe: null,
        err: canHotApply.value && current !== undefined ? '' : '请重新读取站点设置。' };
    }
    const rooms = useRoomsStore();
    const proj = readConfigForm();
    const svcs = readServicesForm();
    const roomsForm = rooms.readRoomsForm('cfg');
    const allSvcs = Object.assign({}, svcs, roomsForm.body);
    let err = '';
    if (scope === 'all') {
      err = validateProjectAndPorts(proj, allSvcs, true, guardCfg.value) || validateRsServerConfig(allSvcs) || roomsForm.err;
    } else if (scope === 'backend') {
      err = validateProjectAndPorts(proj, allSvcs, true, guardCfg.value) || roomsForm.err;
    } else if (scope === 'rs_server') {
      err = validateProjectAndPorts(proj, allSvcs, false, guardCfg.value) || validateRsServerConfig(allSvcs);
    } else if (scope === 'database' || scope === 'frontend') {
      err = validateProjectAndPorts(proj, allSvcs, false, guardCfg.value);
    }
    if (err) return { payload: {}, clashProbe: null, err };

    const payload: Record<string, unknown> = {};
    if (scope === 'all' || scope === 'resources') {
      const issue = resources.append(payload);
      if (issue) return { payload: {}, clashProbe: null, err: issue };
    }
    let clashProbe: Record<string, unknown> | null = null;
    if (scope === 'all' || scope === 'general') {
      payload.loopback_only = svcs.loopback_only;
    }
    if (scope === 'all' || scope === 'database') {
      payload.database = svcs.database;
      payload.database_host = svcs.database_host;
      payload.database_user = svcs.database_user;
      if (svcs.database_password) payload.database_password = svcs.database_password;
      clashProbe = clashProbe || { database: svcs.database };
    }
    if (scope === 'all' || scope === 'backend') {
      payload.backend = svcs.backend;
      payload.project = proj;
      payload.rooms = roomsForm.apiBody;
      clashProbe = clashProbe || { backend: svcs.backend };
    }
    if (scope === 'all' || scope === 'rs_server') {
      payload.rs_server = svcs.rs_server;
      payload.rs_plat_url = svcs.rs_plat_url;
      payload.rs_puhua_database_ip = svcs.rs_puhua_database_ip;
      payload.rs_puhua_database_port = svcs.rs_puhua_database_port;
      payload.rs_puhua_database_user = svcs.rs_puhua_database_user;
      payload.rs_mysql_ip = svcs.rs_mysql_ip;
      payload.rs_mysql_port = svcs.rs_mysql_port;
      payload.rs_mysql_user = svcs.rs_mysql_user;
      if (svcs.rs_plat_ukey) payload.rs_plat_ukey = svcs.rs_plat_ukey;
      if (svcs.rs_puhua_database_password) payload.rs_puhua_database_password = svcs.rs_puhua_database_password;
      if (svcs.rs_mysql_password) payload.rs_mysql_password = svcs.rs_mysql_password;
      clashProbe = clashProbe || { rs_server: svcs.rs_server };
    }
    if (scope === 'all' || scope === 'frontend') {
      payload.frontend = svcs.frontend;
      clashProbe = clashProbe || { frontend: svcs.frontend };
    }
    if (scope === 'all') {
      clashProbe = allSvcs;
    }
    return { payload, clashProbe, err: '' };
  }

  async function runApplyAndWait(payload: Record<string, unknown>, force: boolean, restartTitles: string, note: string): Promise<ApiData> {
    const jobs = useJobsStore();
    const res = await api('/v1/config/apply', {
      method: 'POST',
      body: JSON.stringify(Object.assign({}, payload, { dry_run: false, confirm: true, force, note }))
    });
    const jid = jobIdOf(res);
    if (jid != null) {
      jobs.myJobs.add(String(jid));
      setMsg('form-msg', restartTitles ? `正在保存设置并重启：${restartTitles}…` : '正在应用设置…');
      await jobs.waitJobDone(jid, 180000);
    }
    return res;
  }

  async function applyConfig(scope: ConfigApplyScope = 'all'): Promise<void> {
    if (saving.value) return;
    const ep = fleet.epoch;
    const built = buildApplyPayload(scope);
    async function checkHistory() {
      const current = await api('/v1/config');
      if (fleet.epoch !== ep) return;
      historyEnabled.value = typeof current.history_archive_enabled === 'boolean' ? current.history_archive_enabled : undefined;
      if (historyEnabled.value !== built.payload.history_archive_enabled) throw new Error('归档设置未生效，请重新读取。');
    }
    if (built.err) {
      setMsg('form-msg field-msg err', built.err);
      return;
    }
    saving.value = true;
    try {
      if (built.clashProbe) {
        const clash = await sitePortsClashNow(built.clashProbe);
        if (fleet.epoch !== ep) return;
        if (clash) {
          setMsg('form-msg field-msg err', clash);
          return;
        }
      }
      setMsg('form-msg', '正在分析配置变更影响范围…');
      const preview = await api('/v1/config/apply', {
        method: 'POST',
        body: JSON.stringify(Object.assign({}, built.payload, { dry_run: true }))
      });
      if (fleet.epoch !== ep) return;
      if (preview.mode === 'no_change') {
        if (scope === 'history') {
          await checkHistory();
          if (fleet.epoch !== ep) return;
        }
        setMsg('form-msg', preview.message || '设置没有变化，无需保存或重启');
        return;
      }
      const plan = preview.plan || {};
      const changesText = Array.isArray(plan.changed_fields)
        ? plan.changed_fields.map((f: ApiData) => String(f.label || f.key || '')).filter(Boolean).join('、')
        : '';
      const restartList: string[] = Array.isArray(plan.restart_services) ? plan.restart_services : [];
      const keepList: string[] = Array.isArray(plan.unaffected_running) ? plan.unaffected_running : [];
      const restartTitles = restartList.map(svcTitle).join('、');
      const keepTitles = keepList.map(svcTitle).join('、');
      const restartLine = restartList.length
        ? `仅重启受影响服务：${restartTitles}${keepList.length ? `；保持运行不中断：${keepTitles}` : ''}`
        : '无需重启任何服务（直接保存或热更新生效）';
      const ok = await ui.askConfirm({
        title: restartList.length ? '应用设置并重启受影响服务？' : '应用设置？',
        body: `变更设置：${changesText || '已选分组设置'}\n${restartLine}`,
        okLabel: '确认应用',
        danger: restartList.length > 0
      });
      if (!ok || fleet.epoch !== ep) return;

      const note = scope === 'all' ? 'web-hot-apply' : `web-hot-apply-${scope}`;
      let applied: ApiData;
      try {
        applied = await runApplyAndWait(built.payload, false, restartTitles, note);
        if (fleet.epoch !== ep) return;
      } catch (e) {
        if (isStale(e) || fleet.epoch !== ep) return;
        const job = (e as Error & { job?: ApiData }).job;
        if (scope !== 'history' && job && job.exit_code === 6) {
          const busyDetail = Array.isArray(job.busy_reasons) && job.busy_reasons.length
            ? job.busy_reasons.join('；')
            : String(job.message || (e as Error).message || '后端接口无应答或正在忙');
          const forceOk = await ui.askConfirm({
            title: '后端正在忙，是否强制重启？',
            body: `受影响服务暂未停止：${busyDetail}\n是否强制停止并重启 ${restartTitles}？`,
            okLabel: '强制重启',
            danger: true
          });
          if (fleet.epoch !== ep) return;
          if (!forceOk) {
            setMsg('form-msg field-msg err', '已取消强制重启：' + (e as Error).message);
            return;
          }
          applied = await runApplyAndWait(built.payload, true, restartTitles, note);
          if (fleet.epoch !== ep) return;
        } else {
          throw e;
        }
      }
      if (scope === 'history') {
        await checkHistory();
        if (fleet.epoch !== ep) return;
      }
      const actualRestartList: string[] = Array.isArray(applied.plan?.restart_services) ? applied.plan.restart_services : restartList;
      const actualRestartTitles = actualRestartList.map(svcTitle).join('、');
      const okMsg = actualRestartList.length
        ? `设置已应用，仅重启：${actualRestartTitles}`
        : String(applied.message || plan.summary || '设置已应用');
      setMsg('form-msg field-msg ok', okMsg);
      void status.refreshNow();
      if (scope !== 'history') void loadConfig(true);
    } catch (e) {
      if (isStale(e) || fleet.epoch !== ep) return;
      setMsg('form-msg field-msg err', '应用失败: ' + (e as Error).message);
    } finally {
      saving.value = false;
    }
  }

  /** 切换目标以后：不管看着哪一页都重读设置（和旧实现一样） */
  function afterSwitch(): void {
    resources.reset();
    void loadConfig();
  }

  return {
    resourceState: resources.state, refreshResources, historyEnabled,
    fill, versions, passPlaceholder, platUkeyPlaceholder, puhuaPassPlaceholder, rsMysqlPassPlaceholder,
    nameLocked, nameNote, msgText, msgCls, saving, guardCfg, lockBanner, drift, guardItems, groupStates, targetText, canHotApply,
    registerForm, registerLayout, isLoading, loadConfig, gotoConfigGroup, readConfigForm, readServicesForm, sitePortsClashNow,
    applyConfig, saveConfigOnly, saveAndRedeploy, afterSwitch
  };
});
