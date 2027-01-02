import { computed, onUnmounted, ref, watch } from 'vue';
import { api, isStale, type ApiError } from '../services/apiClient';
import { useFleetStore } from './fleetStore';

interface Task {
  state: string; login: string; kind: string; boot: number; running: boolean; result: string;
  matches: boolean; enabled: boolean; repeat: boolean; valid: boolean; shortcut_conflict: boolean;
}
interface Item {
  service: string; phase: string; attempts: number; reason: string; job: number | null; retry_at: number;
}
interface Boot {
  task: Task; policy: string; pending: boolean; deadline: number | null; boot: number | null;
  issue: string | null; watchdog_save_error: boolean; sites: { name: string; items: Item[] }[];
}
export function useBootStart() {
  const fleet = useFleetStore();
  const capable = computed(() => !!fleet.agentInfo?.caps?.includes('boot_start.v1'));
  const snapshot = ref<Boot | null>(null);
  const error = ref('');
  const busy = ref(false);
  const details = ref(false);
  const guide = ref(false);
  let sequence = 0;
  let poll: ReturnType<typeof setTimeout> | undefined;
  const taskLabels: Record<string, string> = {
    absent: '未注册', disabled: '任务禁用', logon: '仅登录启动', unknown: '任务不可读',
    conflict: '任务指向其他安装目录', mismatch: '任务定义不匹配', configured: '开机任务已配置', unsupported: '不支持',
  };
  const phases: Record<string, string> = {
    waiting: '等待', starting: '启动中', verifying: '核对健康', healthy: '正常',
    disabled: '不参与', cancelled: '已取消', failed: '启动失败', timeout: '已超时',
  };
  const titles: Record<string, string> = { database: '数据库', backend: '后端', rs_server: 'RS Server', frontend: '前端' };
  const rows = computed(() => snapshot.value?.sites.flatMap(s => s.items.map(i => ({ ...i, site: s.name }))) || []);
  const active = computed(() => rows.value.filter(i => i.phase !== 'disabled'));
  const failed = computed(() => active.value.filter(i => ['timeout', 'failed'].includes(i.phase)).length);
  const summary = computed(() => {
    const v = snapshot.value;
    if (!v) return '';
    if (v.issue) return v.issue;
    if (v.task.state === 'conflict' && !v.boot) return '本安装目录不受该任务管理';
    if (v.task.state !== 'configured' && v.policy === 'all-enabled' && !v.boot) return '开机任务需要核对';
    if (!v.boot) return v.policy === 'all-enabled' ? '等待下一次整机启动' : '沿用原有恢复策略';
    const healthy = active.value.filter(i => i.phase === 'healthy').length;
    const cancelled = active.value.filter(i => i.phase === 'cancelled').length;
    const state = v.pending ? '恢复中' : failed.value ? '恢复未完成' : cancelled ? '部分已取消' : '本轮已完成';
    return state + ' · 正常 ' + healthy + ' / ' + active.value.length + (failed.value ? ' · 异常 ' + failed.value : '');
  });
  const stamp = (seconds: number) => new Date(seconds * 1000).toLocaleString('zh-CN', { hour12: false });
  async function load(force = false) {
    if (!capable.value) return;
    clearTimeout(poll);
    const id = ++sequence;
    busy.value = true;
    try {
      const result = await api('/v1/boot-start' + (force ? '?refresh=1' : ''), { site: '', silentAuth: true });
      if (id !== sequence) return;
      snapshot.value = result;
      error.value = '';
    } catch (e) {
      if (id !== sequence || isStale(e)) return;
      snapshot.value = null;
      error.value = (e as ApiError).status === 401 ? '请登录后核对开机任务' : '暂时无法读取开机任务，请重新检查';
    } finally {
      if (id === sequence) {
        busy.value = false;
        poll = setTimeout(() => { void load(); }, snapshot.value?.pending ? 5000 : 60000);
      }
    }
  }
  watch(() => [capable.value, fleet.epoch, fleet.activeBase, fleet.curSite, fleet.getActiveToken()], () => {
    ++sequence;
    clearTimeout(poll);
    snapshot.value = null;
    error.value = '';
    details.value = false;
    guide.value = false;
    busy.value = false;
    void load();
  }, { immediate: true });
  onUnmounted(() => { ++sequence; clearTimeout(poll); });
  return { capable, snapshot, error, busy, details, guide, taskLabels, phases, titles, rows, failed, summary, stamp, load };
}
