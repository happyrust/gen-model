// 存储版本预检弹窗与触发门禁组件测试：覆盖一致放行、缺失静默补写、不一致切换配置/强制写入、
// 全栈启动与重新部署、重启后端、切站自动取消、并发重入保护、db_write=false 降级与旧代理放行。
import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { defineComponent, h, nextTick } from 'vue';
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { freshen } from '../helpers/freshStatus';
import AppToast from '../../src/components/common/AppToast.vue';
import ConfirmModal from '../../src/components/common/ConfirmModal.vue';
import StorageVersionModal from '../../src/modals/StorageVersionModal.vue';
import { useConfigStore } from '../../src/stores/configStore';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';

const json = (body: unknown, status = 200) => ({
  status,
  ok: status >= 200 && status < 300,
  text: async () => JSON.stringify(body),
  json: async () => body
});
const settle = async () => {
  for (let i = 0; i < 8; i++) await new Promise((r) => setTimeout(r, 0));
  await nextTick();
};

let sent: Array<{ method: string; url: string; body: Record<string, unknown> | null }> = [];
let answer: (method: string, url: string, body: Record<string, unknown> | null) => ReturnType<typeof json> | Promise<ReturnType<typeof json>>;
let page: VueWrapper | null = null;
let uninstall: (() => void) | null = null;

beforeAll(() => {
  Object.defineProperty(HTMLElement.prototype, 'offsetParent', {
    configurable: true,
    get(this: HTMLElement) {
      return this.closest('.hidden') ? null : document.body;
    }
  });
});

beforeEach(() => {
  localStorage.clear();
  localStorage.setItem('aios_agent_token', 'tok-test');
  sent = [];
  answer = () => json({});
  vi.stubGlobal('fetch', async (url: string, init?: RequestInit) => {
    const method = (init && init.method) || 'GET';
    const path = url.replace(/^https?:\/\/[^/]+/, '');
    const parsed = init && typeof init.body === 'string' && init.body ? JSON.parse(init.body) : null;
    sent.push({ method, url: path, body: parsed });
    return answer(method, path, parsed);
  });
});

afterEach(() => {
  if (uninstall) uninstall();
  uninstall = null;
  if (page) page.unmount();
  page = null;
  vi.unstubAllGlobals();
});

function setupPage(caps: string[] = ['db.storage_version.v1']) {
  const pinia = createPinia();
  setActivePinia(pinia);
  const ui = useUiStore();
  const fleet = useFleetStore();
  const status = useStatusStore();
  const cfg = useConfigStore();
  fleet.agentInfo = { schema: 1, backend: '真实 stack', caps };
  status.lastStatus = {
    services: [
      { name: 'database', title: '数据库', enabled: true, state: 'ok', pid: 10 },
      { name: 'backend', title: '后端', enabled: true, state: 'stopped', pid: 0 }
    ]
  }; freshen(status);
  uninstall = ui.installGlobalListeners();
  const Page = defineComponent({
    setup: () => () => [h('button', { id: 'opener' }, '启动'), h(StorageVersionModal), h(ConfirmModal), h(AppToast)]
  });
  page = mount(Page, { global: { plugins: [pinia] }, attachTo: document.body });
  return { ui, fleet, status, cfg };
}

describe('StorageVersionModal 与启动门禁', () => {
  it('版本一致：直接启动后端，不写库也不弹窗', async () => {
    const { ui, status } = setupPage();
    answer = (_m, url) => {
      if (url === '/v1/db/storage-version') {
        return json({ state: 'ok', reason: '', status: 'matched', stored: 1, expected: 1, addr: '127.0.0.1:8009', ns: '1516', db: 'AMS' });
      }
      if (url === '/v1/jobs') return json({ job_id: 11 });
      return json({});
    };

    await status.startSingleService('backend');
    await settle();

    expect(ui.isModalOpen('storage-version-modal')).toBe(false);
    expect(sent.map((x) => `${x.method} ${x.url}`)).toEqual(['GET /v1/db/storage-version', 'POST /v1/jobs']);
    expect(sent[1].body).toEqual({ kind: 'start', args: { service: 'backend' }, confirm: false, note: 'web-dashboard' });
  });

  it('缺失版本号：静默写入当前版本后直接启动，不弹窗', async () => {
    const { ui, status } = setupPage();
    answer = (m, url) => {
      if (url === '/v1/db/storage-version') {
        return json({ state: 'ok', reason: '', status: 'missing', stored: null, expected: 1, addr: '127.0.0.1:8009', ns: '1516', db: 'AMS' });
      }
      if (m === 'POST' && url === '/v1/db/storage-version/stamp') {
        return json({ state: 'ok', reason: '', written: true, forced: false, previous: null, current: 1, addr: '127.0.0.1:8009', ns: '1516', db: 'AMS' });
      }
      if (m === 'POST' && url === '/v1/jobs') return json({ job_id: 12 });
      return json({});
    };

    await status.startSingleService('backend');
    await settle();

    expect(ui.isModalOpen('storage-version-modal')).toBe(false);
    expect(sent.map((x) => `${x.method} ${x.url}`)).toEqual([
      'GET /v1/db/storage-version',
      'POST /v1/db/storage-version/stamp',
      'POST /v1/jobs'
    ]);
    expect(sent[1].body).toEqual({ force: false, confirm: false });
    expect(sent[2].body).toEqual({ kind: 'start', args: { service: 'backend' }, confirm: false, note: 'web-dashboard' });
  });

  it('缺失版本号写库遭遇 409 version_mismatch：回查并弹出不兼容提示', async () => {
    const { ui, status } = setupPage();
    let checks = 0;
    answer = (m, url) => {
      if (url === '/v1/db/storage-version') {
        checks += 1;
        return json(
          checks === 1
            ? { state: 'ok', reason: '', status: 'missing', stored: null, expected: 1, addr: '127.0.0.1:8009', ns: '1516', db: 'AMS' }
            : { state: 'ok', reason: '', status: 'mismatch', stored: 99, expected: 1, addr: '127.0.0.1:8009', ns: '1516', db: 'AMS' }
        );
      }
      if (m === 'POST' && url === '/v1/db/storage-version/stamp') {
        return json({ error: 'version_mismatch', message: '库里版本已是 v99' }, 409);
      }
      return json({});
    };

    const p = status.startSingleService('backend');
    await settle();
    expect(ui.isModalOpen('storage-version-modal')).toBe(true);
    expect(document.getElementById('storage-version-modal')!.textContent).toContain('v99');

    (document.getElementById('sv-cancel-btn') as HTMLButtonElement).click();
    await p;
    expect(sent.some((x) => x.url === '/v1/jobs')).toBe(false);
  });

  it('存量老库缺版本（pe 非空）：弹窗显示「未记录」与检测说明并阻断启动', async () => {
    const { ui, status } = setupPage();
    answer = () => json({
      state: 'ok',
      reason: '库内已有模型数据（pe 表非空）但缺少 storage_version:current.version，疑似未迁移的旧库',
      status: 'mismatch',
      stored: null,
      expected: 1,
      addr: '127.0.0.1:8009',
      ns: '1516',
      db: 'AMS'
    });

    const pending = status.startSingleService('backend');
    await settle();

    expect(ui.isModalOpen('storage-version-modal')).toBe(true);
    const modalText = document.getElementById('storage-version-modal')!.textContent || '';
    expect(modalText).toContain('未记录');
    expect(modalText).toContain('检测说明');
    expect(modalText).toContain('pe 表非空');

    (document.getElementById('sv-cancel-btn') as HTMLButtonElement).click();
    await pending;
    expect(sent.some((x) => x.url === '/v1/jobs')).toBe(false);
  });

  it('版本不一致点「取消并切换配置」：中止启动并切到配置页', async () => {
    const { ui, status } = setupPage();
    answer = () => json({
      state: 'ok',
      reason: '',
      status: 'mismatch',
      stored: 99,
      expected: 1,
      schema_version: 5,
      shape: 'legacy-shape',
      addr: '127.0.0.1:8009',
      ns: '1516',
      db: 'AMS'
    });

    const pending = status.startSingleService('backend');
    await settle();

    expect(ui.isModalOpen('storage-version-modal')).toBe(true);
    expect(document.getElementById('storage-version-modal')!.textContent).toContain('v99');
    expect(document.getElementById('storage-version-modal')!.textContent).toContain('v1');

    (document.getElementById('sv-config-btn') as HTMLButtonElement).click();
    await pending;
    await settle();

    expect(ui.isModalOpen('storage-version-modal')).toBe(false);
    expect(ui.curView).toBe('config');
    expect(sent.some((x) => x.url === '/v1/jobs')).toBe(false);
  });

  it('版本不一致点「强制写入并启动」：传 force+confirm 覆写后继续启动', async () => {
    const { ui, status } = setupPage();
    answer = (m, url) => {
      if (url === '/v1/db/storage-version') {
        return json({ state: 'ok', reason: '', status: 'mismatch', stored: 99, expected: 1, addr: '127.0.0.1:8009', ns: '1516', db: 'AMS' });
      }
      if (m === 'POST' && url === '/v1/db/storage-version/stamp') {
        return json({ state: 'ok', reason: '', written: true, forced: true, previous: 99, current: 1, addr: '127.0.0.1:8009', ns: '1516', db: 'AMS' });
      }
      if (m === 'POST' && url === '/v1/jobs') return json({ job_id: 14 });
      return json({});
    };

    const pending = status.startSingleService('backend');
    await settle();
    expect(ui.isModalOpen('storage-version-modal')).toBe(true);

    (document.getElementById('sv-force-btn') as HTMLButtonElement).click();
    await pending;
    await settle();

    expect(ui.isModalOpen('storage-version-modal')).toBe(false);
    expect(sent.map((x) => `${x.method} ${x.url}`)).toEqual([
      'GET /v1/db/storage-version',
      'POST /v1/db/storage-version/stamp',
      'POST /v1/jobs'
    ]);
    expect(sent[1].body).toEqual({ force: true, confirm: true });
    expect(sent[2].body).toEqual({ kind: 'start', args: { service: 'backend' }, confirm: false, note: 'web-dashboard' });
  });

  it('db_write=false 时：缺失跳过补写照常启动，不一致强制点写提示在弹窗内并保留弹窗', async () => {
    const { ui, status } = setupPage();
    answer = (m, url) => {
      if (url === '/v1/db/storage-version') {
        return json({ state: 'ok', reason: '', status: 'missing', stored: null, expected: 1, addr: '127.0.0.1:8009', ns: '1516', db: 'AMS' });
      }
      if (m === 'POST' && url === '/v1/db/storage-version/stamp') {
        return json({ error: 'db_write_disabled', message: '关闭写模式' }, 403);
      }
      if (m === 'POST' && url === '/v1/jobs') return json({ job_id: 15 });
      return json({});
    };

    await status.startSingleService('backend');
    await settle();
    expect(sent.map((x) => x.url)).toContain('/v1/jobs');

    sent = [];
    answer = (m, url) => {
      if (url === '/v1/db/storage-version') {
        return json({ state: 'ok', reason: '', status: 'mismatch', stored: 99, expected: 1, addr: '127.0.0.1:8009', ns: '1516', db: 'AMS' });
      }
      if (m === 'POST' && url === '/v1/db/storage-version/stamp') {
        return json({ error: 'db_write_disabled', message: '关闭写模式' }, 403);
      }
      return json({});
    };
    const p = status.startSingleService('backend');
    await settle();
    (document.getElementById('sv-force-btn') as HTMLButtonElement).click();
    await settle();
    expect(ui.isModalOpen('storage-version-modal')).toBe(true);
    const errEl = document.getElementById('sv-modal-err')!;
    expect(document.querySelector('#storage-version-modal .modal-body #sv-modal-err')).toBeNull();
    expect(errEl.nextElementSibling?.classList.contains('modal-foot')).toBe(true);
    expect(errEl.textContent).toContain('db_write = false');
    (document.getElementById('sv-cancel-btn') as HTMLButtonElement).click();
    await p;
  });

  it('重启后端：同样经过版本预检弹窗并携带 confirm 标志', async () => {
    const { ui, status } = setupPage();
    status.lastStatus = {
      services: [
        { name: 'database', title: '数据库', enabled: true, state: 'ok', pid: 10 },
        { name: 'backend', title: '后端', enabled: true, state: 'bad', pid: 0 }
      ]
    }; freshen(status);
    answer = (m, url) => {
      if (url === '/v1/db/storage-version') {
        return json({ state: 'ok', reason: '', status: 'mismatch', stored: 2, expected: 1, addr: '127.0.0.1:8009', ns: '1516', db: 'AMS' });
      }
      if (m === 'POST' && url === '/v1/db/storage-version/stamp') {
        return json({ state: 'ok', reason: '', written: true, forced: true, previous: 2, current: 1, addr: '127.0.0.1:8009', ns: '1516', db: 'AMS' });
      }
      if (m === 'POST' && url === '/v1/jobs') return json({ job_id: 16 });
      return json({});
    };

    const pending = status.restartSingleService('backend');
    await settle();
    expect(ui.isModalOpen('storage-version-modal')).toBe(true);
    (document.getElementById('sv-force-btn') as HTMLButtonElement).click();
    await pending;
    await settle();
    expect(sent.find((x) => x.url === '/v1/jobs')!.body).toMatchObject({ kind: 'restart', args: { service: 'backend' } });
  });

  it('一键启动时数据库未运行：先起 database 并等就绪，再查版本后发 up，并拦截并发双击', async () => {
    const { status } = setupPage();
    status.lastStatus = {
      services: [
        { name: 'database', title: '数据库', enabled: true, state: 'stopped', pid: 0 },
        { name: 'backend', title: '后端', enabled: true, state: 'stopped', pid: 0 }
      ]
    }; freshen(status);
    let releaseCheck!: (v: ReturnType<typeof json>) => void;
    answer = (m, url, body) => {
      if (m === 'POST' && url === '/v1/jobs' && body && body.kind === 'start') return json({ job_id: 101 });
      if (m === 'GET' && url === '/v1/jobs/101') return json({ job: { id: 101, kind: 'start', state: 'done', exit_code: 0 } });
      if (m === 'GET' && url === '/v1/db/storage-version') {
        return new Promise((resolve) => { releaseCheck = resolve; });
      }
      if (m === 'POST' && url === '/v1/jobs' && body && body.kind === 'up') return json({ job_id: 102 });
      return json({});
    };

    const first = status.startStack();
    await settle();
    const second = status.startStack();
    await settle();
    releaseCheck(json({ state: 'ok', reason: '', status: 'matched', stored: 1, expected: 1, addr: '127.0.0.1:8009', ns: '1516', db: 'AMS' }));
    await Promise.all([first, second]);
    await settle();

    expect(sent.map((x) => `${x.method} ${x.url}`)).toEqual([
      'POST /v1/jobs',
      'GET /v1/jobs/101',
      'GET /v1/db/storage-version',
      'POST /v1/jobs'
    ]);
    expect(sent[0].body).toMatchObject({ kind: 'start', args: { service: 'database' } });
    expect(sent[3].body).toMatchObject({ kind: 'up' });
  });

  it('弹窗打开期间切换站点或保存并重新部署时切站：自动关窗且不污染新站点提示', async () => {
    const { ui, fleet, cfg } = setupPage();
    cfg.registerForm(() => ({
      e3d_root: 'D:\\E3D', name: 'A', dir: 'A', code: '100', version: 'e3d31', mdb: 'ALL',
      db_host: '127.0.0.1', db_user: 'root', db_pass: '', port_db: '8009', port_be: '8022',
      port_rs: '9098', rs_plat_url: '', rs_plat_ukey: '', rs_puhua_ip: '', rs_puhua_port: '', rs_puhua_user: '',
      rs_puhua_pass: '', rs_mysql_ip: '', rs_mysql_port: '', rs_mysql_user: '', rs_mysql_pass: '',
      port_fe: '3100', loopback: '127.0.0.1'
    }));
    answer = (m, url) => {
      if (m === 'GET' && url === '/v1/status') {
        return json({ services: [{ name: 'database', enabled: true, state: 'stopped' }, { name: 'backend', enabled: true, state: 'stopped' }] });
      }
      if (m === 'PUT' && url === '/v1/config/services') return json({});
      if (m === 'PUT' && url === '/v1/config/project') return json({ job_id: 50 });
      if (m === 'GET' && url === '/v1/jobs/50') return json({ job: { id: 50, kind: 'config_project', state: 'done', exit_code: 0 } });
      if (m === 'POST' && url === '/v1/jobs') return json({ job_id: 51 });
      if (m === 'GET' && url === '/v1/jobs/51') return json({ job: { id: 51, kind: 'start', state: 'done', exit_code: 0 } });
      if (m === 'GET' && url === '/v1/db/storage-version') {
        return json({ state: 'ok', reason: '', status: 'mismatch', stored: 8, expected: 1, addr: '127.0.0.1:8009', ns: '1516', db: 'AMS' });
      }
      return json({});
    };

    const p = cfg.saveAndRedeploy();
    await settle();
    expect(ui.isModalOpen('confirm-modal')).toBe(true);
    (document.getElementById('confirm-ok') as HTMLButtonElement).click();
    await settle();
    expect(ui.isModalOpen('storage-version-modal')).toBe(true);

    fleet.switchSite('SITE-B');
    await p;
    await settle();

    expect(ui.isModalOpen('storage-version-modal')).toBe(false);
    expect(cfg.msgText).not.toBe('已取消启动全栈服务，配置已保存');
    expect(sent.some((x) => x.url === '/v1/jobs' && x.body && x.body.kind === 'up')).toBe(false);
  });

  it('先拉起数据库失败保留真实原因（不含 undefined），401 时静默退出且不误报启动失败', async () => {
    const { ui, status } = setupPage();
    status.lastStatus = {
      services: [
        { name: 'database', title: '数据库', enabled: true, state: 'stopped', pid: 0 },
        { name: 'backend', title: '后端', enabled: true, state: 'stopped', pid: 0 }
      ]
    }; freshen(status);
    answer = (m, url, body) => {
      if (m === 'POST' && url === '/v1/jobs' && body && body.kind === 'start') return json({ job_id: 103 });
      if (m === 'GET' && url === '/v1/jobs/103') return json({ job: { id: 103, kind: 'start', state: 'done', exit_code: 1, message: '端口 8009 被占用' } });
      return json({});
    };

    await status.startStack();
    await settle();
    const lastToast = ui.toasts[ui.toasts.length - 1];
    expect(lastToast && lastToast.text).toContain('端口 8009 被占用');
    expect(lastToast && lastToast.text).not.toContain('undefined');

    const before401Count = ui.toasts.length;
    answer = (m, url) => (m === 'POST' && url === '/v1/jobs' ? json({ error: 'unauthorized', message: '未登录' }, 401) : json({}));
    await status.startStack();
    await settle();
    expect(ui.toasts.slice(before401Count).some((t) => t.text.includes('数据库未能启动'))).toBe(false);
  });

  it('无 db.storage_version.v1 能力的旧代理：直接放行提交任务', async () => {
    const { status } = setupPage([]);
    answer = (_m, url) => (url === '/v1/jobs' ? json({ job_id: 21 }) : json({}));

    await status.startSingleService('backend');
    await settle();

    expect(sent.map((x) => `${x.method} ${x.url}`)).toEqual(['POST /v1/jobs']);
    expect(sent[0].body).toMatchObject({ kind: 'start', args: { service: 'backend' } });
  });
});
