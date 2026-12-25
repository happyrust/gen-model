import { previewRooms, type GuideRoom } from './deployment';
import { fmtGb } from './core.js';
import { qBars } from './queue.js';

interface Library {
  dbnum: number;
  initialized: boolean;
  file_size?: number | null;
  pieces?: number | null;
  name?: string;
  db_type?: string;
  kind?: string;
}

interface DesignTask {
  dbnum: number;
  phase: string;
  state: string;
  progress?: { units_done?: number; units_total?: number };
}

// 首次入库也可能显示为增量。只根据设计阶段和队列状态判断同库是否已有任务。
export function designTasks(rows: DesignTask[] | undefined) {
  const tasks = new Map<number, string>();
  if (Array.isArray(rows)) for (const row of rows) {
    if (row.phase !== 'design' || !Number.isSafeInteger(row.dbnum) || row.dbnum <= 0) continue;
    if (row.state === 'running') {
      const units = qBars(row.progress).units;
      tasks.set(row.dbnum, '正在生成' + (units ? ' · ' + units.text : ''));
    } else if (row.state === 'queued' && !tasks.has(row.dbnum)) tasks.set(row.dbnum, '已排队');
  }
  return tasks;
}

export function recommendLibraries(design: Library[], rooms: GuideRoom[], owed: number[] | null, problems: Set<number>,
  tasks = new Map<number, string>()) {
  const excluded = new Set([...(owed || []), ...problems]);
  const eligible = design.filter(d => Number.isSafeInteger(d.dbnum) && d.dbnum > 0 && !excluded.has(d.dbnum));
  // 只按实际关联构件所在的库推荐。先找可以复用的，再尝试需要生成的库。
  if (Array.isArray(owed)) {
    const existing = eligible.filter(d => !tasks.has(d.dbnum) && d.initialized && d.pieces !== 0).map(d => d.dbnum);
    const [hit] = previewRooms(rooms, existing);
    if (hit) return {
      ids: hit.dbnums.slice(0, 2),
      reason: '可复用已生成模型，房间 ' + (hit.room.room_num || hit.room.refno) + ' 有这些库的关联构件。'
    };
  }
  const candidates = eligible.filter(d => !d.initialized && (d.db_type || d.kind || 'DESI').trim().toUpperCase() === 'DESI');
  const running = eligible.filter(d => tasks.has(d.dbnum)).map(d => d.dbnum);
  const [linked] = previewRooms(rooms, running);
  const roomDbs = new Set(rooms.filter(r => r.panel_count).map(r => r.dbnum));
  const pending = linked?.dbnums[0] ?? running.find(id => roomDbs.has(id));
  if (pending) return {
    ids: [pending],
    reason: '库 ' + pending + ' ' + tasks.get(pending) + '。' +
      (linked ? '已查到房间关联构件。' : '该库有房间记录，构件归属尚未确认。') + '选用后无需重复提交，完成后会自动核对。'
  };
  const size = (d: Library) => d.file_size && d.file_size > 0 ? d.file_size : Infinity;
  const [small] = candidates.filter(d => !tasks.has(d.dbnum) && !/(?:^|[/、\s])templates?(?:[/、\s]|$)/i.test(d.name || ''))
    .sort((a, b) => size(a) - size(b) || a.dbnum - b.dbnum);
  if (small) return {
    ids: [small.dbnum],
    reason: (isFinite(size(small)) ? '优先试用文件较小的待生成库。' : '文件大小未知，按库号选择一个待生成库。') +
      '房间关联尚未确认，生成后可能需要换库。'
  };
  return { ids: [], reason: '暂时找不到可推荐的库。请核对房间归属和生成状态，或手动选库。' };
}

export type DirectoryState = 'checking' | 'readable' | 'missing' | 'denied' | 'unknown';
interface Environment {
  host?: { disks?: Array<{role: string; free_gb: number}>; commit_free_gb?: number };
  guard?: { min_disk_free_gb?: number; min_commit_free_gb?: number; abort_commit_free_gb?: number };
  services?: Array<{ enabled?: boolean; state: string; port?: number; reason_code?: string }>;
  sample_health?: { age_ms: number; consecutive_failures: number };
}

export function environmentChecks(status: Environment, directory: DirectoryState, protectedPorts: number[]) {
  const checks: Array<{ label: string; detail: string; tone: 'ok' | 'warn' | 'unknown' }> = [];
  const sample = status.sample_health;
  const stale = sample && (sample.age_ms > 15000 || sample.consecutive_failures > 0);
  const host = stale ? undefined : status.host;
  const disk = host?.disks?.find(d => d.role?.includes('root'));
  const guard = status.guard;
  function resource(label: string, free: number | undefined, threshold: number, action: string) {
    if (free == null || !Number.isFinite(free) || free < 0) {
      checks.push({ label, tone: 'unknown', detail: stale ? '采样已过期，请重新检查' : '等待代理上报' });
      return;
    }
    const low = free < threshold || (label === '部署盘' && free < 10);
    checks.push({ label, tone: low ? 'warn' : 'ok', detail: fmtGb(free) + ' GB 可用' +
      (threshold > 0 ? '，警戒值 ' + fmtGb(threshold) + ' GB' : '') + (low ? '，' + action : '') });
  }
  resource('部署盘', disk?.free_gb, guard?.min_disk_free_gb || 2, '请清理空间');
  resource('可提交内存', host?.commit_free_gb, Math.max(guard?.min_commit_free_gb || 0, guard?.abort_commit_free_gb || 0) || 4, '可降低预算或错峰运行');
  const detail = { checking: '正在检查…', missing: '目录不存在或路径无效，请核对安装位置', denied: '无法读取，请检查代理权限',
    readable: '可以读取', unknown: '无法核实，请检查目录或代理权限' }[directory];
  checks.push({ label: '部署目录', detail, tone: directory === 'readable' ? 'ok' : directory === 'missing' || directory === 'denied' ? 'warn' : 'unknown' });
  const services = (status.services || []).filter(s => s.enabled !== false && s.state !== 'disabled');
  const seen = new Set<number>();
  const conflicts = new Set<number>();
  for (const s of services) {
    if (!s.port) continue;
    if ((!stale && s.reason_code === 'port_taken') || seen.has(s.port) || protectedPorts.includes(s.port)) conflicts.add(s.port);
    seen.add(s.port);
  }
  const live = services.filter(s => s.state === 'ok').length;
  const complete = services.length > 0 && seen.size === services.length && !stale;
  checks.push({ label: '服务端口',
    tone: conflicts.size ? 'warn' : complete && live === services.length ? 'ok' : 'unknown',
    detail: conflicts.size ? [...conflicts].join('、') + ' 被占用、重复或受保护，请核对设置' :
      !complete ? '等待有效的端口信息' : live === services.length ? live + ' 项服务正在运行' : '配置无重复，未运行的服务将在启动时核对占用' });
  return checks;
}
