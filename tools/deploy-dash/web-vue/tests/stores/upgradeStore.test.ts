// upgradeStore（版本与升级）的用例。旧单测分段 8 里升级弹窗的几条、分段 19（升级只对默认站点）按原名移植，期望值不变；
// 旧单测里打了桩的几样（升级状态和历史的读取）这里是真的，所以数请求的那条把它们也算进去。
// 后面几组是弹窗里的流程（对比、本地程序、仅推送暂存、推送并升级、回滚、按路径对比、整包），查的是发出去的请求和旧页面一样、
// 签名算得对，以及升级密钥只在内存里。假的是服务器（fetch）、确认框和「等一会儿」。
import fs from 'node:fs';
import path from 'node:path';
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { upgradeOffWhy } from '../../src/domain/servers.js';
import { hmacSha256, parseHexKeyBytes, sha256Hex } from '../../src/domain/sha256.js';
import { svcPushUse } from '../../src/domain/upgrade.js';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { CMP_SERVER_KEY } from '../../src/stores/storageKeys';
import { useUiStore } from '../../src/stores/uiStore';
import { releaseHistoryView, useUpgradeStore, type UpgradeFormValues } from '../../src/stores/upgradeStore';

const h = vi.hoisted(() => ({ calls: [] as string[] }));
vi.mock('../../src/services/apiClient', async (orig) => {
  const m = await orig<typeof import('../../src/services/apiClient')>();
  return {
    ...m,
    api: (p: string, o?: Parameters<typeof m.api>[1], t?: Parameters<typeof m.api>[2]) => {
      h.calls.push(p + ' site=' + JSON.stringify(o ? o.site : undefined) + ' @' + ((t && t.base) || '本机'));
      return m.api(p, o, t);
    }
  };
});
vi.mock('../../src/domain/core.js', async (orig) => ({ ...(await orig<Record<string, unknown>>()), sleep: async () => {} }));

type Resp = { status: number; ok: boolean; text: () => Promise<string>; json: () => Promise<unknown> };
const json = (body: unknown, status = 200): Resp => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body), json: async () => body });
const tick = async () => { for (let i = 0; i < 8; i++) await new Promise((r) => setTimeout(r, 0)); };

const OTHER = 'http://10.0.0.9:8600';
const WHY = '升级目前只对默认站点开放。这个站点用的是新建时拷过来的那份程序，暂时不能在这里升级。';
const A = { name: 'PLANT-A', is_default: true, state: 'configured', dir: '', ports: null, version: '1.4.0', services: null };
const B = { name: 'PLANT-B', is_default: false, state: 'configured', dir: 'PLANT-B', ports: null, version: '1.3.0', services: null };
const BLANK = { name: '', is_default: true, state: 'unconfigured', dir: '', ports: null, version: '', services: null };

// 一把 64 位十六进制的升级密钥和它的指纹
const KEY = '3f'.repeat(32);
const KEY_BYTES = parseHexKeyBytes(KEY) as Uint8Array;
const KEY_ID: string = sha256Hex(KEY_BYTES).slice(0, 8);

interface Seen { method: string; path: string; body: unknown; headers: Record<string, string> }
let seen: Seen[] = [];
let route: (method: string, p: string, body: unknown) => unknown = () => ({});

function setup(prepare?: () => void) {
  localStorage.clear();
  sessionStorage.clear();
  localStorage.setItem('aios_agent_token', 't');
  if (prepare) prepare();
  setActivePinia(createPinia());
  const up = useUpgradeStore();
  const form: UpgradeFormValues = { key: '', serverPath: '', incAgent: true, allowStorage: false, overwrite: false, ignoreUnhealthy: false, autoStart: true, forceStop: false };
  up.bindUpgradeForm({ read: () => ({ ...form }), write: (v) => { Object.assign(form, v); } });
  const ui = useUiStore();
  const asked: string[] = [];
  ui.askConfirm = async (o) => { asked.push(typeof o === 'string' ? o : (o && o.title) || ''); return true; };
  const status = useStatusStore();
  status.decide = () => ({ allowed: true, requiresConfirm: true, cancelInitFirst: false });
  return { up, form, ui, asked, fleet: useFleetStore(), status };
}

beforeEach(() => {
  h.calls.length = 0;
  seen = [];
  route = () => ({});
  vi.stubGlobal('fetch', async (url: string, o: RequestInit = {}) => {
    const method = String(o.method || 'GET').toUpperCase();
    const p = url.replace(/^https?:\/\/[^/]+/, '');
    seen.push({ method, path: (url.startsWith('http') ? url.match(/^https?:\/\/[^/]+/)![0] : '') + p, body: o.body, headers: { ...(o.headers as Record<string, string>) } });
    try {
      const r = await route(method, p, o.body);
      return r && typeof r === 'object' && 'ok' in (r as object) && 'status' in (r as object) ? r : json(r);
    } catch (e) {
      const err = e as Error & { status?: number };
      return json({ message: err.message }, err.status || 500);
    }
  });
});
afterEach(() => {
  vi.unstubAllGlobals();
});

/** 写请求（不含读）：方法、路径和 JSON 请求体；二进制请求体写成字节数 */
const writes = () => seen.filter((x) => x.method !== 'GET').map((x) => x.method + ' ' + x.path + (typeof x.body === 'string' ? ' ' + x.body : x.body instanceof Uint8Array ? ' <' + x.body.length + ' 字节>' : ''));
const bytesOf = (s: string) => new TextEncoder().encode(s);

// =====================================================================================================================
// 旧单测分段 8 里升级弹窗的几条
// =====================================================================================================================
describe('升级弹窗：签名、历史、跟着状态重画', () => {
  it('buildSvcPushHeaders 无 release.json 且免密钥时直接放行不索要密钥', async () => {
    const { up, fleet } = setup();
    up.probe.setInventory('', { managed: false, enabled: false, key_id: '' });
    const hdr = await up.probe.signHeaders(new Uint8Array(0), '', fleet.epoch, 'POST', '/v1/services/upgrade');
    expect(Object.keys(hdr).length + '|' + seen.length).toBe('0|0');
  });
  it('buildSvcPushHeaders managed=true 且缺 upgrade.key 时明确提示原因', async () => {
    const { up, fleet } = setup();
    up.probe.setInventory('', { managed: true, enabled: false, key_id: '' });
    let policyErr = '';
    try {
      await up.probe.signHeaders(new Uint8Array(0), '', fleet.epoch, 'POST', '/v1/services/upgrade');
    } catch (e) {
      policyErr = (e as Error).message;
    }
    expect(/require_key = true/.test(policyErr)).toBe(true);
  });
  it('renderReleaseHistoryHtml 展示版本变迁与结果', () => {
    const v = releaseHistoryView([{ outcome: 'ok', started_at: '2026-11-18 08:00:00', from: { version: 'v1' }, to: { version: 'v2' }, message: '换了 3 个文件' }]);
    const histHtml = v.rows.map((r) => [r.when, r.outcome, r.ver, r.message].join(' · ')).join('\n');
    expect(/成功/.test(histHtml) && /v1 → v2/.test(histHtml) && /换了 3 个文件/.test(histHtml)).toBe(true);
  });
  it('syncUpgradeModalRunState 服务起来了重画一次；状态没变、弹窗关着、整包页签都不重画', () => {
    const { up, ui, status } = setup();
    ui.showModal('svc-upgrade-modal');
    up.upgradeModalSvc = 'rs_server';
    status.lastStatus = { services: [{ name: 'rs_server', state: 'stopped', pid: 0, version: '' }] };
    up.renderUpgradeModal();
    const base = up.probe.renders() - 1;
    const poll = (state: string, pid: number, version: string) => {
      status.lastStatus = { services: [{ name: 'rs_server', state, pid, version }] };
      up.syncUpgradeModalRunState();
      return up.probe.renders() - base;
    };
    const seenRedraws = [
      poll('stopped', 0, ''),
      poll('ok', 4242, 'rs-server 0.2'),
      poll('ok', 4242, 'rs-server 0.2'),
      (ui.hideModal('svc-upgrade-modal'), poll('stopped', 0, '')),
      (ui.showModal('svc-upgrade-modal'), up.upgradeModalSvc = 'release', poll('ok', 1, 'x'))
    ];
    expect(seenRedraws.join(',')).toBe('1,2,2,2,2');
  });
  it('状态轮询每收到一份状态就问一次升级弹窗要不要重画', () => {
    const src = fs.readFileSync(path.join(__dirname, '..', '..', 'src', 'stores', 'statusStore.ts'), 'utf8');
    const ingest = src.slice(src.indexOf('function ingestStatus('), src.indexOf('function restartStatusPoll('));
    expect(ingest.includes('useUpgradeStore().syncUpgradeModalRunState();')).toBe(true);
  });
});

// =====================================================================================================================
// 旧单测分段 19：升级只对默认站点（规范 042）
// =====================================================================================================================
describe('升级只对默认站点', () => {
  const src = (f: string) => fs.readFileSync(path.join(__dirname, '..', '..', 'src', f), 'utf8');
  const files = (dir: string): string[] => fs.readdirSync(dir, { withFileTypes: true }).flatMap((e) => (e.isDirectory() ? files(path.join(dir, e.name)) : [path.join(dir, e.name)]));
  /** 源码里一个函数的原文（从 function 那一行到同样缩进的闭括号） */
  const grab = (text: string, name: string): string => {
    const m = new RegExp('^( *)(?:async )?function ' + name + '\\(', 'm').exec(text);
    if (!m) return '';
    const end = text.indexOf('\n' + m[1] + '}', m.index);
    return text.slice(m.index, end + m[1].length + 2);
  };
  /** 源码里所有 api(...) 调用的原文，按括号配对截出来 */
  const apiCalls = (text: string): string[] => {
    const out: string[] = [];
    for (let at = 0; ;) {
      const i = text.indexOf('api(', at);
      if (i < 0) break;
      at = i + 4;
      if (i > 0 && /[\w$.]/.test(text[i - 1])) continue;
      let depth = 0, j = i + 3;
      for (; j < text.length; j++) {
        if (text[j] === '(') depth++;
        else if (text[j] === ')' && --depth === 0) break;
      }
      out.push(text.slice(i, j + 1));
    }
    return out;
  };
  const pinned = (c: string) => /\bsite: ''/.test(c);
  const up = src('stores/upgradeStore.ts');

  it('过期判断 比服务器的地方都同时比切换序号（换站点也要作废）', () => {
    // 换站点时服务器不变：只拿服务器判断「这份答复还作不作数」，会把上一个站点的答复当成这个站点的。下面两处不是这种判断
    const NOT_STALE = ['if (nextBase !== activeBase.value) siteRows.value = null;', 'if (b !== fleet.activeBase) options.push('];
    const all = files(path.join(__dirname, '..', '..', 'src')).filter((f) => /\.(ts|vue|js)$/.test(f));
    const loose: string[] = [];
    for (const f of all) {
      fs.readFileSync(f, 'utf8').split('\n').forEach((line, i) => {
        if (!/!==\s*(?:fleet\.)?activeBase(?:\.value)?\b/.test(line) || /epoch/i.test(line)) return;
        if (!NOT_STALE.some((s) => line.includes(s))) loose.push(path.basename(f) + ':' + (i + 1));
      });
    }
    expect(all.length > 10 ? loose.join(' ') : '源码没读全').toBe('');
  });
  it('升级这一组 写着路径的请求一共 7 处，都指明默认站点', () => {
    const upCalls = apiCalls(up).filter((c) => /^api\(\s*['"`]\/v1\/(?:upgrade|services)\//.test(c));
    expect(upCalls.length + '|' + upCalls.filter((c) => !pinned(c)).length).toBe('7|0');
  });
  it('升级这一组 提交和跟踪升级任务的请求一共 6 处，都指明默认站点', () => {
    const jobCalls = apiCalls(up).filter((c) => /^api\(\s*['"`]\/v1\/jobs/.test(c));
    expect(jobCalls.length + '|' + jobCalls.filter((c) => !pinned(c)).length).toBe('6|0');
  });
  it('升级这一组 带签名的请求（postSvcSigned）指明默认站点', () => {
    expect(apiCalls(grab(up, 'postSvcSigned')).map(pinned).join()).toBe('true');
  });
  it('升级这一组 不经过 api() 的两个上传函数不改写路径', () => {
    const bodies = [grab(up, 'uploadChunkRaw'), grab(up, 'uploadReleaseBlob')];
    expect(bodies.every((s) => s.includes('rawUpload(')) + '|' + bodies.some((s) => s.includes('sitePath('))).toBe('true|false');
  });

  it('升级只对默认站点 看着默认站点（只有一个站点、老代理也是）：没有原因，什么都不拦', () => {
    const { fleet } = setup();
    expect(upgradeOffWhy(fleet.curSite)).toBe('');
  });
  it('升级只对默认站点 看着别的站点：给一句原因', () => {
    const { fleet } = setup();
    fleet.curSite = 'PLANT-B';
    expect(upgradeOffWhy(fleet.curSite)).toBe(WHY);
  });

  it('升级弹窗的说明 没有站点清单（老代理）、只有一个站点：不写，不占位置', () => {
    const { up, fleet } = setup();
    const note = (rows: unknown[] | null) => { fleet.siteRows = rows as typeof fleet.siteRows; return up.siteNote + '~' + !up.siteNote; };
    expect([note(null), note([A])].join(' / ')).toBe('~true / ~true');
  });
  it('升级弹窗的说明 两个以上站点：写明换的是默认站点的程序，别的站点不跟着变', () => {
    const { up, fleet } = setup();
    fleet.siteRows = [A, B] as typeof fleet.siteRows;
    expect(up.siteNote + '~' + !up.siteNote).toBe('升级换的是默认站点「PLANT-A」的程序。这台服务器上别的站点各有一份自己的程序，不跟着变。~false');
  });
  it('升级弹窗的说明 默认站点还没配置（没有名字）：不写名字', () => {
    const { up, fleet } = setup();
    fleet.siteRows = [BLANK, B] as typeof fleet.siteRows;
    expect(up.siteNote + '~' + !up.siteNote).toBe('升级换的是默认站点的程序。这台服务器上别的站点各有一份自己的程序，不跟着变。~false');
  });
  it('升级弹窗的说明 又只剩一个站点：收掉', () => {
    const { up, fleet } = setup();
    fleet.siteRows = [A, B] as typeof fleet.siteRows;
    const before = !!up.siteNote;
    fleet.siteRows = [A] as typeof fleet.siteRows;
    expect(before + '|' + up.siteNote + '~' + !up.siteNote).toBe('true|~true');
  });

  it('读版本信息 看着别的站点：不发请求，也不报错', async () => {
    const { up, fleet, ui } = setup();
    fleet.siteRows = [A, B] as typeof fleet.siteRows;
    fleet.curSite = 'PLANT-B';
    await up.loadServiceVersions(false);
    expect(h.calls.length + '|' + ui.toasts.length).toBe('0|0');
  });
  it('读版本信息 看着默认站点：照常读，请求指明默认站点', async () => {
    const { up, fleet } = setup();
    fleet.siteRows = [A, B] as typeof fleet.siteRows;
    route = () => ({ services: [{ service: 'backend', installed: { version: '0.1.46' } }] });
    await up.loadServiceVersions(false);
    expect(h.calls.join(', ') + ' → ' + Object.keys(up.svcVersions).join()).toBe('/v1/services/versions site="" @本机 → backend');
  });
  it('读对比服务器的版本 看着别的站点：不发请求，原来的对比结果收掉', async () => {
    const { up, fleet } = setup(() => localStorage.setItem(CMP_SERVER_KEY, OTHER));
    fleet.saveServerEntry(OTHER, 'x');
    fleet.siteRows = [A, B] as typeof fleet.siteRows;
    fleet.curSite = 'PLANT-B';
    up.peerCompare = { base: OTHER, host: '10.0.0.9:8600', role: 'target', loading: false, err: '', services: { backend: {} }, runServices: {} };
    await up.loadPeerServerVersions(true);
    expect(h.calls.length + '|' + up.peerCompare.base + '|' + Object.keys(up.peerCompare.services).length).toBe('0|null|0');
  });
  it('读对比服务器的版本 看着默认站点：问的是对方的默认站点', async () => {
    const { up, fleet } = setup(() => localStorage.setItem(CMP_SERVER_KEY, OTHER));
    fleet.saveServerEntry(OTHER, 'x');
    fleet.siteRows = [A, B] as typeof fleet.siteRows;
    route = (_m, p) => (p.startsWith('/v1/status') ? { services: [{ name: 'backend', state: 'ok' }] } : { services: [{ service: 'backend', installed: { version: '0.1.47' } }] });
    await up.loadPeerServerVersions(true);
    expect(h.calls.join(', ') + ' → ' + up.peerCompare.base + '|' + Object.keys(up.peerCompare.services).join())
      .toBe('/v1/services/versions site="" @' + OTHER + ', /v1/status?summary=1 site="" @' + OTHER + ' → ' + OTHER + '|backend');
  });
  it('打开升级弹窗 看着别的站点：只说原因，不开窗，什么都不读', async () => {
    const { up, fleet, ui } = setup(() => localStorage.setItem(CMP_SERVER_KEY, OTHER));
    fleet.saveServerEntry(OTHER, 'x');
    fleet.siteRows = [A, B] as typeof fleet.siteRows;
    fleet.curSite = 'PLANT-B';
    up.openUpgradeModal('frontend');
    await tick();
    expect([ui.toasts.map((t) => t.kind + '|' + t.text).join(), up.probe.renders(), h.calls.length, up.upgradeModalSvc, ui.isModalOpen('svc-upgrade-modal')].join(' / '))
      .toBe('info|' + WHY + ' / 0 / 0 / backend / false');
  });
  it('打开升级弹窗 看着默认站点：照常打开，读的都是默认站点', async () => {
    const { up, fleet, ui } = setup(() => localStorage.setItem(CMP_SERVER_KEY, OTHER));
    fleet.saveServerEntry(OTHER, 'x');
    fleet.siteRows = [A, B] as typeof fleet.siteRows;
    up.openUpgradeModal('frontend');
    await tick();
    // 旧单测里升级状态和历史的读取是桩，只数到 3 个；这里它们也发出去了，一共 5 个
    expect([ui.toasts.length, ui.isModalOpen('svc-upgrade-modal'), up.upgradeModalSvc, h.calls.every((c) => c.includes(' site="" ')), h.calls.length].join(' / '))
      .toBe('0 / true / frontend / true / 5');
  });
});

// =====================================================================================================================
// 弹窗里的流程：请求和签名
// =====================================================================================================================
describe('版本与升级：发出去的请求和旧页面一样', () => {
  const SHA0 = 'aa'.repeat(32);
  const FILE_BYTES = new Uint8Array([77, 90, 144, 0, 3, 0, 0, 0]);
  const FILE_SHA: string = sha256Hex(FILE_BYTES);
  const runSvc = { name: 'rs_server', title: 'rs-server', state: 'ok', pid: 4242, version: 'rs-server 0.2.0' };
  const inst = (sha: string) => ({ exists: true, version: '0.2.0', sha256: sha, bytes: 300, path: 'D:\\stack\\bin\\rs-server.exe' });
  const entry = (o: Record<string, unknown>) => ({ service: 'rs_server', title: 'rs-server', installed: inst(SHA0), backup: { exists: false }, staged: null, ...o });
  let versions: unknown[];
  let nonce = 0;
  let inventory: Record<string, unknown>;
  let jobSeen = 0;

  /** 一台要密钥的服务器；上传、升级、回滚都照代理的答复写 */
  function server(method: string, p: string, body: unknown): unknown {
    if (p === '/v1/upgrade/inventory?files=0') return inventory;
    if (p === '/v1/upgrade/history?limit=10') return { items: [] };
    if (p === '/v1/services/versions') return { services: versions };
    if (p === '/v1/upgrade/nonce') return { nonce: 'N' + ++nonce };
    if (p.startsWith('/v1/services/upload?')) {
      versions = [entry({ staged: { exists: true, version: '0.2.1', sha256: FILE_SHA, bytes: FILE_BYTES.length, path: 'rs-server.exe' } })];
      return { entry: versions[0] };
    }
    if (p === '/v1/jobs?limit=1') return { jobs: [{ id: 5 }] };
    if (p === '/v1/jobs?limit=5') return { jobs: [{ id: 6, note: JSON.parse(String(seen.filter((x) => x.method === 'POST' && x.path.startsWith('/v1/services/')).pop()!.body)).service ? (seen.some((x) => x.path === '/v1/services/rollback') ? 'svc_rollback' : 'svc_upgrade') : '' }] };
    if (p.startsWith('/v1/jobs/6/output')) {
      jobSeen++;
      return { lines: [{ t: '20:13:38.547', text: '[升级 rs-server] 2/4 备份当前版本...' }], next: 1, more: false };
    }
    if (p === '/v1/services/upgrade' && method === 'POST') {
      versions = [entry({ installed: inst(FILE_SHA), backup: { exists: true, saved_at: '2026-11-25 10:00:00' } })];
      return { entry: versions[0], logs: ['[升级 rs-server] 1/4 停止服务...', '[升级 rs-server] 2/4 备份当前版本...', '[升级 rs-server] 3/4 替换...'] };
    }
    if (p === '/v1/services/rollback' && method === 'POST') {
      versions = [entry({})];
      return { entry: versions[0], logs: [] };
    }
    if (p === '/v1/services/stage-clear') return {};
    if (p === '/v1/services/compare-path') {
      const b = JSON.parse(String(body));
      return { services: [{ service: b.service, title: 'rs-server', installed: inst(SHA0), candidate: { exists: true, version: '0.2.2', sha256: 'cc'.repeat(32), bytes: 320, path: b.path } }] };
    }
    if (p === '/v1/refresh') return {};
    return {};
  }

  function opened(inv: Record<string, unknown>) {
    versions = [entry({})];
    nonce = 0;
    jobSeen = 0;
    inventory = inv;
    route = server;
    const s = setup();
    s.status.lastStatus = { services: [runSvc] };
    s.up.openUpgradeModal('rs_server');
    return s;
  }
  const keyed = { managed: true, enabled: true, key_id: KEY_ID };
  const sigOk = (x: Seen, use: string, bodyBytes: Uint8Array) =>
    x.headers['X-Upgrade-Key-Id'] === KEY_ID && x.headers['X-Upgrade-Signature'] === hmacSha256(KEY_BYTES, `aios-upgrade-v1\n${use}\n${x.headers['X-Upgrade-Nonce']}\n${sha256Hex(bodyBytes)}`);
  const file = () => new File([FILE_BYTES as BlobPart], 'rs-server.exe');

  it('密钥：服务端设了密钥时说出指纹；填对了说就绪，填错了说指纹不一致', async () => {
    const { up, form } = opened(keyed);
    await tick();
    const before = up.view.keyCls + '|' + up.view.keyText;
    form.key = KEY;
    up.onUpgradeKeyInput();
    const good = up.view.keyCls + '|' + up.view.keyText;
    form.key = '00'.repeat(32);
    up.onUpgradeKeyInput();
    expect([before, good, up.view.keyCls].join(' # '))
      .toBe(`field-msg|服务端已设密钥（指纹 ${KEY_ID}），要推送需填入 64 位十六进制密钥（仅存当前内存）。 # field-msg ok|✓ 升级密钥已就绪（指纹 ${KEY_ID}，与服务端一致，仅保存在当前内存） # field-msg err`);
  });

  it('选本地程序：算出 sha256，和线上不同就标出来；「仅推送暂存」和「推送并立即升级」这才能点', async () => {
    const { up } = opened(keyed);
    await tick();
    const before = [up.view.stageDisabled, up.view.applyDisabled].join(',');
    await up.onPickSingleUpgradeFile([file()]);
    const v = up.view;
    expect([before, v.newTag, v.newSha.text, v.newSha.tone, v.newPath, v.stageDisabled, v.applyDisabled, v.pickNote].join(' | '))
      .toBe(`true,true | 待推送 (本地已选) | ${FILE_SHA} | is-warn | rs-server.exe | false | false | 已选择本地文件: rs-server.exe (8 B)`);
  });

  it('仅推送暂存：先领 nonce，再把文件 PUT 上去；签名签的是不带站点的路径和这一块的 sha256；做完读回服务器上的暂存', async () => {
    const { up, form } = opened(keyed);
    await tick();
    form.key = KEY;
    up.onUpgradeKeyInput();
    await up.onPickSingleUpgradeFile([file()]);
    seen = [];
    await up.pushSelectedToStage();
    const put = seen.find((x) => x.method === 'PUT')!;
    const url = put.path;
    expect([writes().join(' ; '), sigOk(put, svcPushUse('PUT', url), FILE_BYTES), put.headers['Content-Type'], up.svcVersions.rs_server.staged.sha256 === FILE_SHA, up.view.progressText].join(' | '))
      .toBe(`POST /v1/upgrade/nonce {} ; PUT /v1/services/upload?service=rs_server&rel_path=rs-server.exe&offset=0&total=8&reset=1&finalize=1&sha256=${FILE_SHA} <8 字节> | true | application/octet-stream | true | 正在推送 rs-server.exe (8 B / 8 B)`);
  });

  it('推送并升级（已经暂存）：确认以后领 nonce、POST /v1/services/upgrade，跟着任务输出贴日志，最后让代理刷新、重读版本', async () => {
    const { up, form, asked } = opened(keyed);
    await tick();
    form.key = KEY;
    up.onUpgradeKeyInput();
    await up.onPickSingleUpgradeFile([file()]);
    await up.pushSelectedToStage();
    seen = [];
    await up.pushAndUpgradeSelected();
    const post = seen.find((x) => x.path === '/v1/services/upgrade')!;
    expect([asked.pop(), writes().join(' ; '), sigOk(post, svcPushUse('POST', '/v1/services/upgrade'), bytesOf(String(post.body))), jobSeen > 0,
      /\[20:13:38\] \[升级 rs-server\] 2\/4 备份当前版本\.\.\./.test(up.view.logs), up.view.progressText, up.view.rbHidden, up.svcVersions.rs_server.installed.sha256 === FILE_SHA].join(' | '))
      .toBe('推送并升级 rs-server？ | POST /v1/upgrade/nonce {} ; POST /v1/services/upgrade {"service":"rs_server","force":false,"auto_start":true} ; POST /v1/refresh {} | true | true | true | rs-server 升级完成 | false | true');
  });

  it('回滚：确认以后领 nonce、POST /v1/services/rollback（勾选框照页面上的读），再让代理刷新', async () => {
    const { up, form, asked } = opened(keyed);
    await tick();
    form.key = KEY;
    up.onUpgradeKeyInput();
    form.forceStop = true;
    seen = [];
    await up.rollbackServiceVersion();
    expect([asked.pop(), writes().join(' ; '), up.view.progressText].join(' | '))
      .toBe('回滚 rs-server？ | POST /v1/upgrade/nonce {} ; POST /v1/services/rollback {"service":"rs_server","force":true,"auto_start":true} ; POST /v1/refresh {} | rs-server 回滚完成');
  });

  it('免密钥的服务器：清除暂存不领 nonce、不带签名头', async () => {
    const { up } = opened({ managed: false, enabled: false, key_id: '' });
    await tick();
    seen = [];
    await up.clearServiceStage();
    const post = seen.find((x) => x.method === 'POST')!;
    expect(writes().join(' ; ') + ' | ' + Object.keys(post.headers).filter((k) => k.startsWith('X-Upgrade')).length + ' | ' + /\[清理\] 已清空 rs-server 暂存/.test(up.view.logs))
      .toBe('POST /v1/services/stage-clear {"service":"rs_server"} | 0 | true');
  });

  it('按路径对比：带签名 POST /v1/services/compare-path，候选版本只当成对比结果，不算暂存', async () => {
    const { up, form } = opened(keyed);
    await tick();
    form.key = KEY;
    up.onUpgradeKeyInput();
    form.serverPath = '  D:\\rel\\bin\\rs-server.exe ';
    seen = [];
    await up.compareServerPath(false);
    const v = up.view;
    expect([writes().join(' ; '), v.newTag, v.newVer.text, !!up.svcCompareMap.rs_server, v.applyDisabled].join(' | '))
      .toBe('POST /v1/upgrade/nonce {} ; POST /v1/services/compare-path {"service":"rs_server","path":"D:\\\\rel\\\\bin\\\\rs-server.exe","stage":false} | 路径对比 (未暂存) | 0.2.2 | true | true');
  });

  it('没填密钥就推送：不发写请求，说要填密钥，焦点放到密钥框', async () => {
    const { up, ui } = opened(keyed);
    await tick();
    await up.onPickSingleUpgradeFile([file()]);
    const focus = up.view.keyFocusSeq;
    seen = [];
    await up.pushSelectedToStage();
    expect([writes().length, ui.toasts.map((t) => t.text).pop(), up.view.keyFocusSeq > focus].join(' | '))
      .toBe('0 | 推送暂存失败: 这台要求升级密钥：请填入 64 位十六进制密钥 | true');
  });

  it('升级密钥只在内存里：浏览器存储、请求地址、请求体、日志和提示里都找不到它', async () => {
    const { up, form, ui } = opened(keyed);
    await tick();
    form.key = KEY;
    up.onUpgradeKeyInput();
    await up.onPickSingleUpgradeFile([file()]);
    await up.pushSelectedToStage();
    await up.pushAndUpgradeSelected();
    await up.rollbackServiceVersion();
    const stores = [localStorage, sessionStorage].flatMap((st) => Array.from({ length: st.length }, (_, i) => String(st.key(i)) + '=' + String(st.getItem(String(st.key(i))))));
    const sent = seen.map((x) => x.path + ' ' + (typeof x.body === 'string' ? x.body : '') + ' ' + JSON.stringify(x.headers));
    const shown = [up.view.logs, up.view.keyText, ...ui.toasts.map((t) => t.text), JSON.stringify(up.$state)];
    expect([up.probe.hasKey(''), stores.some((x) => x.includes(KEY)), sent.some((x) => x.includes(KEY)), shown.some((x) => x.includes(KEY)), seen.filter((x) => x.headers['X-Upgrade-Signature']).length].join(' | '))
      .toBe('true | false | false | false | 3');
  });

  it('移除服务器：它的升级密钥、升级状态和历史一起丢掉；编辑服务器改了地址：密钥跟着挪过去', async () => {
    const MOVED = 'http://10.0.0.19:8600';
    route = server;
    inventory = keyed;
    const { up, form, fleet } = setup();
    fleet.onServerRemoved({ forget: up.forgetServer });
    fleet.saveServerEntry(OTHER, 'x');
    fleet.switchTarget(OTHER);
    form.key = KEY;
    up.onUpgradeKeyInput();
    await up.loadUpgradeInventory();
    await up.loadUpgradeHistory();
    const had = [up.probe.hasKey(OTHER), !!up.probe.inventory(OTHER), !!up.probe.history(OTHER)].join(',');
    up.moveUpgradeKey(OTHER, MOVED);
    const moved = [up.probe.hasKey(OTHER), up.probe.hasKey(MOVED)].join(',');
    fleet.saveServerEntry(MOVED, 'x');
    up.forgetServer(OTHER);
    await fleet.removeSavedServer(MOVED);
    expect([had, moved, up.probe.hasKey(MOVED), !!up.probe.inventory(OTHER), !!up.probe.history(OTHER)].join(' | ')).toBe('true,true,true | false,true | false | false | false');
  });

  it('切换服务器：版本、对比和选好的整包都丢掉，摘要行清空', () => {
    const { up } = setup();
    up.svcVersions = { backend: { installed: {} } };
    up.cmpSummary = '已识别 2 个服务：都和线上一致';
    up.resetForTarget();
    expect([Object.keys(up.svcVersions).length, up.cmpSummary, up.probe.release()].join('|')).toBe('0||');
  });

  it('和另一台对比：对方是待升级的那台时，横幅写结论、给「切过去」；切过去以后对比改成和本机比', async () => {
    route = (_m, p) => (p.startsWith('/v1/status') ? { services: [{ name: 'rs_server', state: 'ok', pid: 7, version: 'rs-server 0.2.5' }] }
      : p === '/v1/services/versions' ? { services: [{ service: 'rs_server', installed: { exists: true, version: '0.2.5', sha256: 'bb'.repeat(32), bytes: 310, path: 'E:\\bin\\rs-server.exe' } }] }
        : p === '/v1/upgrade/inventory?files=0' ? keyed : {});
    const { up, fleet, ui, status } = setup(() => localStorage.setItem(CMP_SERVER_KEY, OTHER));
    fleet.saveServerEntry(OTHER, 'x');
    status.lastStatus = { services: [runSvc] };
    up.openUpgradeModal('rs_server');
    await tick();
    const b = up.view.banner;
    const card = [up.view.newTitle, up.view.newTag, up.view.newPath].join(' / ');
    up.switchToPeerServerUpgrade();
    expect([b.rich, b.switchHost, card, fleet.activeBase, up.cmpServerPref, localStorage.getItem(CMP_SERVER_KEY), up.upgradeModalSvc, ui.toasts.map((t) => t.text).pop()].join(' | '))
      .toBe(`true | 10.0.0.9:8600 | 待升级服务器 (10.0.0.9:8600) 当前版本 / 对端运行中 PID 7 / 10.0.0.9:8600: E:\\bin\\rs-server.exe | ${OTHER} | __local__ | __local__ | rs_server | 已切换到待升级服务器 10.0.0.9:8600（自动对比本机版本）`);
  });

  it('整包：选发布目录读 release.json；整包升级开会话、交清单、传缺的内容、提交任务并等它做完', async () => {
    const exe = FILE_BYTES;
    const rj = JSON.stringify({ name: 'plant-stack', version: '0.5.0', channel: 'stable', created_at: '2026-11-25', files: [{ path: 'bin/rs-server.exe', sha256: FILE_SHA, bytes: exe.length }], components: [] });
    const rjSha: string = sha256Hex(bytesOf(rj));
    const inRel = (bytes: Uint8Array | string, rel: string) => {
      const f = new File([bytes as BlobPart], rel.split('/').pop()!);
      Object.defineProperty(f, 'webkitRelativePath', { value: rel });
      return f;
    };
    const relInv = { managed: true, enabled: true, key_id: KEY_ID, release: { version: '0.4.0', name: 'plant-stack' }, agent_exe: { kind: 'headless', version: '1.0.0' }, can_rollback: true };
    const { up, form, asked } = opened(relInv);
    await tick();
    form.key = KEY;
    up.onUpgradeKeyInput();
    up.switchUpgradeSvc('release');
    await up.onPickReleaseDir([inRel(rj, 'rel-0.5.0/release.json'), inRel(exe, 'rel-0.5.0/bin/rs-server.exe')]);
    const card = [up.view.newVer.text, up.view.newPath, up.view.banner.text, up.view.applyDisabled, up.view.rbHidden].join(' / ');
    route = (m, p, body) => {
      if (p === '/v1/upgrade/sessions') return { session: 'S1' };
      if (p === '/v1/upgrade/sessions/S1/manifest') return { missing: [{ sha256: FILE_SHA, bytes: exe.length }, { sha256: rjSha, bytes: bytesOf(rj).length }], missing_bytes: exe.length + bytesOf(rj).length };
      if (p === '/v1/jobs' && m === 'POST') return { job_id: 77 };
      if (p === '/v1/jobs/77') return { job: { id: 77, state: 'done', exit_code: 0, message: '整包升级完成：0.4.0 → 0.5.0' } };
      return server(m, p, body);
    };
    seen = [];
    await up.pushAndUpgradeSelected();
    const manifest = seen.find((x) => x.path === '/v1/upgrade/sessions/S1/manifest')!;
    const job = seen.find((x) => x.path === '/v1/jobs' && x.method === 'POST')!;
    const blobs = seen.filter((x) => x.path.includes('/blobs/'));
    expect([card, asked.pop(), writes().map((w) => w.replace(/ \{.*$/, ' {…}')).join(' ; '),
      sigOk(manifest, 'manifest:S1', bytesOf(String(manifest.body))), sigOk(job, 'job', bytesOf(String(job.body))), blobs.every((x) => !x.headers['X-Upgrade-Signature']),
      JSON.parse(String(job.body)).args.upgrade.session, up.view.progressText, up.probe.release()].join(' | '))
      .toBe(`0.5.0 (stable) / rel-0.5.0 (1 个文件) / 准备从 0.4.0 升级到 0.5.0 / false / false | 整包升级到 0.5.0？ | `
        + `POST /v1/upgrade/sessions {…} ; POST /v1/upgrade/nonce {…} ; PUT /v1/upgrade/sessions/S1/manifest {…} ; PUT /v1/upgrade/sessions/S1/blobs/${FILE_SHA}?offset=0 <8 字节> ; `
        + `PUT /v1/upgrade/sessions/S1/blobs/${rjSha}?offset=0 <${bytesOf(rj).length} 字节> ; POST /v1/upgrade/nonce {…} ; POST /v1/jobs {…} ; POST /v1/refresh {…} | true | true | true | S1 | 整包升级完成 | `);
  });

  // 下面几条走的路，旧单测和走查都没有走到过：整包回滚、整包的失败分支、前端目录的多文件分块推送
  const rbInv = { managed: true, enabled: true, key_id: KEY_ID, release: { version: '0.5.0', name: 'plant-stack' }, agent_exe: { kind: 'headless', version: '1.0.0' }, can_rollback: true };
  const relDir = () => {
    const rj = JSON.stringify({ name: 'plant-stack', version: '0.6.0', channel: 'stable', created_at: '2026-11-26', files: [{ path: 'bin/rs-server.exe', sha256: FILE_SHA, bytes: FILE_BYTES.length }], components: [] });
    const inRel = (bytes: Uint8Array | string, rel: string) => {
      const f = new File([bytes as BlobPart], rel.split('/').pop()!);
      Object.defineProperty(f, 'webkitRelativePath', { value: rel });
      return f;
    };
    return { rjSha: sha256Hex(bytesOf(rj)), rjBytes: bytesOf(rj).length, files: [inRel(rj, 'rel-0.6.0/release.json'), inRel(FILE_BYTES, 'rel-0.6.0/bin/rs-server.exe')] };
  };
  const toastsOf = (ui: ReturnType<typeof useUiStore>) => ui.toasts.map((t) => t.kind + ':' + t.text).join(',');

  it('整包回滚：确认以后领 nonce、提交带签名的回滚任务，等任务做完，再让代理刷新、重读升级状态和版本', async () => {
    const { up, form, asked, ui } = opened(rbInv);
    await tick();
    form.key = KEY;
    up.onUpgradeKeyInput();
    up.switchUpgradeSvc('release');
    let polls = 0;
    route = (m, p, body) => {
      if (p === '/v1/jobs' && m === 'POST') return { job_id: 88 };
      if (p === '/v1/jobs/88') return ++polls < 3 ? { job: { id: 88, state: 'running' } } : { job: { id: 88, state: 'done', exit_code: 0, message: '整包回滚完成：0.5.0 → 0.4.0' } };
      return server(m, p, body);
    };
    seen = [];
    await up.rollbackServiceVersion();
    const job = seen.find((x) => x.path === '/v1/jobs' && x.method === 'POST')!;
    const reread = seen.slice(seen.indexOf(job) + 1).filter((x) => x.method === 'GET' && !x.path.startsWith('/v1/jobs/')).map((x) => x.path);
    expect([asked.pop(), writes().join(' ; '), sigOk(job, 'job', bytesOf(String(job.body))), polls, reread.join(','), up.view.progressText,
      /✓ 整包回滚完成：0\.5\.0 → 0\.4\.0/.test(up.view.logs), toastsOf(ui), up.upgradeBusy].join(' | '))
      .toBe('回滚最近一次整包升级？ | POST /v1/upgrade/nonce {} ; POST /v1/jobs {"kind":"rollback","args":{"upgrade":{}},"confirm":true,"note":"web-release-rollback"} ; POST /v1/refresh {} | '
        + 'true | 3 | /v1/upgrade/inventory?files=0,/v1/upgrade/history?limit=10,/v1/services/versions | 整包回滚完成 | true | ok:整包回滚完成 | false');
  });

  it('整包任务没做成（退出码非 0）：现在不报任务自己的原因，要问到 10 分钟期满才报「等待整包升级任务超时」（旧页面一样，legacy-changes.md L13）', async () => {
    vi.useFakeTimers({ toFake: ['Date'] });
    try {
      const { up, form, ui } = opened(rbInv);
      await tick();
      form.key = KEY;
      up.onUpgradeKeyInput();
      up.switchUpgradeSvc('release');
      let polls = 0;
      route = (m, p, body) => {
        if (p === '/v1/jobs' && m === 'POST') return { job_id: 88 };
        if (p === '/v1/jobs/88') {
          polls++;
          // 每问一次，钟走一分零一秒
          vi.setSystemTime(Date.now() + 61000);
          return { job: { id: 88, state: 'done', exit_code: 1, message: '回滚没做成：找不到上一次整包升级的日志' } };
        }
        return server(m, p, body);
      };
      await up.rollbackServiceVersion();
      expect([polls, toastsOf(ui), /找不到上一次整包升级的日志/.test(up.view.logs), up.view.progressText, up.upgradeBusy].join(' | '))
        .toBe('10 | bad:整包回滚失败: 等待整包升级任务超时 | false | 整包回滚失败，详见下方日志 | false');
    } finally {
      vi.useRealTimers();
    }
  });

  it('整包升级：传分片时服务器报错就停在这一步：不再传后面的、不提交升级任务，日志和提示写出原因，按钮放开', async () => {
    const rel = relDir();
    const { up, form, ui } = opened(rbInv);
    await tick();
    form.key = KEY;
    up.onUpgradeKeyInput();
    up.switchUpgradeSvc('release');
    await up.onPickReleaseDir(rel.files);
    route = (m, p, body) => {
      if (p === '/v1/upgrade/sessions') return { session: 'S2' };
      if (p === '/v1/upgrade/sessions/S2/manifest') return { missing: [{ sha256: FILE_SHA, bytes: FILE_BYTES.length }, { sha256: rel.rjSha, bytes: rel.rjBytes }], missing_bytes: FILE_BYTES.length + rel.rjBytes };
      if (p.startsWith('/v1/upgrade/sessions/S2/blobs/')) return json({ message: '磁盘空间不足' }, 507);
      return server(m, p, body);
    };
    seen = [];
    await up.pushAndUpgradeSelected();
    expect([writes().map((w) => w.replace(/ \{.*$/, ' {…}')).join(' ; '), /\[整包升级失败\] 磁盘空间不足/.test(up.view.logs), up.view.progressText, toastsOf(ui), up.upgradeBusy].join(' | '))
      .toBe(`POST /v1/upgrade/sessions {…} ; POST /v1/upgrade/nonce {…} ; PUT /v1/upgrade/sessions/S2/manifest {…} ; PUT /v1/upgrade/sessions/S2/blobs/${FILE_SHA}?offset=0 <8 字节> | `
        + 'true | 整包升级失败，详见下方日志 | bad:整包升级失败: 磁盘空间不足 | false');
  });

  it('整包升级：传分片的中途换了服务器，后面的分片不再传、不提交任务，也不报错', async () => {
    const rel = relDir();
    const { up, form, ui, fleet } = opened(rbInv);
    await tick();
    form.key = KEY;
    up.onUpgradeKeyInput();
    up.switchUpgradeSvc('release');
    await up.onPickReleaseDir(rel.files);
    route = (m, p, body) => {
      if (p === '/v1/upgrade/sessions') return { session: 'S3' };
      if (p === '/v1/upgrade/sessions/S3/manifest') return { missing: [{ sha256: FILE_SHA, bytes: FILE_BYTES.length }, { sha256: rel.rjSha, bytes: rel.rjBytes }], missing_bytes: FILE_BYTES.length + rel.rjBytes };
      if (p.startsWith('/v1/upgrade/sessions/S3/blobs/')) {
        fleet.switchTarget(OTHER);
        return {};
      }
      return server(m, p, body);
    };
    seen = [];
    await up.pushAndUpgradeSelected();
    expect([writes().map((w) => w.replace(/ \{.*$/, ' {…}')).join(' ; '), toastsOf(ui), /失败/.test(up.view.logs), up.upgradeBusy].join(' | '))
      .toBe(`POST /v1/upgrade/sessions {…} ; POST /v1/upgrade/nonce {…} ; PUT /v1/upgrade/sessions/S3/manifest {…} ; PUT /v1/upgrade/sessions/S3/blobs/${FILE_SHA}?offset=0 <8 字节> |  | false | false`);
  });

  it('前端目录：跳过点开头和 .bak 的文件；逐个文件分块推到暂存区，只有第一块带 reset=1、只有最后一块带 finalize=1，每一块各领 nonce、各自签名', async () => {
    const big = new Uint8Array(2 * 1024 * 1024 + 3).fill(65);
    const ver = JSON.stringify({ version: '0.3.0', commit: '0123456789abcdef', buildDate: '2026-11-25' });
    const inDir = (bytes: Uint8Array | string, rel: string) => {
      const f = new File([bytes as BlobPart], rel.split('/').pop()!);
      Object.defineProperty(f, 'webkitRelativePath', { value: rel });
      return f;
    };
    const { up, form } = opened(keyed);
    await tick();
    form.key = KEY;
    up.onUpgradeKeyInput();
    await up.onPickFrontendDir([
      inDir('<!doctype html>', 'dist/www/index.html'),
      inDir(big, 'dist/www/assets/app.js'),
      inDir('x', 'dist/www/.DS_Store'),
      inDir('old', 'dist/www/index.html.bak'),
      inDir(ver, 'dist/www/version.json'),
      inDir('', 'dist/www/empty.txt')
    ]);
    const picked = [up.upgradeModalSvc, up.view.newVer.text, up.view.newPath].join(' / ');
    // 最后一块（finalize=1）到了，服务器上才有这份暂存
    let staged = false;
    const fe = () => ({ service: 'frontend', title: '前端', installed: inst(SHA0), backup: { exists: false }, staged: staged ? { exists: true, version: '0.3.0' } : null });
    route = (m, p, body) => {
      if (p.startsWith('/v1/services/upload?')) {
        if (p.includes('&finalize=1')) staged = true;
        return { entry: fe() };
      }
      if (p === '/v1/services/versions') return { services: [entry({}), fe()] };
      return server(m, p, body);
    };
    seen = [];
    await up.pushSelectedToStage();
    const puts = seen.filter((x) => x.method === 'PUT');
    const q = (rel: string, off: number, total: number, rst: number, fin: number) =>
      `POST /v1/upgrade/nonce {} ; PUT /v1/services/upload?service=frontend&rel_path=${encodeURIComponent(rel)}&offset=${off}&total=${total}&reset=${rst}&finalize=${fin}`;
    expect([picked, writes().join(' ; '), puts.every((x) => sigOk(x, svcPushUse('PUT', x.path), x.body as Uint8Array)), up.svcVersions.frontend.staged.version, !!up.localComparisons.frontend].join(' | '))
      .toBe(['frontend / 0.3.0 / www/ (4 files)', [
        q('index.html', 0, 15, 1, 0) + ' <15 字节>',
        q('assets/app.js', 0, big.length, 0, 0) + ' <2097152 字节>',
        q('assets/app.js', 2097152, big.length, 0, 0) + ' <3 字节>',
        q('version.json', 0, bytesOf(ver).length, 0, 0) + ` <${bytesOf(ver).length} 字节>`,
        q('empty.txt', 0, 0, 0, 1) + ' <0 字节>'
      ].join(' ; '), 'true', '0.3.0', 'false'].join(' | '));
  });
});
