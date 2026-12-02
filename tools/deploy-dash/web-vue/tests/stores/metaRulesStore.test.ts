// metaRulesStore 单测：进页加载、站点前缀隔离、503 离线提示、409 版本冲突、切换站点清状态与两步导入。
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useMetaRulesStore } from '../../src/stores/metaRulesStore';
import { useUiStore } from '../../src/stores/uiStore';

const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body) });
let sent: { url: string; o: RequestInit }[];
let answer: (url: string, o: RequestInit) => unknown;

function defaultState(id = 'default-excel-bootstrap', rev = 1) {
  return {
    binding: { ruleSetId: id, boundRevision: rev, updatedBy: 'bootstrap', updatedAt: '2026-12-01T12:00:00Z' },
    activeChecksumSha256: 'abcdef0123456789',
    activeLoadedAt: '2026-12-01T12:00:00Z',
    ruleSets: [{
      meta: {
        id, name: '默认布置密码本', description: '', status: 'active', revision: rev,
        checksumSha256: 'abcdef0123456789', sourceKind: 'bootstrap', updatedBy: 'bootstrap', updatedAt: '2026-12-01T12:00:00Z'
      },
      classCount: 1, attrCount: 1, dnCount: 1, isBound: true
    }]
  };
}

function defaultAnswer(url: string): unknown {
  if (url.includes('/meta-rules/state')) return json(defaultState());
  if (url.includes('/classes')) {
    return json({
      ruleSetId: 'default-excel-bootstrap',
      revision: 1,
      total: 1,
      page: 1,
      limit: 50,
      items: [{
        classRule: { internalCode: 'EQUI', internalName: '设备', datacenterCode: 'PE_EQU', datacenterName: '设备', idePreSym: 'equals', sortOrder: 1, enabled: true },
        attributes: []
      }]
    });
  }
  if (url.includes('/nominal-diameters')) {
    return json({ ruleSetId: 'default-excel-bootstrap', revision: 1, items: [{ dnIn: '24', dnMm: '600', preferReverse: true, sortOrder: 1, enabled: true }] });
  }
  if (url.includes('/dq-materials')) {
    return json({
      ruleSetId: 'default-excel-bootstrap',
      revision: 1,
      total: 1,
      page: 1,
      limit: 50,
      items: [{ itemId: 'dq-00001', catrName: '/ACP1000-LS-1-2', code: 'CFL00005', name: '小螺栓', unit: '套', count: '2', level: 'QA2', sortOrder: 1, enabled: true }]
    });
  }
  return json({});
}

beforeEach(() => {
  localStorage.clear();
  history.replaceState(null, '', '/');
  sent = [];
  answer = defaultAnswer;
  vi.stubGlobal('fetch', async (url: string, o?: RequestInit) => { sent.push({ url, o: o || {} }); return answer(url, o || {}); });
  setActivePinia(createPinia());
});

afterEach(() => {
  vi.unstubAllGlobals();
});

const settle = async () => { for (let i = 0; i < 20; i++) await Promise.resolve(); };

describe('metaRulesStore', () => {
  it('进页加载状态、类目和公称直径，并支持非默认站点路由与切站点重置', async () => {
    const fleet = useFleetStore();
    const store = useMetaRulesStore();
    store.enter();
    await settle();
    expect(store.selectedSetId).toBe('default-excel-bootstrap');
    expect(store.classes.length).toBe(1);
    expect(store.nominalDiameters.length).toBe(1);
    expect(sent.some((s) => s.url === '/v1/meta-rules/state')).toBe(true);

    fleet.curSite = 'alpha';
    store.resetForTarget();
    expect(store.selectedSetId).toBe('');
    expect(store.classes.length).toBe(0);

    store.enter();
    await settle();
    expect(sent.some((s) => s.url === '/v1/sites/alpha/meta-rules/state')).toBe(true);
  });

  it('rs-server 503 离线进入 offlineReason，409 版本冲突弹警告并重读状态', async () => {
    const ui = useUiStore();
    const store = useMetaRulesStore();
    answer = () => json({ error: 'rs_server_offline', message: 'rs-server 未运行' }, 503);
    await store.loadState();
    expect(store.offlineReason).toContain('rs-server 未运行');

    answer = (url) => {
      if (url.includes('/classes/PUMP')) return json({ error: 'revision_conflict', message: '版本冲突' }, 409);
      return defaultAnswer(url);
    };
    await store.loadState();
    const ok = await store.upsertClass('PUMP', { internalName: '泵', datacenterCode: 'PE_PUMP', datacenterName: '泵', idePreSym: 'equals' });
    await settle();
    expect(ok).toBe(false);
    expect(ui.toasts.some((t) => t.kind === 'warn' && t.text.includes('冲突'))).toBe(true);
  });

  it('两步导入：preview 与 apply 均走二进制 apiUpload', async () => {
    const store = useMetaRulesStore();
    await store.loadState();
    store.importKind = 'dn';
    answer = (url) => {
      if (url.includes('import-dn') && url.includes('mode=preview')) {
        return json({ mode: 'preview', report: { classCount: 0, attrCount: 0, dnCount: 2, skippedRows: [], warnings: [] } });
      }
      if (url.includes('import-dn') && url.includes('mode=apply')) {
        return json({ mode: 'apply', meta: defaultState('default-excel-bootstrap', 2).ruleSets[0].meta, report: { classCount: 0, attrCount: 0, dnCount: 2, skippedRows: [], warnings: [] } });
      }
      return defaultAnswer(url);
    };
    const bytes = new TextEncoder().encode('1/2 15\n2 50\n');
    await store.previewImport('dn.txt', bytes);
    expect(store.importPreview?.dnCount).toBe(2);
    const applied = await store.applyImport();
    expect(applied).toBe(true);
    const previewCall = sent.find((s) => s.url.includes('import-dn') && s.url.includes('mode=preview'));
    const applyCall = sent.find((s) => s.url.includes('import-dn') && s.url.includes('mode=apply'));
    expect(previewCall?.o.method).toBe('PUT');
    expect(applyCall?.o.method).toBe('PUT');
  });

  it('fetchSiteRuleSets 503 不污染当前站点 offlineReason；copyFromSite 切站点时中断且 resetForTarget 清空忙标志', async () => {
    const fleet = useFleetStore();
    const ui = useUiStore();
    const store = useMetaRulesStore();
    await store.loadState();

    answer = () => json({ error: 'rs_server_offline', message: '源站点离线' }, 503);
    const fetched = await store.fetchSiteRuleSets('SiteB');
    expect(fetched.items).toEqual([]);
    expect(fetched.error).toContain('源站点离线');
    expect(store.offlineReason).toBe('');

    let resolveExport!: (val: unknown) => void;
    answer = (url) => {
      if (url.includes('export-bundle')) {
        return new Promise((res) => { resolveExport = res; });
      }
      return defaultAnswer(url);
    };
    const copyPromise = store.copyFromSite('SiteB', 's-b', 'copied', true);
    await settle();
    expect(store.copyBusy).toBe(true);

    fleet.epoch += 1;
    store.resetForTarget();
    expect([store.loading, store.importBusy, store.copyBusy]).toEqual([false, false, false]);

    resolveExport(json({ meta: defaultState('s-b', 1).ruleSets[0].meta, classes: [], attrs: [], nominalDiameters: [] }));
    const res = await copyPromise;
    expect(res).toBeNull();
    expect(sent.some((s) => s.url.includes('import-bundle'))).toBe(false);

    // 切站点后迟到的 export-bundle 503 拒绝不应污染当前站点的 offlineReason / error / toasts
    let rejectExport!: (reason?: unknown) => void;
    answer = (url) => {
      if (url.includes('export-bundle')) {
        return new Promise((_, rej) => { rejectExport = rej; });
      }
      return defaultAnswer(url);
    };
    const lateErrPromise = store.copyFromSite('SiteB', 's-b', 'copied', true);
    await settle();
    fleet.epoch += 1;
    store.resetForTarget();
    rejectExport(Object.assign(new Error('源站点离线'), { status: 503, code: 'rs_server_offline' }));
    const lateRes = await lateErrPromise;
    expect(lateRes).toBeNull();
    expect(store.offlineReason).toBe('');
    expect(store.error).toBe('');
    expect(ui.toasts.length).toBe(0);
  });

  it('电气大宗材料：切页签按需加载、404 兼容老版本、504 超时、保页码、乱序保护与两步 xls 导入', async () => {
    const fleet = useFleetStore();
    const ui = useUiStore();
    const store = useMetaRulesStore();
    await store.loadState();
    expect(sent.some((s) => s.url.includes('/dq-materials'))).toBe(false);

    store.selectTab('dq');
    await settle();
    expect(store.dqSupported).toBe(true);
    expect(store.dqTotal).toBe(1);
    expect(store.dqMaterials[0].itemId).toBe('dq-00001');

    // 单行修改遇到 409 触发警告并刷新状态，且保持当前页码
    store.dqPage = 2;
    answer = (url) => {
      if (url.includes('/dq-materials/dq-00001')) return json({ error: 'revision_conflict', message: '版本冲突' }, 409);
      if (url.includes('/dq-materials') && url.includes('page=2')) {
        return json({ ruleSetId: 'default-excel-bootstrap', revision: 1, total: 55, page: 2, limit: 50, items: [] });
      }
      return defaultAnswer(url);
    };
    const conflictOk = await store.upsertDqMaterial('dq-00001', { catrName: '/ACP1000-LS-1-2', code: 'NEW', sortOrder: 1 });
    await settle();
    expect(conflictOk).toBe(false);
    expect(ui.toasts.some((t) => t.kind === 'warn' && t.text.includes('冲突'))).toBe(true);
    expect(sent.some((s) => s.url.includes('/dq-materials') && s.url.includes('page=2'))).toBe(true);

    // 504 rs_server_timeout 触发警告并刷新，不标记离线；且读接口自身 504 不会无限重入刷新
    let stateTimeoutCount = 0;
    answer = (url) => {
      if (url.includes('import-dq-material')) return json({ error: 'rs_server_timeout', message: 'rs-server 超时' }, 504);
      if (url.includes('/meta-rules/state')) {
        stateTimeoutCount++;
        return json({ error: 'rs_server_timeout', message: '状态超时' }, 504);
      }
      return defaultAnswer(url);
    };
    store.importKind = 'dq';
    store.importFile = { name: 'dq.xls', bytes: new Uint8Array([0xd0, 0xcf]) };
    const timeoutOk = await store.applyImport();
    await settle();
    expect(timeoutOk).toBe(false);
    expect(stateTimeoutCount).toBe(1);
    expect(store.offlineReason).toBe('');
    expect(ui.toasts.some((t) => t.kind === 'warn' && t.text.includes('超时'))).toBe(true);

    // 乱序响应丢弃 + 翻页只使用已提交的 dqAppliedQuery
    let resolveSlow!: (v: unknown) => void;
    let resolveFast!: (v: unknown) => void;
    answer = (url) => {
      if (url.includes('page=1')) return new Promise((r) => { resolveSlow = r; });
      if (url.includes('page=3')) return new Promise((r) => { resolveFast = r; });
      return defaultAnswer(url);
    };
    store.dqQuery = 'UNCOMMITTED_TYPING';
    const pSlow = store.loadDqMaterials(1);
    const pFast = store.loadDqMaterials(3);
    resolveFast(json({ ruleSetId: 'default-excel-bootstrap', revision: 1, total: 150, page: 3, limit: 50, items: [{ itemId: 'fast-item', catrName: '/FAST', sortOrder: 1, enabled: true }] }));
    await pFast;
    resolveSlow(json({ ruleSetId: 'default-excel-bootstrap', revision: 1, total: 150, page: 1, limit: 50, items: [{ itemId: 'slow-item', catrName: '/SLOW', sortOrder: 1, enabled: true }] }));
    await pSlow;
    expect(store.dqMaterials[0].itemId).toBe('fast-item');
    expect(sent.filter((s) => s.url.includes('page=3')).every((s) => !s.url.includes('UNCOMMITTED_TYPING'))).toBe(true);

    // 404 不报错弹窗，只禁用电气大宗材料支持
    const errToastsBefore = ui.toasts.filter((t) => t.kind === 'bad').length;
    answer = (url) => {
      if (url.includes('/dq-materials')) return json({ error: 'not_found', message: 'not found' }, 404);
      return defaultAnswer(url);
    };
    await store.loadDqMaterials(1);
    expect(store.dqSupported).toBe(false);
    expect(store.error).toBe('');
    expect(ui.toasts.filter((t) => t.kind === 'bad').length).toBe(errToastsBefore);

    // 两步 import-dq-material 走二进制 PUT
    store.dqSupported = true;
    store.importKind = 'dq';
    answer = (url) => {
      if (url.includes('import-dq-material') && url.includes('mode=preview')) {
        return json({ mode: 'preview', report: { classCount: 0, attrCount: 0, dnCount: 0, dqMaterialCount: 1485, dqEmptyCodeCount: 37, dqExprCountRows: 816, skippedRows: [], warnings: [] } });
      }
      if (url.includes('import-dq-material') && url.includes('mode=apply')) {
        return json({ mode: 'apply', meta: defaultState('default-excel-bootstrap', 2).ruleSets[0].meta, report: { classCount: 0, attrCount: 0, dnCount: 0, dqMaterialCount: 1485, skippedRows: [], warnings: [] } });
      }
      return defaultAnswer(url);
    };
    await store.previewImport('dq.xls', new Uint8Array([0xd0, 0xcf, 0x11, 0xe0]));
    expect(store.importPreview?.dqMaterialCount).toBe(1485);
    const applied = await store.applyImport();
    expect(applied).toBe(true);
    expect(sent.some((s) => s.url.includes('import-dq-material') && s.url.includes('mode=apply') && s.o.method === 'PUT')).toBe(true);

    fleet.curSite = 'SiteB';
    store.resetForTarget();
    expect(store.dqMaterials.length).toBe(0);
    expect(store.dqTotal).toBe(0);
    expect(store.dqQuery).toBe('');
    expect(store.dqAppliedQuery).toBe('');
    expect(store.dqSupported).toBe(true);
  });
});
