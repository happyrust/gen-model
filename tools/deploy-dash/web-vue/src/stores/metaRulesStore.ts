// 「元数据规则」页的状态与操作：各站点独立管理密码本与公称直径映射，增删改查后由 rs-server 热更新生效。
import { defineStore } from 'pinia';
import { computed, ref } from 'vue';
import { api, apiUpload, StaleResponse, type ApiError } from '../services/apiClient';
import { useFleetStore } from './fleetStore';
import { guarded } from './guarded';
import { useUiStore } from './uiStore';

export type RuleSetStatus = 'active' | 'archived' | 'unknown';
export type RuleSourceKind = 'excel_import' | 'manual' | 'cloned' | 'bootstrap' | 'unknown';
export type IdePreSymPolicy = 'plus_plus' | 'equals' | 'skip_inject' | 'unknown';
export type ImportStrategy = 'replace' | 'merge';

export interface RuleSetMeta {
  id: string;
  name: string;
  description: string;
  status: RuleSetStatus;
  revision: number;
  checksumSha256: string;
  sourceKind: RuleSourceKind;
  sourceFilename?: string | null;
  updatedBy: string;
  updatedAt: string;
  dqMaterialSeeded?: boolean;
}

export interface RuleSetSummary {
  meta: RuleSetMeta;
  classCount: number;
  attrCount: number;
  dnCount: number;
  dqMaterialCount?: number;
  isBound: boolean;
}

export interface SiteRuleBinding {
  ruleSetId: string;
  boundRevision: number;
  updatedBy: string;
  updatedAt: string;
}

export interface MetaRulesStateReply {
  binding: SiteRuleBinding | null;
  activeChecksumSha256: string;
  activeLoadedAt: string;
  ruleSets: RuleSetSummary[];
}

export interface CodebookClassRule {
  internalCode: string;
  internalName: string;
  datacenterCode: string;
  datacenterName: string;
  idePreSym: IdePreSymPolicy;
  sortOrder: number;
  enabled: boolean;
}

export interface CodebookAttrRule {
  internalClassCode: string;
  internalAttrCode: string;
  internalAttrName: string;
  datacenterAttrCode: string;
  datacenterAttrName: string;
  sheetName?: string | null;
  sortOrder: number;
  enabled: boolean;
}

export interface ClassWithAttrsItem {
  classRule: CodebookClassRule;
  attributes: CodebookAttrRule[];
}

export interface ClassListReply {
  ruleSetId: string;
  revision: number;
  total: number;
  page: number;
  limit: number;
  items: ClassWithAttrsItem[];
}

export interface NominalDiameterRule {
  dnIn: string;
  dnMm: string;
  preferReverse: boolean;
  sortOrder: number;
  enabled: boolean;
}

export interface NominalDiameterListReply {
  ruleSetId: string;
  revision: number;
  items: NominalDiameterRule[];
}

export interface ImportRowIssue {
  sheet?: string | null;
  rowNumber: number;
  kind: string;
  detail: string;
}

export interface ImportPreviewReport {
  classCount: number;
  attrCount: number;
  dnCount: number;
  dqMaterialCount?: number;
  dqEmptyCodeCount?: number;
  dqExprCountRows?: number;
  skippedRows: ImportRowIssue[];
  warnings: ImportRowIssue[];
}

export interface RuleRevisionSummary {
  ruleSetId: string;
  revision: number;
  action: string;
  summary: string;
  operator: string;
  createdAt: string;
}

export interface DqMaterialRule {
  itemId: string;
  catrName: string;
  standerNum?: string | null;
  code?: string | null;
  name?: string | null;
  desc?: string | null;
  unit?: string | null;
  unitEn?: string | null;
  count?: string | null;
  level?: string | null;
  sortOrder: number;
  enabled: boolean;
}

export interface DqMaterialListReply {
  ruleSetId: string;
  revision: number;
  total: number;
  page: number;
  limit: number;
  items: DqMaterialRule[];
}

export interface RuleBundle {
  meta: RuleSetMeta;
  classes: CodebookClassRule[];
  attrs: CodebookAttrRule[];
  nominalDiameters: NominalDiameterRule[];
  dqMaterials?: DqMaterialRule[];
}

const enc = encodeURIComponent;
const errText = (e: unknown): string => (e instanceof Error ? e.message : String(e));

export const useMetaRulesStore = defineStore('metaRules', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();
  let targetGen = 0;
  let classReqSeq = 0;
  let dnReqSeq = 0;
  let dqReqSeq = 0;

  const state = ref<MetaRulesStateReply | null>(null);
  const selectedSetId = ref('');
  const activeTab = ref<'codebook' | 'dn' | 'dq'>('codebook');
  const loading = ref(false);
  const offlineReason = ref('');
  const error = ref('');
  const dqSupported = ref(true);
  const dqUnsupportedReason = ref('');

  const classQuery = ref('');
  const classPage = ref(1);
  const classLimit = ref(50);
  const classTotal = ref(0);
  const classes = ref<ClassWithAttrsItem[]>([]);
  const expandedClass = ref('');

  const dnQuery = ref('');
  const nominalDiameters = ref<NominalDiameterRule[]>([]);

  const dqQuery = ref('');
  const dqAppliedQuery = ref('');
  const dqPage = ref(1);
  const dqLimit = ref(50);
  const dqTotal = ref(0);
  const dqMaterials = ref<DqMaterialRule[]>([]);

  const revisions = ref<RuleRevisionSummary[]>([]);
  const revisionsOpen = ref(false);

  const importKind = ref<'excel' | 'dn' | 'dq'>('excel');
  const importPreview = ref<ImportPreviewReport | null>(null);
  const importFile = ref<{ name: string; bytes: Uint8Array } | null>(null);
  const importStrategy = ref<ImportStrategy>('replace');
  const importBusy = ref(false);

  const copyBusy = ref(false);

  const selectedSet = computed<RuleSetSummary | null>(() => {
    const sets = state.value?.ruleSets || [];
    return sets.find((s) => s.meta.id === selectedSetId.value) || null;
  });
  const boundSetId = computed<string>(() => state.value?.binding?.ruleSetId || '');
  const isSelectedBound = computed<boolean>(() => !!selectedSetId.value && selectedSetId.value === boundSetId.value);
  const currentRevision = computed<number | undefined>(() => selectedSet.value?.meta.revision);

  const filteredDns = computed<NominalDiameterRule[]>(() => {
    const q = dnQuery.value.trim().toLowerCase();
    if (!q) return nominalDiameters.value;
    return nominalDiameters.value.filter((d) => d.dnIn.toLowerCase().includes(q) || d.dnMm.toLowerCase().includes(q));
  });

  function handleError(e: unknown, fallbackPrefix: string, allowRefresh = true): void {
    const ae = e as ApiError;
    if (ae && (ae.status === 503 || ae.code === 'rs_server_offline')) {
      offlineReason.value = ae.message || '当前站点 rs-server 未运行或无法连接';
      error.value = '';
      return;
    }
    if (ae && (ae.status === 504 || ae.code === 'rs_server_timeout')) {
      const msg = ae.message || '等待 rs-server 响应超时，请稍后刷新确认';
      if (allowRefresh) {
        ui.toast(msg, 'warn');
        void loadState();
      } else {
        error.value = `${fallbackPrefix}：${msg}`;
        ui.toast(error.value, 'warn');
      }
      return;
    }
    if (ae && ae.code === 'revision_conflict') {
      ui.toast('规则库版本已变更（冲突），已重新加载最新规则库', 'warn');
      if (allowRefresh) {
        void loadState();
      }
      return;
    }
    const msg = errText(e);
    error.value = `${fallbackPrefix}：${msg}`;
    ui.toast(error.value, 'bad');
  }

  async function loadClasses(page = classPage.value): Promise<void> {
    const id = selectedSetId.value;
    if (!id) {
      classes.value = [];
      classTotal.value = 0;
      return;
    }
    const seq = ++classReqSeq;
    const gen = targetGen;
    offlineReason.value = '';
    error.value = '';
    await guarded(async () => {
      const qs = new URLSearchParams({
        q: classQuery.value.trim(),
        page: String(Math.max(1, page)),
        limit: String(classLimit.value)
      });
      const reply = (await api(`/v1/meta-rules/sets/${enc(id)}/classes?${qs.toString()}`)) as ClassListReply;
      if (seq !== classReqSeq || gen !== targetGen || selectedSetId.value !== id) return;
      classes.value = reply.items || [];
      classTotal.value = reply.total || 0;
      classPage.value = reply.page || 1;
    }, (e) => handleError(e, '读取类目映射失败', false));
  }

  async function loadNominalDiameters(): Promise<void> {
    const id = selectedSetId.value;
    if (!id) {
      nominalDiameters.value = [];
      return;
    }
    const seq = ++dnReqSeq;
    const gen = targetGen;
    offlineReason.value = '';
    error.value = '';
    await guarded(async () => {
      const reply = (await api(`/v1/meta-rules/sets/${enc(id)}/nominal-diameters`)) as NominalDiameterListReply;
      if (seq !== dnReqSeq || gen !== targetGen || selectedSetId.value !== id) return;
      nominalDiameters.value = reply.items || [];
    }, (e) => handleError(e, '读取公称直径失败', false));
  }

  async function loadDqMaterials(page = dqPage.value): Promise<void> {
    const id = selectedSetId.value;
    if (!id) {
      dqMaterials.value = [];
      dqTotal.value = 0;
      return;
    }
    const seq = ++dqReqSeq;
    const gen = targetGen;
    offlineReason.value = '';
    error.value = '';
    await guarded(async () => {
      const qs = new URLSearchParams({
        q: dqAppliedQuery.value.trim(),
        page: String(Math.max(1, page)),
        limit: String(dqLimit.value)
      });
      const reply = (await api(`/v1/meta-rules/sets/${enc(id)}/dq-materials?${qs.toString()}`)) as DqMaterialListReply;
      if (seq !== dqReqSeq || gen !== targetGen || selectedSetId.value !== id) return;
      dqSupported.value = true;
      dqUnsupportedReason.value = '';
      const items = reply.items || [];
      const total = reply.total || 0;
      const curPage = reply.page || 1;
      const lastPage = Math.max(1, Math.ceil(total / dqLimit.value));
      if (items.length === 0 && curPage > 1 && total > 0 && lastPage < curPage) {
        await loadDqMaterials(lastPage);
        return;
      }
      dqMaterials.value = items;
      dqTotal.value = total;
      dqPage.value = curPage;
    }, (e) => {
      if (seq !== dqReqSeq || gen !== targetGen) return;
      const ae = e as ApiError;
      if (ae && ae.status === 404) {
        dqSupported.value = false;
        dqUnsupportedReason.value = '当前站点 rs-server 尚未升级，暂不支持电气大宗材料规则管理';
        dqMaterials.value = [];
        dqTotal.value = 0;
        dqPage.value = 1;
        return;
      }
      handleError(e, '读取电气大宗材料失败', false);
    });
  }

  async function searchDqMaterials(): Promise<void> {
    if (!dqSupported.value) return;
    dqAppliedQuery.value = dqQuery.value.trim();
    await loadDqMaterials(1);
  }

  function selectTab(tab: 'codebook' | 'dn' | 'dq'): void {
    activeTab.value = tab;
    if (tab === 'dq' && selectedSetId.value && dqSupported.value) {
      offlineReason.value = '';
      error.value = '';
      void loadDqMaterials(dqPage.value);
    }
  }

  async function loadSelectedData(opts: { resetPage?: boolean } = {}): Promise<void> {
    offlineReason.value = '';
    error.value = '';
    const resetPage = opts.resetPage !== false;
    const tasks: Promise<void>[] = [
      loadClasses(resetPage ? 1 : classPage.value),
      loadNominalDiameters()
    ];
    if (activeTab.value === 'dq' && dqSupported.value) {
      tasks.push(loadDqMaterials(resetPage ? 1 : dqPage.value));
    }
    await Promise.all(tasks);
  }

  async function loadState(preferSetId?: string): Promise<void> {
    const gen = targetGen;
    const prevSetId = selectedSetId.value;
    if (!preferSetId) {
      dqSupported.value = true;
      dqUnsupportedReason.value = '';
    }
    loading.value = true;
    await guarded(async () => {
      const s = (await api('/v1/meta-rules/state')) as MetaRulesStateReply;
      if (gen !== targetGen) return;
      state.value = s;
      offlineReason.value = '';
      error.value = '';
      const ids = new Set((s.ruleSets || []).map((r) => r.meta.id));
      const candidate = preferSetId && ids.has(preferSetId)
        ? preferSetId
        : (selectedSetId.value && ids.has(selectedSetId.value)
          ? selectedSetId.value
          : (s.binding?.ruleSetId || s.ruleSets?.[0]?.meta.id || ''));
      const switchedSet = candidate !== prevSetId;
      selectedSetId.value = candidate;
      if (switchedSet) {
        classPage.value = 1;
        dqQuery.value = '';
        dqAppliedQuery.value = '';
        dqPage.value = 1;
        dqMaterials.value = [];
        dqTotal.value = 0;
      }
      if (candidate) {
        await loadSelectedData({ resetPage: switchedSet });
      } else {
        classes.value = [];
        classTotal.value = 0;
        nominalDiameters.value = [];
        dqMaterials.value = [];
        dqTotal.value = 0;
      }
    }, (e) => handleError(e, '读取元数据规则状态失败', false));
    if (gen === targetGen) loading.value = false;
  }

  async function selectRuleSet(id: string): Promise<void> {
    selectedSetId.value = id;
    expandedClass.value = '';
    classPage.value = 1;
    dqQuery.value = '';
    dqAppliedQuery.value = '';
    dqPage.value = 1;
    await loadSelectedData({ resetPage: true });
  }

  async function createRuleSet(name: string, description: string, cloneFrom?: string): Promise<RuleSetMeta | null> {
    let created: RuleSetMeta | null = null;
    await guarded(async () => {
      created = (await api('/v1/meta-rules/sets', {
        method: 'POST',
        body: JSON.stringify({ name, description, cloneFrom: cloneFrom || null })
      })) as RuleSetMeta;
      ui.toast(`已创建规则库「${created.name}」`, 'ok');
      await loadState(created.id);
    }, (e) => handleError(e, '创建规则库失败'));
    return created;
  }

  async function renameRuleSet(id: string, name: string, description: string): Promise<void> {
    await guarded(async () => {
      await api(`/v1/meta-rules/sets/${enc(id)}`, {
        method: 'PATCH',
        body: JSON.stringify({ name, description, expectedRevision: currentRevision.value })
      });
      ui.toast('规则库信息已更新', 'ok');
      await loadState(id);
    }, (e) => handleError(e, '更新规则库失败'));
  }

  async function deleteRuleSet(id: string): Promise<void> {
    const target = state.value?.ruleSets.find((r) => r.meta.id === id);
    const label = target ? target.meta.name : id;
    const ok = await ui.askConfirm({
      title: '删除规则库',
      body: `确定要删除规则库「${label}」吗？该操作不可撤销。`,
      okLabel: '删除',
      danger: true
    });
    if (!ok) return;
    await guarded(async () => {
      await api(`/v1/meta-rules/sets/${enc(id)}`, { method: 'DELETE' });
      ui.toast(`已删除规则库「${label}」`, 'ok');
      await loadState();
    }, (e) => handleError(e, '删除规则库失败'));
  }

  async function bindRuleSet(id: string): Promise<void> {
    await guarded(async () => {
      const targetRev = state.value?.ruleSets.find((r) => r.meta.id === id)?.meta.revision;
      await api('/v1/meta-rules/binding', {
        method: 'PUT',
        body: JSON.stringify({ ruleSetId: id, expectedRevision: targetRev })
      });
      ui.toast('已切换站点生效规则库，rs-server 已热更新', 'ok');
      await loadState(id);
    }, (e) => handleError(e, '绑定规则库失败'));
  }

  async function upsertClass(
    internalCode: string,
    input: { internalName: string; datacenterCode: string; datacenterName: string; idePreSym: IdePreSymPolicy; enabled?: boolean }
  ): Promise<boolean> {
    const id = selectedSetId.value;
    if (!id) return false;
    let saved = false;
    await guarded(async () => {
      await api(`/v1/meta-rules/sets/${enc(id)}/classes/${enc(internalCode)}`, {
        method: 'PUT',
        body: JSON.stringify({ ...input, expectedRevision: currentRevision.value })
      });
      ui.toast(`已保存类目 ${internalCode}`, 'ok');
      await loadState(id);
      saved = true;
    }, (e) => handleError(e, '保存类目失败'));
    return saved;
  }

  async function deleteClass(internalCode: string): Promise<void> {
    const id = selectedSetId.value;
    if (!id) return;
    const ok = await ui.askConfirm({
      title: '删除类目映射',
      body: `确定删除类目「${internalCode}」及其下属属性映射吗？`,
      okLabel: '删除',
      danger: true
    });
    if (!ok) return;
    await guarded(async () => {
      const qs = currentRevision.value !== undefined ? `?expected_revision=${currentRevision.value}` : '';
      await api(`/v1/meta-rules/sets/${enc(id)}/classes/${enc(internalCode)}${qs}`, { method: 'DELETE' });
      ui.toast(`已删除类目 ${internalCode}`, 'ok');
      await loadState(id);
    }, (e) => handleError(e, '删除类目失败'));
  }

  async function upsertAttr(
    internalCode: string,
    attrCode: string,
    input: { internalAttrName: string; datacenterAttrCode: string; datacenterAttrName: string; sheetName?: string | null; enabled?: boolean }
  ): Promise<boolean> {
    const id = selectedSetId.value;
    if (!id) return false;
    let saved = false;
    await guarded(async () => {
      await api(`/v1/meta-rules/sets/${enc(id)}/classes/${enc(internalCode)}/attrs/${enc(attrCode)}`, {
        method: 'PUT',
        body: JSON.stringify({ ...input, expectedRevision: currentRevision.value })
      });
      ui.toast(`已保存属性 ${internalCode}.${attrCode}`, 'ok');
      expandedClass.value = internalCode;
      await loadState(id);
      saved = true;
    }, (e) => handleError(e, '保存属性失败'));
    return saved;
  }

  async function deleteAttr(internalCode: string, attrCode: string): Promise<void> {
    const id = selectedSetId.value;
    if (!id) return;
    const ok = await ui.askConfirm({
      title: '删除属性映射',
      body: `确定删除属性「${internalCode}.${attrCode}」吗？`,
      okLabel: '删除',
      danger: true
    });
    if (!ok) return;
    await guarded(async () => {
      const qs = currentRevision.value !== undefined ? `?expected_revision=${currentRevision.value}` : '';
      await api(`/v1/meta-rules/sets/${enc(id)}/classes/${enc(internalCode)}/attrs/${enc(attrCode)}${qs}`, { method: 'DELETE' });
      ui.toast(`已删除属性 ${internalCode}.${attrCode}`, 'ok');
      await loadState(id);
    }, (e) => handleError(e, '删除属性失败'));
  }

  async function upsertNominalDiameter(input: { dnIn: string; dnMm: string; preferReverse: boolean; enabled?: boolean }): Promise<boolean> {
    const id = selectedSetId.value;
    if (!id) return false;
    let saved = false;
    await guarded(async () => {
      await api(`/v1/meta-rules/sets/${enc(id)}/nominal-diameters`, {
        method: 'PUT',
        body: JSON.stringify({ ...input, expectedRevision: currentRevision.value })
      });
      ui.toast(`已保存公称直径 ${input.dnIn}" → ${input.dnMm} mm`, 'ok');
      await loadState(id);
      saved = true;
    }, (e) => handleError(e, '保存公称直径失败'));
    return saved;
  }

  async function deleteNominalDiameter(dnIn: string): Promise<void> {
    const id = selectedSetId.value;
    if (!id) return;
    const ok = await ui.askConfirm({
      title: '删除公称直径',
      body: `确定删除英寸口径「${dnIn}」吗？`,
      okLabel: '删除',
      danger: true
    });
    if (!ok) return;
    await guarded(async () => {
      const qs = new URLSearchParams({ dn_in: dnIn });
      if (currentRevision.value !== undefined) qs.set('expected_revision', String(currentRevision.value));
      await api(`/v1/meta-rules/sets/${enc(id)}/nominal-diameters?${qs.toString()}`, { method: 'DELETE' });
      ui.toast(`已删除公称直径 ${dnIn}`, 'ok');
      await loadState(id);
    }, (e) => handleError(e, '删除公称直径失败'));
  }

  async function upsertDqMaterial(
    itemId: string,
    input: {
      catrName: string;
      standerNum?: string | null;
      code?: string | null;
      name?: string | null;
      desc?: string | null;
      unit?: string | null;
      unitEn?: string | null;
      count?: string | null;
      level?: string | null;
      sortOrder?: number;
      enabled?: boolean;
    }
  ): Promise<boolean> {
    const id = selectedSetId.value;
    if (!id) return false;
    let saved = false;
    await guarded(async () => {
      await api(`/v1/meta-rules/sets/${enc(id)}/dq-materials/${enc(itemId)}`, {
        method: 'PUT',
        body: JSON.stringify({ ...input, expectedRevision: currentRevision.value })
      });
      ui.toast(`已保存电气材料 ${input.catrName}`, 'ok');
      await loadState(id);
      saved = true;
    }, (e) => handleError(e, '保存电气材料失败'));
    return saved;
  }

  async function deleteDqMaterial(itemId: string): Promise<void> {
    const id = selectedSetId.value;
    if (!id) return;
    const ok = await ui.askConfirm({
      title: '删除电气大宗材料',
      body: `确定删除材料条目「${itemId}」吗？`,
      okLabel: '删除',
      danger: true
    });
    if (!ok) return;
    await guarded(async () => {
      const qs = currentRevision.value !== undefined ? `?expected_revision=${currentRevision.value}` : '';
      await api(`/v1/meta-rules/sets/${enc(id)}/dq-materials/${enc(itemId)}${qs}`, { method: 'DELETE' });
      ui.toast(`已删除电气材料 ${itemId}`, 'ok');
      await loadState(id);
    }, (e) => handleError(e, '删除电气材料失败'));
  }

  function importEndpoint(): string {
    if (importKind.value === 'excel') return 'import-excel';
    if (importKind.value === 'dq') return 'import-dq-material';
    return 'import-dn';
  }

  function openImport(kind: 'excel' | 'dn' | 'dq'): void {
    importKind.value = kind;
    importPreview.value = null;
    importFile.value = null;
    importStrategy.value = 'replace';
    ui.showModal('mr-import-modal');
  }

  function closeImport(): void {
    ui.hideModal('mr-import-modal');
  }

  async function previewImport(fileName: string, bytes: Uint8Array): Promise<void> {
    const id = selectedSetId.value;
    if (!id) return;
    const gen = targetGen;
    importFile.value = { name: fileName, bytes };
    importPreview.value = null;
    importBusy.value = true;
    const endpoint = importEndpoint();
    await guarded(async () => {
      const qs = new URLSearchParams({ mode: 'preview', strategy: importStrategy.value, filename: fileName });
      const res = (await apiUpload(`/v1/meta-rules/sets/${enc(id)}/${endpoint}?${qs.toString()}`, bytes)) as { report: ImportPreviewReport };
      importPreview.value = res.report;
    }, (e) => handleError(e, '预览导入失败'));
    if (gen === targetGen) importBusy.value = false;
  }

  async function applyImport(): Promise<boolean> {
    const id = selectedSetId.value;
    const file = importFile.value;
    if (!id || !file) return false;
    const gen = targetGen;
    importBusy.value = true;
    let applied = false;
    const endpoint = importEndpoint();
    await guarded(async () => {
      const qs = new URLSearchParams({ mode: 'apply', strategy: importStrategy.value, filename: file.name });
      if (currentRevision.value !== undefined) qs.set('expected_revision', String(currentRevision.value));
      await apiUpload(`/v1/meta-rules/sets/${enc(id)}/${endpoint}?${qs.toString()}`, file.bytes);
      ui.toast(`导入完成：已更新规则库「${selectedSet.value?.meta.name || id}」`, 'ok');
      closeImport();
      await loadState(id);
      applied = true;
    }, (e) => handleError(e, '确认导入失败'));
    if (gen === targetGen) importBusy.value = false;
    return applied;
  }

  async function loadRevisions(): Promise<void> {
    const id = selectedSetId.value;
    if (!id) {
      revisions.value = [];
      return;
    }
    await guarded(async () => {
      revisions.value = (await api(`/v1/meta-rules/sets/${enc(id)}/revisions`)) as RuleRevisionSummary[];
    }, (e) => handleError(e, '读取版本历史失败'));
  }

  function openRevisions(): void {
    revisionsOpen.value = true;
    void loadRevisions();
  }

  function closeRevisions(): void {
    revisionsOpen.value = false;
  }

  async function rollbackTo(targetRevision: number): Promise<void> {
    const id = selectedSetId.value;
    if (!id) return;
    const ok = await ui.askConfirm({
      title: '回滚规则版本',
      body: `确定把当前规则库回滚到修订版本 rev ${targetRevision} 吗？`,
      okLabel: '回滚',
      danger: true
    });
    if (!ok) return;
    await guarded(async () => {
      await api(`/v1/meta-rules/sets/${enc(id)}/rollback`, {
        method: 'POST',
        body: JSON.stringify({ targetRevision, expectedRevision: currentRevision.value })
      });
      ui.toast(`已回滚到 rev ${targetRevision}`, 'ok');
      await loadState(id);
      await loadRevisions();
    }, (e) => handleError(e, '回滚失败'));
  }

  function openCopyFromSite(): void {
    ui.showModal('mr-copy-site-modal');
  }

  function closeCopyFromSite(): void {
    ui.hideModal('mr-copy-site-modal');
  }

  async function fetchSiteRuleSets(sourceSite: string): Promise<{ items: RuleSetSummary[]; error: string }> {
    try {
      const s = (await api('/v1/meta-rules/state', { site: sourceSite }, { bind: false })) as MetaRulesStateReply;
      return { items: s.ruleSets || [], error: '' };
    } catch (e) {
      return { items: [], error: errText(e) };
    }
  }

  async function copyFromSite(sourceSite: string, sourceSetId: string, nameOverride: string, bindAfter: boolean): Promise<RuleSetMeta | null> {
    const gen = targetGen;
    const startEpoch = fleet.epoch;
    copyBusy.value = true;
    let imported: RuleSetMeta | null = null;
    await guarded(async () => {
      const bundle = (await api(`/v1/meta-rules/sets/${enc(sourceSetId)}/export-bundle`, { site: sourceSite }, { bind: false })) as RuleBundle;
      if (fleet.epoch !== startEpoch || gen !== targetGen) throw new StaleResponse();
      imported = (await api('/v1/meta-rules/sets/import-bundle', {
        method: 'POST',
        body: JSON.stringify({ bundle, nameOverride: nameOverride.trim() || null })
      })) as RuleSetMeta;
      if (bindAfter && imported) {
        await api('/v1/meta-rules/binding', {
          method: 'PUT',
          body: JSON.stringify({ ruleSetId: imported.id, expectedRevision: imported.revision })
        });
      }
      ui.toast(`已从站点「${sourceSite || '默认站点'}」复制规则库「${imported.name}」`, 'ok');
      closeCopyFromSite();
      await loadState(imported.id);
    }, (e) => {
      if (fleet.epoch !== startEpoch || gen !== targetGen) return;
      handleError(e, '从其他站点复制规则库失败');
    });
    if (gen === targetGen) copyBusy.value = false;
    return imported;
  }

  function enter(): void {
    void loadState();
  }

  function resetForTarget(): void {
    targetGen++;
    classReqSeq++;
    dnReqSeq++;
    dqReqSeq++;
    ui.hideModal('mr-import-modal');
    ui.hideModal('mr-copy-site-modal');
    loading.value = false;
    importBusy.value = false;
    copyBusy.value = false;
    state.value = null;
    selectedSetId.value = '';
    offlineReason.value = '';
    error.value = '';
    dqSupported.value = true;
    dqUnsupportedReason.value = '';
    classQuery.value = '';
    classPage.value = 1;
    classTotal.value = 0;
    classes.value = [];
    expandedClass.value = '';
    dnQuery.value = '';
    nominalDiameters.value = [];
    dqQuery.value = '';
    dqAppliedQuery.value = '';
    dqPage.value = 1;
    dqTotal.value = 0;
    dqMaterials.value = [];
    revisions.value = [];
    revisionsOpen.value = false;
    importPreview.value = null;
    importFile.value = null;
  }

  function afterSwitch(): void {
    if (ui.curView === 'meta-rules') enter();
  }

  return {
    state,
    selectedSetId,
    activeTab,
    loading,
    offlineReason,
    error,
    dqSupported,
    dqUnsupportedReason,
    classQuery,
    classPage,
    classLimit,
    classTotal,
    classes,
    expandedClass,
    dnQuery,
    nominalDiameters,
    dqQuery,
    dqAppliedQuery,
    dqPage,
    dqLimit,
    dqTotal,
    dqMaterials,
    revisions,
    revisionsOpen,
    importKind,
    importPreview,
    importFile,
    importStrategy,
    importBusy,
    copyBusy,
    selectedSet,
    boundSetId,
    isSelectedBound,
    currentRevision,
    filteredDns,
    enter,
    selectTab,
    loadState,
    selectRuleSet,
    loadClasses,
    loadNominalDiameters,
    loadDqMaterials,
    searchDqMaterials,
    loadRevisions,
    createRuleSet,
    renameRuleSet,
    deleteRuleSet,
    bindRuleSet,
    upsertClass,
    deleteClass,
    upsertAttr,
    deleteAttr,
    upsertNominalDiameter,
    deleteNominalDiameter,
    upsertDqMaterial,
    deleteDqMaterial,
    openImport,
    closeImport,
    previewImport,
    applyImport,
    openRevisions,
    closeRevisions,
    rollbackTo,
    openCopyFromSite,
    closeCopyFromSite,
    fetchSiteRuleSets,
    copyFromSite,
    resetForTarget,
    afterSwitch
  };
});
