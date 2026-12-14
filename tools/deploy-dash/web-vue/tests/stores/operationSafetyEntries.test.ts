// \u64CD\u4F5C\u5B89\u5168\u5165\u53E3\uFF1A\u8BBE\u7F6E\u4FDD\u5B58\u4E0E\u5E94\u7528\u3001\u5355\u670D\u52A1\u4E0E\u6574\u5305\u5347\u7EA7\u56DE\u6EDA\u3001\u4EFB\u52A1\u5FEB\u6377\u64CD\u4F5C\u3001\u8BBE\u8BA1\u5E93\u521D\u59CB\u5316\u7684\u76EE\u6807\u7ED1\u5B9A\u4E0E\u6743\u9650\u5224\u65AD\u3002
import { createPinia, setActivePinia } from 'pinia';
import { nextTick } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useConfigStore, type ConfigForm } from '../../src/stores/configStore';
import { useDbnumsStore } from '../../src/stores/dbnumsStore';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useJobsStore } from '../../src/stores/jobsStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';
import { useUpgradeStore } from '../../src/stores/upgradeStore';
import { freshen } from '../helpers/freshStatus';

const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body), json: async () => body });
const settle = async () => { for (let i = 0; i < 10; i++) await Promise.resolve(); await nextTick(); };
let writes: string[];
const svcs = [{ name: 'backend', title: '\u540E\u7AEF', state: 'stopped', pid: 0, enabled: true }];

beforeEach(() => {
  localStorage.clear();
  writes = [];
  vi.stubGlobal('fetch', (url: string, o?: RequestInit) => {
    const method = String((o && o.method) || 'GET');
    const full = url.replace(/^https?:\/\//, '').split('?')[0];
    const path = url.replace(/^https?:\/\/[^/]+/, '').split('?')[0];
    if (method !== 'GET') writes.push(method + ' ' + full);
    if (/\/v1\/status$/.test(path)) return Promise.resolve(json({ schema: 1, seq: 2, instance: 'i1', generated_at: new Date().toISOString(), sample_health: { id: 900 + writes.length, age_ms: 0, consecutive_failures: 0 }, services: svcs, job: null }));
    if (/\/v1\/jobs\/\d+$/.test(path)) return Promise.resolve(json({ job: { id: 9, state: 'done', exit_code: 0 } }));
    if (method === 'POST' && /\/v1\/jobs$/.test(path)) return Promise.resolve(json({ job_id: 9 }));
    return Promise.resolve(json({}));
  });
  setActivePinia(createPinia());
});
afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

function setup(fresh = true) {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const status = useStatusStore();
  fleet.agentInfo = { schema: 1, caps: ['jobs', 'jobs.stop_single', 'jobs.cancel'] };
  status.lastStatus = { schema: 1, seq: 1, instance: 'i1', services: svcs, job: null };
  if (fresh) freshen(status);
  return { ui, fleet, status };
}

const formOf = (): ConfigForm => ({
  e3d_root: 'D:/AVEVA', name: 'PLANT-B', dir: '', code: '2002', version: 'e3d31', mdb: 'ALL', db_host: '127.0.0.1', db_user: 'root', db_pass: '',
  port_db: '8109', port_be: '8122', port_rs: '9198',
  rs_plat_url: '', rs_plat_ukey: '', rs_puhua_ip: '', rs_puhua_port: '', rs_puhua_user: '', rs_puhua_pass: '',
  rs_mysql_ip: '', rs_mysql_port: '', rs_mysql_user: '', rs_mysql_pass: '',
  port_fe: '3200', loopback: 'false'
});

describe('E001 \u8BBE\u7F6E\uFF1A\u53EA\u4FDD\u5B58', () => {
  it('E001 \u62D2\u7EDD\uFF1A\u786E\u8BA4\u6846\u6253\u5F00\u65F6\u6362\u670D\u52A1\u5668\uFF0C\u539F\u76EE\u6807\u4E0E\u65B0\u76EE\u6807\u90FD\u6536\u4E0D\u5230\u5199\u8BF7\u6C42', async () => {
    const { ui, fleet } = setup();
    const cfg = useConfigStore();
    cfg.registerForm(formOf);
    const p = cfg.saveConfigOnly();
    await settle();
    expect(ui.confirmBox.body).toMatch(/^\u670D\u52A1\u5668 .+ \u00B7 \u7AD9\u70B9 \u9ED8\u8BA4\u7AD9\u70B9/);
    fleet.switchTarget('http://10.9.9.9:8600');
    await settle();
    ui.settleConfirm(true);
    await p;
    expect(writes).toEqual([]);
  });
  it('E001 \u5141\u8BB8\uFF1A\u76EE\u6807\u672A\u53D8\uFF0C\u5199\u8BF7\u6C42\u53D1\u5F80\u539F\u7AD9\u70B9', async () => {
    const { ui, fleet } = setup();
    fleet.switchTarget(fleet.activeBase, undefined, 'A');
    const cfg = useConfigStore();
    cfg.registerForm(formOf);
    const p = cfg.saveConfigOnly();
    await settle();
    ui.settleConfirm(true);
    await p;
    const cfgWrites = writes.filter((w) => /\/config\//.test(w));
    expect(cfgWrites).toEqual([expect.stringMatching(/\/v1\/sites\/A\/config\/services$/), expect.stringMatching(/\/v1\/sites\/A\/config\/project$/)]);
  });
});

describe('E002 \u8BBE\u7F6E\uFF1A\u4FDD\u5B58\u5E76\u91CD\u65B0\u90E8\u7F72', () => {
  it('E002 \u62D2\u7EDD\uFF1A\u786E\u8BA4\u671F\u95F4\u6362\u7AD9\u70B9\uFF0C\u4E0D\u505C\u670D\u52A1\u4E5F\u4E0D\u5199\u914D\u7F6E', async () => {
    const { ui, fleet } = setup();
    const cfg = useConfigStore();
    cfg.registerForm(formOf);
    const p = cfg.saveAndRedeploy();
    await settle();
    fleet.switchTarget(fleet.activeBase, undefined, 'B');
    ui.settleConfirm(true);
    await p;
    expect(writes).toEqual([]);
  });
});

describe('E003 \u5355\u670D\u52A1\u5347\u7EA7\u4E0E\u56DE\u6EDA', () => {
  const prep = (fresh: boolean) => {
    const s = setup(fresh);
    const up = useUpgradeStore();
    up.bindUpgradeForm({ read: () => ({ key: '', serverPath: '', incAgent: true, allowStorage: false, overwrite: false, ignoreUnhealthy: false, autoStart: true, forceStop: false }), write: () => {} });
    up.upgradeModalSvc = 'backend';
    up.probe.setInventory('', { managed: false, enabled: false, key_id: '' });
    return { ...s, up };
  };
  it('E003 \u62D2\u7EDD\uFF1A\u91C7\u6837\u8FC7\u671F\u65F6\u56DE\u6EDA\u4E0D\u5F39\u786E\u8BA4\u3001\u4E0D\u53D1\u8BF7\u6C42\uFF0C\u539F\u56E0\u4E0E decide \u4E00\u81F4', async () => {
    const { ui, status, up } = prep(false);
    await up.rollbackServiceVersion();
    const reason = status.decide('rollback').message;
    expect(reason).toBeTruthy();
    expect(ui.isModalOpen('confirm-modal')).toBe(false);
    expect(ui.toasts[ui.toasts.length - 1].text).toBe(reason);
    expect(writes).toEqual([]);
  });
  it('E003 \u62D2\u7EDD\uFF1A\u56DE\u6EDA\u786E\u8BA4\u671F\u95F4\u6362\u670D\u52A1\u5668\uFF0C\u5199\u8BF7\u6C42\u4E3A\u96F6\uFF1B\u786E\u8BA4\u6846\u5199\u660E\u670D\u52A1\u5668\u4E0E\u7AD9\u70B9', async () => {
    const { ui, fleet, up } = prep(true);
    const p = up.rollbackServiceVersion();
    await settle();
    expect(ui.confirmBox.body).toMatch(/^\u670D\u52A1\u5668 .+ \u00B7 \u7AD9\u70B9 \u9ED8\u8BA4\u7AD9\u70B9/);
    fleet.switchTarget('http://10.9.9.9:8600');
    await settle();
    ui.settleConfirm(true);
    await p;
    expect(writes).toEqual([]);
  });
  it('E003 \u62D2\u7EDD\uFF1A\u91C7\u6837\u8FC7\u671F\u65F6\u63A8\u9001\u5347\u7EA7\u540C\u6837\u88AB\u62E6\u4E0B', async () => {
    const { status, up } = prep(false);
    await up.pushAndUpgradeSelected();
    expect(status.decide('upgrade').allowed).toBe(false);
    expect(writes).toEqual([]);
  });
  it('E003 \u5141\u8BB8\uFF1A\u76EE\u6807\u672A\u53D8\uFF0C\u786E\u8BA4\u540E\u63D0\u4EA4\u56DE\u6EDA', async () => {
    const { ui, up } = prep(true);
    const p = up.rollbackServiceVersion();
    await settle();
    ui.settleConfirm(true);
    await p;
    expect(writes.some((w) => /\/v1\/services\/rollback$/.test(w))).toBe(true);
  });
});

describe('E004 \u6574\u5305\u56DE\u6EDA\u786E\u8BA4\u5165\u53E3', () => {
  it('E004 \u62D2\u7EDD\uFF1A\u786E\u8BA4\u671F\u95F4\u6362\u670D\u52A1\u5668\uFF0C\u6574\u5305\u56DE\u6EDA\u4E0D\u63D0\u4EA4', async () => {
    const { ui, fleet } = setup();
    const up = useUpgradeStore();
    up.upgradeModalSvc = 'release';
    const p = up.rollbackServiceVersion();
    await settle();
    expect(ui.confirmBox.body).toMatch(/^\u670D\u52A1\u5668 .+ \u00B7 \u7AD9\u70B9/);
    fleet.switchTarget('http://10.9.9.9:8600');
    await settle();
    ui.settleConfirm(true);
    await p;
    expect(writes).toEqual([]);
  });
});

describe('E005 \u4EFB\u52A1\u5FEB\u6377\u64CD\u4F5C\uFF1A\u540E\u7AEF\u5FD9\u65F6\u5F3A\u884C\u505C\u6B62', () => {
  it('E005 \u62D2\u7EDD\uFF1A\u91C7\u6837\u8FC7\u671F\u65F6\u4E0D\u95EE\u4E5F\u4E0D\u518D\u4E0B\u4EFB\u52A1', async () => {
    const { ui } = setup(false);
    const jobs = useJobsStore();
    jobs.noteLastJob({ id: 1, kind: 'up', state: 'done', exit_code: 0 });
    await settle();
    jobs.myJobs.add('31');
    jobs.noteLastJob({ id: 31, kind: 'down', state: 'done', exit_code: 6 });
    await settle();
    expect(ui.isModalOpen('confirm-modal')).toBe(false);
    expect(writes).toEqual([]);
  });
  it('E005 \u5141\u8BB8\uFF1A\u91C7\u6837\u65B0\u9C9C\u65F6\u786E\u8BA4\u540E\u5F3A\u884C\u505C\u6B62\u4E00\u6B21', async () => {
    const { ui } = setup(true);
    const jobs = useJobsStore();
    jobs.noteLastJob({ id: 1, kind: 'up', state: 'done', exit_code: 0 });
    await settle();
    jobs.myJobs.add('32');
    jobs.noteLastJob({ id: 32, kind: 'down', state: 'done', exit_code: 6 });
    await settle();
    expect(ui.isModalOpen('confirm-modal')).toBe(true);
    ui.settleConfirm(true);
    await settle();
    expect(writes.filter((w) => /\/v1\/jobs$/.test(w)).length).toBe(1);
  });
});

describe('E006 \u8BBE\u8BA1\u5E93\u751F\u6210\u6A21\u578B', () => {
  const desi = (dbnum: number) => ({ dbnum, db_type: 'DESI', name: '/D' + dbnum, initialized: false });
  it('E006 \u62D2\u7EDD\uFF1A\u786E\u8BA4\u671F\u95F4\u6362\u670D\u52A1\u5668\uFF0C\u4E0D\u4E0B\u521D\u59CB\u5316\u4EFB\u52A1', async () => {
    const { ui, fleet } = setup();
    const db = useDbnumsStore();
    db.list = [desi(8000)];
    db.toggle(8000);
    const p = db.triggerGenerate();
    await settle();
    expect(ui.confirmBox.body).toMatch(/^\u670D\u52A1\u5668 .+ \u00B7 \u7AD9\u70B9/);
    fleet.switchTarget('http://10.9.9.9:8600');
    await settle();
    ui.settleConfirm(true);
    await p;
    expect(writes).toEqual([]);
  });
  it('E006 \u5141\u8BB8\uFF1A\u76EE\u6807\u672A\u53D8\uFF0C\u4E0B\u4E00\u6B21\u521D\u59CB\u5316\u4EFB\u52A1\u5230\u539F\u7AD9\u70B9', async () => {
    const { ui, fleet } = setup();
    fleet.switchTarget(fleet.activeBase, undefined, 'A');
    const db = useDbnumsStore();
    db.list = [desi(8000)];
    db.toggle(8000);
    const p = db.triggerGenerate();
    await settle();
    ui.settleConfirm(true);
    await p;
    expect(writes).toEqual([expect.stringMatching(/\/v1\/sites\/A\/jobs$/)]);
  });
});

