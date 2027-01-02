// 创建站点向导的组件用例：弹窗的角色和标题、Esc 关闭和焦点归还（验收标准 SC-9），输入框的值以页面上的为准（契约 C10），
// 闸门关着时主按钮置灰（用 aria-disabled，点了只亮原因），以及和旧标记对齐的几处属性。流程本身的用例在 tests/stores/siteStore.test.ts。
import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { defineComponent, h, nextTick } from 'vue';
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import AppTooltip from '../../src/components/common/AppTooltip.vue';
import CreateSiteModal from '../../src/modals/CreateSiteModal.vue';
import { defaultHostIp } from '../../src/domain/servers.js';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useJobsStore } from '../../src/stores/jobsStore';
import { useSiteStore } from '../../src/stores/siteStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';

type Resp = { status: number; ok: boolean; text: () => Promise<string>; json: () => Promise<unknown> };
const json = (body: unknown, status = 200): Resp => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body), json: async () => body });
let answer: (path: string) => unknown;
let sent: string[];
let page: VueWrapper | null = null;
let uninstall: (() => void) | null = null;

const Page = defineComponent({ setup: () => () => [h('button', { id: 'opener' }, '打开'), h(CreateSiteModal), h(AppTooltip)] });

beforeAll(() => {
  Object.defineProperty(HTMLElement.prototype, 'offsetParent', {
    configurable: true,
    get(this: HTMLElement) { return this.closest('.hidden') ? null : document.body; }
  });
});
beforeEach(() => {
  localStorage.clear();
  localStorage.setItem('aios_agent_token', 't');
  history.replaceState(null, '', '/');
  sent = [];
  answer = () => ({});
  vi.stubGlobal('fetch', async (url: string, o: RequestInit = {}) => {
    const p = url.replace(/^https?:\/\/[^/]+/, '');
    sent.push((o.method || 'GET') + ' ' + p);
    return json(answer(p.split('?')[0]));
  });
});
afterEach(() => {
  if (uninstall) uninstall();
  uninstall = null;
  if (page) page.unmount();
  page = null;
  vi.unstubAllGlobals();
});

function open() {
  const pinia = createPinia();
  setActivePinia(pinia);
  const ui = useUiStore();
  const site = useSiteStore();
  const status = useStatusStore();
  uninstall = ui.installGlobalListeners();
  page = mount(Page, { global: { plugins: [pinia] }, attachTo: document.body });
  const el = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;
  const shown = (id: string) => !el(id).classList.contains('hidden');
  const focus = () => (document.activeElement && document.activeElement.id) || '';
  return { ui, site, status, el, shown, focus };
}
const settle = async () => { for (let i = 0; i < 6; i++) await new Promise((r) => setTimeout(r, 0)); await nextTick(); };
const key = (k: string) => document.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true }));
const firstRun = { schema: 1, stack: { name: '', first_run: true }, services: [] };
const hasSite = { schema: 1, stack: { name: 'YCYK', first_run: false }, services: [] };
const cfg = {
  project: { e3d_root: 'D:\\E3D', name: 'Sample', dir: '', code: '9002', e3d_version: 'e3d33', mdb: 'ALL' },
  services: [{ name: 'database', port: 8009 }, { name: 'backend', port: 8022 }, { name: 'rs_server', port: 9098 }, { name: 'frontend', port: 3100 }],
  listen: { loopback_only: false }, database: { host: '10.0.0.5', user: 'root', password_set: false }, rooms: null
};

describe('部署向导中的工程配置与核对', () => {
  const guidedCfg = { ...cfg, init: { auto_new: false, dbnums: [] }, rooms: { enabled: false } };
  const info = { schema: 1, caps: ['sites.v1'] };
  const probe = { exists: true, readable: true, is_dir: true };
  function reply(p: string) {
    if (p === '/v1/status') return firstRun;
    if (p === '/v1/config') return guidedCfg;
    if (p === '/v1/info') return info;
    if (p === '/v1/fs/probe') return probe;
    if (p === '/v1/e3d/mdbs') return { mdbs: ['ALL'] };
    return { job_id: 2 };
  }
  it('先只读核对、不展示口令，确认后启动，留在部署向导', async () => {
    answer = reply;
    const { ui, site, el, status } = open();
    const start = vi.spyOn(status, 'startStack').mockResolvedValue();
    vi.spyOn(useJobsStore(), 'waitJobDone').mockResolvedValue({});
    ui.switchView('wizard');
    await site.openGuidedSite();
    await settle();
    expect(el<HTMLInputElement>('site-room-enabled').checked).toBe(true);
    expect(site.view.advanced).toBe(false);
    expect(el<HTMLSelectElement>('site-loopback').value).toBe('false');
    expect(site.readSiteServices(false, 'Sample').loopback_only).toBe(false);
    expect(el<HTMLInputElement>('site-db-host').value).toBe(defaultHostIp('', null, ''));
    el<HTMLInputElement>('site-db-pass').value = 'private-test-value';
    await site.createAndStartSite();
    expect(site.view.review).toContain('Sample');
    expect(site.view.review).toContain('本机和外网');
    expect(site.view.review).not.toContain('private-test-value');
    expect(sent.every(s => s.startsWith('GET '))).toBe(true);
    await site.createAndStartSite();
    expect(sent).toContain('PUT /v1/config/project');
    expect(start).toHaveBeenCalledOnce();
    expect(ui.curView).toBe('wizard');
    expect(site.guidedStarted).toBe(1);
    expect(el<HTMLInputElement>('site-db-pass').value).toBe('');
    expect(ui.isModalOpen('site-modal')).toBe(false);
  });

  it('手动改回仅本机时核对页和提交值保持一致', async () => {
    answer = reply;
    const { site, el } = open();
    await site.openGuidedSite();
    el<HTMLSelectElement>('site-loopback').value = 'true';
    await site.createAndStartSite();
    expect(site.view.review).toContain('仅本机');
    expect(site.readSiteServices(false, 'Sample').loopback_only).toBe(true);
  });

  it.each([{ auto_new: true, dbnums: [] }, { auto_new: false, dbnums: [8010] }])('自动初始化范围不为空时不改首次配置 %o', async init => {
    answer = p => p === '/v1/config' ? { ...guidedCfg, init } : reply(p);
    const { site } = open();
    await site.openGuidedSite();
    expect(site.view.createOff).toBe(true);
    expect(site.view.msgText).toContain('自动初始化');
    await site.createAndStartSite();
    expect(sent.every(s => s.startsWith('GET '))).toBe(true);
  });

  it('额外站点先建后查新站点的配置，不读取已有站点的设置', async () => {
    const { ui, site, el, status } = open();
    const start = vi.spyOn(status, 'startStack').mockResolvedValue();
    const creating: unknown[] = [];
    ui.askConfirm = async () => true;
    vi.stubGlobal('fetch', async (url: string, o: RequestInit) => {
      const p = url.split('?')[0];
      if (p === '/v1/status') return json(hasSite);
      if (p === '/v1/sites/new-defaults') return json({ can_create: true, loopback_only: true, ports: { database: 8109, backend: 8122, rs_server: 9198, frontend: 3200 } });
      if (p === '/v1/sites') {
        if (o.method === 'POST') creating.push(JSON.parse(String(o.body)).start);
        return json({ site: 'B', job_id: 7 });
      }
      if (p === '/v1/jobs/7') return json({ state: 'done', exit_code: 0 });
      if (p.endsWith('/config')) {
        sent.push(p);
        return json({ ...guidedCfg, init: { auto_new: true, dbnums: [] } });
      }
      return json(reply(p));
    });
    await site.openGuidedSite();
    el<HTMLInputElement>('site-e3d-root').value = cfg.project.e3d_root;
    el<HTMLInputElement>('site-name').value = 'B';
    el<HTMLInputElement>('site-code').value = '9003';
    expect(el<HTMLSelectElement>('site-loopback').value).toBe('false');
    await site.createAndStartSite();
    await site.createAndStartSite();
    expect(creating).toEqual([false, false]);
    expect(sent).toEqual(['/v1/sites/B/config']);
    expect(start).not.toHaveBeenCalled();
    expect(useFleetStore().curSite).toBe('B');
    expect(site.guidedStarted).toBe(1);
    expect(ui.curView).toBe('wizard');
  });
});

describe('创建站点向导的弹窗', () => {
  it('常驻页面、缺省收着；role=dialog、aria-modal，标题由 aria-labelledby 指明', () => {
    const { el } = open();
    const m = el('site-modal');
    expect([m.classList.contains('hidden'), m.getAttribute('role'), m.getAttribute('aria-modal'), el(m.getAttribute('aria-labelledby') || '').textContent].join('|')).toBe('true|dialog|true|创建站点');
  });
  it('还没配置过的服务器：照配置把各栏写进输入框；下拉框里没有的 E3D 版本追加一项再选中；老代理不报房间配置，房间开关置灰并写明原因', async () => {
    answer = (p) => (p === '/v1/status' ? firstRun : p === '/v1/config' ? cfg : json({}, 404));
    const { site, el, shown } = open();
    await site.openSiteModal();
    await settle();
    const val = (id: string) => el<HTMLInputElement>(id).value;
    const ver = el<HTMLSelectElement>('site-version');
    const room = el('site-room-wrap');
    expect([shown('site-modal'), val('site-e3d-root'), val('site-name'), val('site-port-be'), val('site-loopback'), ver.value, [...ver.options].map((o) => o.value).join(','),
      room.getAttribute('aria-disabled'), room.getAttribute('data-tip'), el<HTMLInputElement>('site-room-enabled').checked].join('|'))
      .toBe('true|D:\\E3D|Sample|8022|false|e3d33|e3d31,e3d210,e3d33|true|那台服务器上的面板服务版本较旧，不能在这里设房间开关|true');
  });
  it('输入框的值以页面上的为准：直接改值、不派发事件，提交时读到的就是页面上的值', async () => {
    answer = (p) => (p === '/v1/status' ? firstRun : p === '/v1/config' ? cfg : { job_id: 1 });
    const { site, el } = open();
    await site.openSiteModal();
    await settle();
    el<HTMLInputElement>('site-name').value = '手填的工程';
    el<HTMLInputElement>('site-port-db').value = '41001';
    el<HTMLSelectElement>('site-loopback').value = 'true';
    el<HTMLInputElement>('site-room-enabled').checked = false;
    const svcs = site.readSiteServices(false, el<HTMLInputElement>('site-name').value);
    expect([svcs.database, svcs.loopback_only, svcs.room_enabled, svcs.stack_name].join('|')).toBe('41001|true|false|手填的工程');
  });
  it('已有站点的服务器：说明出来、弹窗带 gated，主按钮用 aria-disabled 置灰并写明原因；点它不提交，只亮出原因', async () => {
    answer = (p) => (p === '/v1/status' ? hasSite : p === '/v1/info' ? { schema: 1, caps: [] } : {});
    const { site, el, shown } = open();
    await site.openSiteModal();
    await settle();
    const btn = el('btn-create-site');
    const before = sent.length;
    btn.click();
    await settle();
    expect([el('site-modal').classList.contains('gated'), shown('site-gate'), el('site-gate-title').textContent, btn.getAttribute('aria-disabled'), btn.getAttribute('data-tip'), sent.length - before, document.getElementById('tip')!.textContent].join('|'))
      .toBe('true|true|这台服务器已经有站点了|true|目标服务器已经有站点，不能从这里提交|0|目标服务器已经有站点，不能从这里提交');
  });
  it('「本站点有房间」的勾选框标记里带 checked（和旧标记一样）', () => {
    const { el } = open();
    expect(el('site-room-enabled').hasAttribute('checked')).toBe(true);
  });
  it('工程和 MDB 下拉：清单读到就出来、选中对得上的那一项；从工程下拉里选一个，填进工程名称、清掉子目录', async () => {
    answer = (p) => (p === '/v1/status' ? firstRun : p === '/v1/config' ? cfg
      : p === '/v1/e3d/projects' ? { schema: 1, projects: [{ name: 'Sample', code: 'S' }, { name: 'Other' }] }
        : p === '/v1/e3d/mdbs' ? { schema: 1, mdbs: ['ALL', 'PIPE'] } : {});
    const { site, el, shown } = open();
    await site.openSiteModal();
    await settle();
    const pick = el<HTMLSelectElement>('site-name-pick');
    const before = [shown('site-name-pick-wrap'), pick.value, [...pick.options].map((o) => o.textContent).join(','), el<HTMLSelectElement>('site-mdb-pick').value, el('site-mdb-msg').textContent].join('|');
    el<HTMLInputElement>('site-dir').value = 'sub';
    pick.value = 'Other';
    pick.dispatchEvent(new Event('change'));
    await settle();
    expect(before + ' # ' + [el<HTMLInputElement>('site-name').value, el<HTMLInputElement>('site-dir').value, pick.value].join('|'))
      .toBe('true|Sample|选工程（2 个）,Sample（S）,Other|ALL|✓ Sample 里有 2 个 MDB，可在右边下拉选 # Other||Other');
  });
  it('按 Esc 关掉向导，焦点回到打开它的按钮', async () => {
    answer = (p) => (p === '/v1/status' ? firstRun : p === '/v1/config' ? cfg : json({}, 404));
    const { site, el, shown, focus } = open();
    el('opener').focus();
    await site.openSiteModal();
    await settle();
    const opened = shown('site-modal');
    key('Escape');
    await settle();
    expect([opened, shown('site-modal'), focus()].join('|')).toBe('true|false|opener');
  });
  it('建好以后那一页：焦点在「完成」上，防火墙命令写在只读的文本框里', async () => {
    const multi = { schema: 1, backend: 'mock', caps: ['sites.v1'] };
    const defaults = { schema: 1, can_create: true, ports: { database: 8109, backend: 8122, rs_server: 9198, frontend: 3200 }, loopback_only: false, mdb: 'ALL' };
    answer = (p) => {
      if (p === '/v1/status') return { schema: 1, stack: { name: 'A', first_run: false }, services: [] };
      if (p === '/v1/info') return multi;
      if (p === '/v1/sites/new-defaults') return defaults;
      if (p === '/v1/sites') return { schema: 1, site: 'B', dir: 'B', job_id: 5, job: { id: 5, state: 'running' } };
      if (p === '/v1/jobs/5') return { schema: 1, job: { id: 5, state: 'done', exit_code: 0, message: '站点「B」建好了' } };
      return json({}, 404);
    };
    const { ui, site, el, shown, focus } = open();
    ui.askConfirm = async () => true;
    await site.openSiteModal();
    await settle();
    Object.assign(el<HTMLInputElement>('site-e3d-root'), { value: 'D:\\E3D' });
    Object.assign(el<HTMLInputElement>('site-name'), { value: 'B' });
    Object.assign(el<HTMLInputElement>('site-code'), { value: '9003' });
    await site.createAndStartSite();
    await settle();
    const cmd = el<HTMLTextAreaElement>('site-done-cmd');
    expect([shown('site-done'), el('site-done-title').textContent, focus(), cmd.readOnly, cmd.value.split('localport=')[1]].join('|')).toBe('true|站点「B」建好了|btn-site-done|true|8122,9198,3200');
  });
});
