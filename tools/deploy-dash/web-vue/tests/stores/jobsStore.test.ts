// jobsStore.runJob 的用例。前三条移植自旧单测 tests/web-unit.js 分段 15（下任务收到 401），用例名和期望值照抄；后面几条是新加的。
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useJobsStore } from '../../src/stores/jobsStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';

const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body) });
let sent: { url: string; o: RequestInit }[];
let answer: () => unknown;

beforeEach(() => {
  localStorage.clear();
  history.replaceState(null, '', '/');
  sent = [];
  answer = () => json({ job_id: 7 });
  vi.stubGlobal('fetch', async (url: string, o: RequestInit) => { sent.push({ url, o }); return answer(); });
  setActivePinia(createPinia());
});
afterEach(() => vi.unstubAllGlobals());

function open() {
  const ui = useUiStore();
  const jobs = useJobsStore();
  const last = () => { const t = ui.toasts[ui.toasts.length - 1]; return t ? t.kind + '|' + t.text : ''; };
  return { ui, jobs, last };
}

describe('下任务收到 401：带了令牌是令牌不对，没带是没填令牌，两种说法不混', () => {
  beforeEach(() => { answer = () => json({}, 401); });

  it('下任务 401、带了令牌：不当成功', async () => {
    localStorage.setItem('aios_agent_token', 'tok');
    const { jobs } = open();
    expect(await jobs.runJob('init', {})).toBe(null);
  });
  it('下任务 401、带了令牌：说令牌不对，不说没带令牌', async () => {
    localStorage.setItem('aios_agent_token', 'tok');
    const { jobs, last } = open();
    await jobs.runJob('init', {});
    expect(last()).toBe('bad|生成模型没做成：令牌无效或已过期，请重新输入令牌');
  });
  it('下任务 401、没带令牌：说写操作要带令牌、令牌在哪', async () => {
    const { jobs, last } = open();
    await jobs.runJob('rebuild_rooms', {});
    expect(/^bad\|重新初始化房间模型没做成：没有填令牌，写操作要带令牌（run\\gui\\agent\.token/.test(last())).toBe(true);
  });
});

describe('下任务', () => {
  it('成功：发 POST /v1/jobs，带任务种类、参数、是否已确认；记下这是自己下的任务', async () => {
    const { jobs, ui } = open();
    const res = await jobs.runJob('stop', { service: 'backend', force: false }, true);
    expect([sent[0].url, sent[0].o.method, sent[0].o.body, res.job_id, [...jobs.myJobs].join(), ui.toasts.length].join(' | '))
      .toBe('/v1/jobs | POST | {"kind":"stop","args":{"service":"backend","force":false},"confirm":true,"note":"web-dashboard"} | 7 | 7 | 0');
  });
  it('参数和确认都没给：参数是空对象，没有确认', async () => {
    const { jobs } = open();
    await jobs.runJob('doctor');
    expect(sent[0].o.body).toBe('{"kind":"doctor","args":{},"confirm":false,"note":"web-dashboard"}');
  });
  it('被拒绝：说清是哪个操作、哪个服务（用状态里的中文名）、代理说的原因', async () => {
    const { jobs, last } = open();
    useStatusStore().lastStatus = { services: [{ name: 'rs_server', title: 'rs-server' }] };
    answer = () => json({ error: 'busy', message: '另一个任务正在跑' }, 409);
    const res = await jobs.runJob('restart', { service: 'rs_server' });
    expect([res, last()].join(' / ')).toBe(' / bad|重启 rs-server 没做成：另一个任务正在跑');
  });
  it('连不上：说连不上哪一台；代理没给原因时写状态码', async () => {
    const { jobs, last } = open();
    answer = () => { throw new TypeError('Failed to fetch'); };
    await jobs.runJob('up');
    const a = last();
    answer = () => json({}, 502);
    await jobs.runJob('up');
    expect([a, last()].join(' / ')).toBe('bad|一键启动没做成：连不上 10.0.0.5:8600 / bad|一键启动没做成：服务器返回 HTTP 502');
  });
  it('等答复的时候换了服务器或站点：不当成功，也不提示', async () => {
    const { jobs, ui } = open();
    let release!: () => void;
    answer = () => new Promise((r) => { release = () => r(json({ job_id: 9 })); });
    const p = jobs.runJob('up');
    useFleetStore().switchTarget('http://10.0.0.9:8600');
    release();
    expect([await p, jobs.myJobs.size, ui.toasts.length].join('|')).toBe('|0|0');
  });
});
