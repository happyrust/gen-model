import { depthSummary, describeEvidence } from './roomRepair';
import type { useDeploymentStore } from '../stores/deploymentStore';
import { linkedLibraries, roomDiagnostics, type GuideRoom } from './deployment';

const receiptLabels = {
  idle: '尚未预览', loading: '正在加载', ready: '已显示模型', failed: '加载失败',
  blocked: '窗口被拦截', timeout: '等待超时', closed: '窗口已关闭'
};

const services = new Map([
  ['database', '数据库'], ['backend', '模型后端'], ['rs_server', 'rs-server'], ['frontend', '前端']
]);

// 仅导出单行标识，不透传配置、URL、接口提示或任务日志。
function label(value: unknown): string {
  if (typeof value === 'number' && Number.isSafeInteger(value)) return String(value);
  if (typeof value !== 'string') return '未知';
  const text = value.trim();
  if (!text || /[\\/:=@?#\r\n]|\b(?:\d{1,3}\.){3}\d{1,3}\b/.test(text)) return '未知';
  return text;
}

function roomLabel(room: GuideRoom) {
  return label(room.room_num) + ' (' + label(room.refno) + ')';
}

export function deploymentReport(flow: ReturnType<typeof useDeploymentStore> & { confirmed?: boolean }, now = new Date()): string {
  const { project, draft, panels, quality, preview, receipt } = flow;
  const confirmed = flow.confirmed && flow.opened && receipt.state === 'ready' && receipt.loaded > 0 &&
    !flow.issue && !flow.busy && !flow.loading && !!preview;
  const lines = [
    '项目部署报告',
    '导出时间  ' + now.toISOString(),
    '工程  ' + label(project?.name) + '    代号  ' + label(project?.code) + '    MDB  ' + label(project?.mdb),
    '人工核对  ' + (confirmed ? '已确认抽查模型和在册总数' : '未确认'),
    '',
    '服务就绪  ' + flow.services.filter(s => s.state === 'ok').length + '/' + flow.services.length,
    ...flow.services.map(s => '  ' + (services.get(s.name) || '其他服务') + '  ' + (s.state === 'ok' ? '正常' : '未就绪')),
    ...(flow.resourceNotice ? ['资源提醒  ' + flow.resourceNotice] : []),
    '',
    '所选设计库  ' + draft.selected.length + ' 个'
  ];

  if (flow.syncSummary) lines.push('模型同步  ' + flow.syncSummary);
  if (flow.loginFailed?.length) lines.push('普华登录授权失败，待手动重试  ' + flow.loginFailed.join('、'));
  if (flow.libraryCoverage) lines.push(flow.libraryCoverage);
  const byNumber = new Map(flow.picked.map(d => [d.dbnum, d]));
  const missing = new Set(flow.missing);
  let pieces: number | null = draft.selected.length ? 0 : null;
  for (const id of draft.selected) {
    const d = byNumber.get(id);
    const count = Number.isSafeInteger(d?.pieces) && d.pieces >= 0 ? d.pieces : null;
    const state = !d ? '清单中未找到' : missing.has(id) || d.initialized !== true ? '待生成或核对' : '已初始化';
    lines.push('  ' + id + '  ' + state + '  构件数 ' + (count ?? '未知'));
    if (count === null || pieces === null || !Number.isSafeInteger(pieces + count)) pieces = null;
    else pieces += count;
  }
  lines.push('所选库构件数合计  ' + (pieces ?? '未知'), '', '房间质量');
  if (flow.roomRows.length && !flow.loading) {
    lines.push('在册房间 ' + flow.roomRows.length + ' 间    可预览 ' + flow.previews.length + ' 间');
    const group = (name: string, rows: GuideRoom[]) => {
      lines.push(name + '  ' + rows.length + ' 间' + (rows.length ? '    ' + rows.map(roomLabel).join('、') : ''));
    };
    group('无登记面板', quality.noPanel);
    group('所选库无关联构件', quality.unmatched);
    group('统计未知', quality.unknown);
  } else lines.push('房间清单不可用，数量待核对');
  lines.push('面板就绪  ' + (panels ? panels.ready + '/' + panels.total + '    未就绪 ' + (panels.total - panels.ready) + ' 个' : '未知'));

  if (flow.roomRows.length && !flow.loading) {
    const { groups, panelNote } = roomDiagnostics(quality, flow.roomRows, panels, true);
    if (groups.length || panelNote) lines.push('', '逐项排查（面板问题与构件归属可能涉及同一房间）');
    if (panelNote) lines.push(panelNote);
    const evidence = flow.repairEvidence;
    if (flow.repairComparison) lines.push(flow.repairComparison);
    if (flow.repairLoading) lines.push('只读诊断尚未完成，请稍后重新导出。');
    if (evidence) {
      if (evidence.audit) lines.push(evidence.audit);
      lines.push(...evidence.notes);
    }
    for (const group of groups) {
      lines.push(group.title + '  ' + group.rows.length + ' 间', group.hint);
      if (group.kind === 'rules' && evidence?.depth.size) lines.push(depthSummary(evidence, group.rows.length));
      if (group.kind === 'geometry' || group.kind === 'outside' || group.kind === 'empty' || (group.kind === 'rules' && evidence)) {
        for (const row of group.rows) {
          const finding = evidence && describeEvidence(group.kind, row, evidence);
          const detail = group.kind === 'geometry' ? '未就绪面板 ' + (finding || row.missing_panel_refnos!.map(label).join('、'))
            : group.kind === 'outside' ? '关联库 ' + linkedLibraries(row).join('、') : finding;
          lines.push('  ' + roomLabel(row) + (detail ? '    ' + detail : ''));
        }
      }
    }
  }

  lines.push('', 'Plant UI 抽查', '加载状态  ' + receiptLabels[receipt.state]);
  if (preview) {
    lines.push('目标房间  ' + roomLabel(preview.room) + '    关联库 ' + preview.dbnums.join('、'));
    if (flow.coverage.length) lines.push('该房间未覆盖的库  ' + flow.coverage.join('、'));
  }
  if (receipt.total > 0) lines.push('已显示关联构件  ' + receipt.loaded + '/' + receipt.total);
  if (flow.issue || flow.busy || flow.loading) lines.push('当前检查尚未通过，请返回向导核对。');
  lines.push('抽查结果仅适用于本次预览，全部房间和面板的几何完整性仍需单独核对。');
  return lines.join('\n') + '\n';
}
