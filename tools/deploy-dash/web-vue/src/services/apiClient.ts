// 和代理通信的唯一出口，接替旧分片 c1-core.js 的 api()、loginWithPassword() 和 c0-servers.js 里探测用的那次 fetch。
// 请求头、路径改写、401 和报错的写法都照旧实现；多出来的只有一样：发往当前目标的请求记着发出时的纪元，
// 答复回来时目标已经换了就抛 StaleResponse（方案 §3.5 的 S2）。
//
// 每次调用时现取 window.fetch，不在模块加载时存引用：走查场景会临时换掉 window.fetch 来记录和改写请求（契约 C6）。
import { authFailText, sitePath, timeoutSignal } from '../domain/core.js';
import { normalizeServerBase } from '../domain/servers.js';

/** 目标（服务器或站点）已经换了，这份答复作废。它不是出错，不提示；store 的异步动作用 guarded() 收掉它。 */
export class StaleResponse extends Error {
  constructor() {
    super('目标已经切换，这份答复作废');
    this.name = 'StaleResponse';
  }
}

export const isStale = (e: unknown): e is StaleResponse => e instanceof StaleResponse;

/** api() 抛出的错误：字段和旧实现一样 */
export interface ApiError extends Error {
  status?: number;
  /** 代理答复里的 error 字段，比如 site_not_found */
  code?: string;
  data?: unknown;
  /** 401 时：这次请求带没带令牌 */
  hadToken?: boolean;
  /** 答复的格式或协议版本不认识 */
  unknownShape?: boolean;
}

export interface ApiOptions extends Omit<RequestInit, 'headers'> {
  headers?: Record<string, string>;
  /** 这次请求指哪个站点（'' 是默认站点）。没写的，发往当前服务器就按当前站点；发往别的服务器不改写 */
  site?: string;
  /** 401 时不弹登录框 */
  silentAuth?: boolean;
}

export interface ApiTarget {
  /** 指定发往哪台服务器（'' 或本页的地址是本页所在的那台）。不给或给 null：发往当前服务器 */
  base?: string | null;
  /** 指定用哪个令牌（'' 是不带）。不给或给 null：用那台服务器存着的 */
  token?: string | null;
  /**
   * 要不要绑定纪元。缺省：没指定服务器的绑定，指定了服务器的不绑定（跨服务器探测、和另一台对比、导入预览，
   * 这些请求的答复和「现在看着谁」无关，由调用处自己保证只采纳最后一次的结果）。
   */
  bind?: boolean;
}

/** api 要问「现在看着谁」的几件事，由 fleetStore 提供（services 不能反过来引 store） */
export interface ApiHost {
  /** 本页的源，即 location.origin */
  origin(): string;
  /** 当前服务器，'' 是本页所在的那台 */
  activeBase(): string;
  /** 当前站点，'' 是默认站点 */
  curSite(): string;
  /** 切换服务器或站点一次加一 */
  epoch(): number;
  tokenFor(base: string): string;
  /** 发往当前服务器的请求被 401 拒绝（没有 silentAuth）：记下「需要登录」并弹登录框，message 是框里要说的话 */
  onAuthRequired(message: string): void;
}

let host: ApiHost | null = null;

export function bindApiHost(h: ApiHost): void {
  host = h;
}

function needHost(): ApiHost {
  if (!host) throw new Error('apiClient 还没有绑定当前目标（先创建 fleetStore）');
  return host;
}

/** 代理的答复：按接口约定的 JSON，字段由调用处按需取，这一层不逐个字段定类型 */
export type ApiData = any;

/**
 * 发一个请求，统一带 X-Client: web-dashboard。
 * 401 抛出带 status、hadToken 的错误；304 返回 { notModified: true }；其余非 2xx 抛出带 status、code、data 的错误。
 */
export async function api(path: string, opts: ApiOptions = {}, target: ApiTarget = {}): Promise<ApiData> {
  const h = needHost();
  const explicitBase = target.base !== undefined && target.base !== null;
  let base: string = explicitBase ? normalizeServerBase(target.base) : h.activeBase();
  if (base === h.origin()) base = '';
  const tok = target.token !== undefined && target.token !== null ? target.token : h.tokenFor(base);
  const site = typeof opts.site === 'string' ? opts.site : (base === h.activeBase() ? h.curSite() : '');
  const headers: Record<string, string> = Object.assign({ 'Content-Type': 'application/json', 'X-Client': 'web-dashboard' }, opts.headers || {});
  if (tok) headers['Authorization'] = 'Bearer ' + tok;
  const fetchOpts: ApiOptions = Object.assign({}, opts, { headers });
  delete fetchOpts.silentAuth;
  delete fetchOpts.site;

  const bound = target.bind !== undefined ? target.bind : !explicitBase;
  const epoch = h.epoch();
  const stale = () => bound && h.epoch() !== epoch;

  let resp: Response;
  try {
    resp = await window.fetch((base || '') + sitePath(path, site), fetchOpts as RequestInit);
  } catch (e) {
    if (stale()) throw new StaleResponse();
    throw e;
  }
  if (resp.status === 401) {
    if (!opts.silentAuth && base === h.activeBase()) h.onAuthRequired(authFailText(!!tok));
    if (stale()) throw new StaleResponse();
    const err: ApiError = new Error('需要目标服务器访问令牌 (401)');
    err.status = 401;
    err.hadToken = !!tok;
    throw err;
  }
  if (stale()) throw new StaleResponse();
  if (resp.status === 304) return { notModified: true };
  const text = await resp.text();
  if (stale()) throw new StaleResponse();
  let data: ApiData = {};
  try { data = text ? JSON.parse(text) : {}; } catch (_) { data = { raw: text }; }
  if (!resp.ok) {
    const err: ApiError = new Error(data.message || data.error || ('HTTP ' + resp.status));
    err.status = resp.status;
    err.code = data.error || '';
    err.data = data;
    throw err;
  }
  return data;
}

/** 账号登录（POST /v1/auth/login），换回会话令牌。base 为空或是本页的地址：登录本页所在的那台 */
export async function loginWithPassword(base: string, username: string, password: string): Promise<{ token: string; username: string }> {
  const h = needHost();
  const b: string = base && base !== h.origin() ? normalizeServerBase(base) : '';
  const u = String(username || '').trim() || 'admin';
  const p = String(password || '');
  if (!p) throw new Error('请输入密码（默认 admin）');
  const resp = await window.fetch((b || '') + '/v1/auth/login', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'X-Client': 'web-dashboard' },
    body: JSON.stringify({ username: u, password: p }),
    signal: timeoutSignal(5000)
  });
  const text = await resp.text();
  let data: ApiData = {};
  try { data = text ? JSON.parse(text) : {}; } catch (_) { data = {}; }
  if (!resp.ok) {
    throw new Error(data.message || data.error || (resp.status === 401 ? '账号或密码不对' : '登录失败 HTTP ' + resp.status));
  }
  if (!data.token) throw new Error('代理未返回会话令牌');
  return { token: String(data.token), username: String(data.username || u) };
}

/** 侧栏巡检用的那一次请求：只问状态摘要，4 秒不答复就算连不上。答复原样交回，由调用处判断 */
export function probeSummary(base: string, token: string): Promise<Response> {
  const headers: Record<string, string> = { 'X-Client': 'web-dashboard' };
  if (token) headers['Authorization'] = 'Bearer ' + token;
  return window.fetch((base || '') + '/v1/status?summary=1', { headers, signal: timeoutSignal(4000) });
}

export interface RawRequest {
  /** 不写就是 GET */
  method?: string;
  /** 给了就带 Authorization */
  token?: string;
  /** 请求体（JSON 文字）；给了就带 Content-Type: application/json */
  json?: string;
  timeoutMs: number;
}

/**
 * 不经 api() 的一次请求：连接服务器框的「测试连接」、导入前的探测、分享框重读本机局域网地址。请求头照旧实现：
 * X-Client，给了令牌才带令牌，带请求体时加 Content-Type。不改写站点、不绑定纪元、401 不弹登录框，答复原样交回
 */
export function rawRequest(url: string, o: RawRequest): Promise<Response> {
  const headers: Record<string, string> = o.json !== undefined ? { 'Content-Type': 'application/json', 'X-Client': 'web-dashboard' } : { 'X-Client': 'web-dashboard' };
  if (o.token) headers['Authorization'] = 'Bearer ' + o.token;
  const init: RequestInit = { headers, signal: timeoutSignal(o.timeoutMs) };
  if (o.method) init.method = o.method;
  if (o.json !== undefined) init.body = o.json;
  return window.fetch(url, init);
}

/**
 * 升级包的一块内容（PUT，二进制）。不经 api()：路径原样发出去，不带站点，落在默认站点（签名签的就是这条路径）。
 * 请求头照旧实现：Content-Type、X-Client、调用处给的签名头，给了令牌才带令牌。答复原样交回，401 和报错由调用处处理
 */
export function rawUpload(url: string, body: Uint8Array, o: { token?: string; headers?: Record<string, string> } = {}): Promise<Response> {
  const headers: Record<string, string> = Object.assign({ 'Content-Type': 'application/octet-stream', 'X-Client': 'web-dashboard' }, o.headers || {});
  if (o.token) headers['Authorization'] = 'Bearer ' + o.token;
  return window.fetch(url, { method: 'PUT', headers, body: body as BodyInit });
}

/**
 * 站点作用域的二进制 / 文本上传（如 Excel 密码本、公称直径对照表）：
 * 复用 api() 的 sitePath、Bearer 令牌、epoch 过期守卫与 401 处理，但不序列化 JSON。
 */
export async function apiUpload(path: string, body: Uint8Array, opts: ApiOptions = {}, target: ApiTarget = {}): Promise<ApiData> {
  const h = needHost();
  const explicitBase = target.base !== undefined && target.base !== null;
  let base: string = explicitBase ? normalizeServerBase(target.base) : h.activeBase();
  if (base === h.origin()) base = '';
  const tok = target.token !== undefined && target.token !== null ? target.token : h.tokenFor(base);
  const site = typeof opts.site === 'string' ? opts.site : (base === h.activeBase() ? h.curSite() : '');
  const headers: Record<string, string> = Object.assign({ 'Content-Type': 'application/octet-stream', 'X-Client': 'web-dashboard' }, opts.headers || {});
  if (tok) headers['Authorization'] = 'Bearer ' + tok;

  const bound = target.bind !== undefined ? target.bind : !explicitBase;
  const epoch = h.epoch();
  const stale = () => bound && h.epoch() !== epoch;

  let resp: Response;
  try {
    resp = await window.fetch((base || '') + sitePath(path, site), {
      method: opts.method || 'PUT',
      headers,
      body: body as BodyInit,
      signal: opts.signal
    });
  } catch (e) {
    if (stale()) throw new StaleResponse();
    throw e;
  }
  if (resp.status === 401) {
    if (!opts.silentAuth && base === h.activeBase()) h.onAuthRequired(authFailText(!!tok));
    if (stale()) throw new StaleResponse();
    const err: ApiError = new Error('需要目标服务器访问令牌 (401)');
    err.status = 401;
    err.hadToken = !!tok;
    throw err;
  }
  if (stale()) throw new StaleResponse();
  const text = await resp.text();
  if (stale()) throw new StaleResponse();
  let data: ApiData = {};
  try { data = text ? JSON.parse(text) : {}; } catch (_) { data = { raw: text }; }
  if (!resp.ok) {
    const err: ApiError = new Error(data.message || data.error || ('HTTP ' + resp.status));
    err.status = resp.status;
    err.code = data.error || '';
    err.data = data;
    throw err;
  }
  return data;
}
