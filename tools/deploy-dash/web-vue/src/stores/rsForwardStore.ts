// rs-server `/forward` 测试人员、专业、角色状态管理：自动随状态刷新加载列表，切目标时重置与记忆恢复。
import { defineStore } from 'pinia';
import { computed, ref, shallowRef } from 'vue';
import {
  DEFAULT_RS_FORWARD_MAJOR,
  DEFAULT_RS_FORWARD_ROLE,
  RS_FORWARD_MAJORS,
  RS_FORWARD_ROLES,
  buildRsForwardUrl,
  type RsForwardUser
} from '../domain/rsForward';
import { api, isStale, type ApiData, type ApiError } from '../services/apiClient';
import { useFleetStore } from './fleetStore';
import { RS_FORWARD_KEY_PREFIX } from './storageKeys';

interface SavedSelection {
  code: string;
  major: string;
  role: string;
}

const VALID_MAJORS = new Set(RS_FORWARD_MAJORS.map((m) => m.value));
const VALID_ROLES = new Set(RS_FORWARD_ROLES.map((r) => r.value));

export const useRsForwardStore = defineStore('rsForward', () => {
  const fleet = useFleetStore();

  const users = shallowRef<RsForwardUser[]>([]);
  const source = ref('');
  const fallbackReason = ref('');
  const loading = ref(false);
  const loaded = ref(false);
  const error = ref('');
  const unsupported = ref(false);
  const authBlocked = ref(false);
  const selectedCode = ref('');
  const major = ref(DEFAULT_RS_FORWARD_MAJOR);
  const role = ref(DEFAULT_RS_FORWARD_ROLE);

  let lastRsState = '';
  let reqSeq = 0;

  const storeKey = (): string => `${RS_FORWARD_KEY_PREFIX}${fleet.activeBase || 'local'}|${fleet.curSite || ''}`;

  function loadSelection(): void {
    let raw: string | null = null;
    try { raw = localStorage.getItem(storeKey()); } catch (_) { raw = null; }
    if (!raw) {
      selectedCode.value = '';
      major.value = DEFAULT_RS_FORWARD_MAJOR;
      role.value = DEFAULT_RS_FORWARD_ROLE;
      return;
    }
    try {
      const parsed = JSON.parse(raw) as Partial<SavedSelection>;
      selectedCode.value = typeof parsed.code === 'string' ? parsed.code : '';
      major.value = typeof parsed.major === 'string' && VALID_MAJORS.has(parsed.major) ? parsed.major : DEFAULT_RS_FORWARD_MAJOR;
      role.value = typeof parsed.role === 'string' && VALID_ROLES.has(parsed.role) ? parsed.role : DEFAULT_RS_FORWARD_ROLE;
    } catch (_) {
      selectedCode.value = '';
      major.value = DEFAULT_RS_FORWARD_MAJOR;
      role.value = DEFAULT_RS_FORWARD_ROLE;
    }
  }

  function saveSelection(): void {
    try {
      const payload: SavedSelection = { code: selectedCode.value, major: major.value, role: role.value };
      localStorage.setItem(storeKey(), JSON.stringify(payload));
    } catch (_) {
      // 隐私模式或存储受限时不阻塞使用
    }
  }

  loadSelection();

  function setSelectedCode(code: string): void {
    selectedCode.value = code;
    saveSelection();
  }

  function setMajor(next: string): void {
    major.value = VALID_MAJORS.has(next) ? next : DEFAULT_RS_FORWARD_MAJOR;
    saveSelection();
  }

  function setRole(next: string): void {
    role.value = VALID_ROLES.has(next) ? next : DEFAULT_RS_FORWARD_ROLE;
    saveSelection();
  }

  const selectedUser = computed<RsForwardUser | null>(() => {
    const code = selectedCode.value;
    if (!code) return null;
    return users.value.find((u) => u.code === code) || null;
  });

  async function loadUsers(manual = false): Promise<void> {
    if (loading.value && !manual) return;
    if (manual) authBlocked.value = false;
    const seq = ++reqSeq;
    loading.value = true;
    error.value = '';
    try {
      const res = await api('/v1/rs-server/users', { silentAuth: !manual });
      if (seq !== reqSeq) return;
      users.value = Array.isArray(res && res.users) ? (res.users as RsForwardUser[]) : [];
      source.value = typeof (res && res.source) === 'string' ? res.source : '';
      fallbackReason.value = typeof (res && res.fallbackReason) === 'string' ? res.fallbackReason : '';
      loaded.value = true;
      unsupported.value = false;
      authBlocked.value = false;
      error.value = '';
    } catch (e) {
      if (isStale(e) || seq !== reqSeq) return;
      const err = e as ApiError;
      if (err && err.status === 401) {
        authBlocked.value = true;
        error.value = '需要访问令牌后才能读取测试人员';
        return;
      }
      if (err && (err.status === 404 || err.status === 501 || err.code === 'rs_server_users_unsupported')) {
        unsupported.value = true;
        loaded.value = true;
        error.value = err.message || '当前站点 rs-server 尚未升级，暂不支持读取测试人员';
        return;
      }
      if (err && err.status === 503) {
        error.value = err.message || 'rs-server 未运行或无法连接';
        return;
      }
      error.value = (err && err.message) || '读取测试人员失败';
    } finally {
      if (seq === reqSeq) loading.value = false;
    }
  }

  /** 跟随 /v1/status 变化：rs-server 就绪后自动加载一次人员列表；掉线后恢复就绪允许重拉。 */
  function syncFromStatus(st: ApiData | null): void {
    const rs = ((st && st.services) || []).find((s: ApiData) => s.name === 'rs_server');
    if (!rs || rs.enabled === false || rs.state === 'disabled') {
      lastRsState = 'disabled';
      return;
    }
    const state = String(rs.state || '');
    const becameOk = state === 'ok' && lastRsState !== 'ok';
    lastRsState = state;
    if (state === 'ok' && !authBlocked.value && (becameOk || (!loaded.value && !loading.value && !unsupported.value))) {
      void loadUsers(false);
    }
  }

  function resolveRsUrl(baseUrl: string): string {
    return buildRsForwardUrl(baseUrl, selectedUser.value, major.value, role.value);
  }

  function resetLoadState(): void {
    reqSeq++;
    loading.value = false;
    loaded.value = false;
    error.value = '';
    unsupported.value = false;
    authBlocked.value = false;
    lastRsState = '';
  }

  function resetForTarget(): void {
    users.value = [];
    source.value = '';
    fallbackReason.value = '';
    resetLoadState();
    loadSelection();
  }

  fleet.onTargetSwitch({
    resetForTarget
  });

  return {
    users,
    source,
    fallbackReason,
    loading,
    loaded,
    error,
    unsupported,
    selectedCode,
    major,
    role,
    selectedUser,
    setSelectedCode,
    setMajor,
    setRole,
    loadUsers,
    syncFromStatus,
    resolveRsUrl,
    resetLoadState,
    resetForTarget
  };
});
