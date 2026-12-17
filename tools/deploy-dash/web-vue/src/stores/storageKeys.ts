// 浏览器存储的键（方案附录 B）。键名和值的格式与旧页面一致（契约 C7），用旧页面存下的数据打开新页面要能接着用。
// 升级密钥、协同共享密钥、Broker 口令不在这里：它们只放在 store 的内存里，不落盘。

/** 本页所在那台服务器的访问令牌 */
export const TOKEN_KEY = 'aios_agent_token';
/** 上次登录本页所在那台服务器用的账号名 */
export const USERNAME_KEY = 'aios_agent_username';
/** 部署向导按目标与工程隔离，只存进度、库号和任务标识。 */
export const GUIDE_PREFIX = 'aios_deploy_guide:';
/** 主题：dark 或 light */
export const THEME_KEY = 'aios_dash_theme';
/** 已保存的另外几台服务器：JSON 数组，每项 { base, token, name, note }，刚改过的那一项还带 username */
export const SERVERS_KEY = 'aios_dash_servers';
/** 当前服务器的地址，空串是本页所在的那台 */
export const ACTIVE_SERVER_KEY = 'aios_dash_active_server';
/** 侧栏是否收起：1 或 0 */
export const SIDEBAR_KEY = 'aios_dash_sidebar_collapsed';
/** 15 分钟状态历史（sessionStorage）的键前缀，后面接服务器和站点 */
export const HIST_KEY_PREFIX = 'aios_dash_hist:';
/** 每台服务器上次看的站点：JSON 对象，键是服务器地址（本页所在的那台记在 local 下），值是站点名 */
export const CUR_SITES_KEY = 'aios_dash_cur_sites';
/** 版本对比选的另一台服务器 */
export const CMP_SERVER_KEY = 'aios_dash_cmp_server';
/** 异地协同组状态上次看的是列表还是拓扑：list 或 topo */
export const COLLAB_VIEW_KEY = 'aios_collab_status_view';
/** 增量任务页上次看的是批次还是按名称：batch 或 names。新页面才有，旧页面不读 */
export const QUEUE_MODE_KEY = 'aios_dash_queue_mode';
/**
 * 数据管理页（ADR-109）的键前缀，后面接「服务器|站点」（本页所在的那台记在 local 下）。值是 JSON：
 * { tabs, activeTab, history, favorites, pinned, limit }。新页面才有，旧页面不读。
 */
export const DATA_PAGE_KEY_PREFIX = 'aios_dash_data:';
/**
 * rs-server `/forward` 测试人员选择记忆，键前缀后接「服务器|站点」。
 * 值是 JSON：{ code, major, role }。
 */
export const RS_FORWARD_KEY_PREFIX = 'aios_dash_rs_forward:';
