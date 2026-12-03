import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useRsForwardStore } from '../../src/stores/rsForwardStore';

const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body) });

let sent: string[];
let answer: (url: string) => unknown;

beforeEach(() => {
  localStorage.clear();
  history.replaceState(null, '', '/');
  sent = [];
  answer = () =>
    json({
      schema: 1,
      source: 'puhua',
      users: [
        { code: 'KANGWP', name: '康文平', forwardKey: '87825147060BDAA6E940623D3EDFA2ED' },
        { code: 'LISI', name: '李四', forwardKey: '7C92796809823C7F8E8A707C0D6B8E90' }
      ]
    });
  vi.stubGlobal('fetch', async (url: string) => {
    sent.push(url);
    return answer(url);
  });
  setActivePinia(createPinia());
});

afterEach(() => {
  vi.unstubAllGlobals();
});

const settle = async () => {
  for (let i = 0; i < 20; i++) await Promise.resolve();
};

describe('rsForwardStore', () => {
  it('auto-loads when rs_server enters ok state and persists per-site selection', async () => {
    const fleet = useFleetStore();
    const store = useRsForwardStore();
    store.syncFromStatus({ services: [{ name: 'rs_server', enabled: true, state: 'ok' }] });
    await settle();
    expect(sent).toContain('/v1/rs-server/users');
    expect(store.users).toHaveLength(2);

    store.setSelectedCode('KANGWP');
    store.setMajor('DQ');
    store.setRole('查看');
    const resolved = store.resolveRsUrl('http://127.0.0.1:9098/');
    expect(resolved).toContain('/forward?token=');

    fleet.curSite = 'alpha';
    store.resetForTarget();
    expect(store.users).toHaveLength(0);
    expect(store.selectedCode).toBe('');
    expect(store.major).toBe('GY');
    expect(store.role).toBe('设计');

    fleet.curSite = '';
    store.resetForTarget();
    expect(store.selectedCode).toBe('KANGWP');
    expect(store.major).toBe('DQ');
    expect(store.role).toBe('查看');
  });

  it('handles 401 without auto-retry storm, 404 unsupported, and 503 offline gracefully', async () => {
    const store = useRsForwardStore();
    answer = () => json({ error: 'unauthorized', message: 'need token' }, 401);
    await store.loadUsers(false);
    expect(store.error).toContain('令牌');
    expect(store.unsupported).toBe(false);
    const callsAfter401 = sent.length;
    store.syncFromStatus({ services: [{ name: 'rs_server', enabled: true, state: 'ok' }] });
    await settle();
    expect(sent.length).toBe(callsAfter401);

    store.resetLoadState();
    answer = () => json({ error: 'rs_server_users_unsupported', message: '未升级' }, 404);
    await store.loadUsers(true);
    expect(store.unsupported).toBe(true);
    expect(store.loaded).toBe(true);
    expect(store.error).toContain('未升级');

    store.resetLoadState();
    answer = () => json({ error: 'rs_server_offline', message: '离线' }, 503);
    await store.loadUsers(true);
    expect(store.unsupported).toBe(false);
    expect(store.error).toContain('离线');
  });
});
