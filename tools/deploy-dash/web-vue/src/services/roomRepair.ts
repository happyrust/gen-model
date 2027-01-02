import { auditSummary, depthProbes, matchProbe, maxDepth, panelEvidence, type RepairEvidence, type Rule } from '../domain/roomRepair';
import type { GuideRoom } from '../domain/deployment';
import { api } from './apiClient';

interface RepairInput {
  rows: GuideRoom[];
  rule?: Rule;
  problems: unknown;
  generation: string;
  selected: number[];
  memberIssue: string;
}

// 只读。失败时仅跳过相应来源，不记录原始日志、预览名称、接口错误或路径。
export async function collectRepairEvidence(input: RepairInput, signal: AbortSignal): Promise<RepairEvidence> {
  const { rows, rule, selected, problems, generation, memberIssue } = input;
  const evidence: RepairEvidence = { panels: panelEvidence(rows, problems), depth: new Map(), audit: '', notes: [] };
  const options = { silentAuth: true, signal };
  async function logs() {
    if (!rows.some(r => r.missing_panel_refnos?.some(id => !evidence.panels.has(id)))) return;
    try {
      const data = await api('/v1/logs?source=backend&max=5000', options);
      if (data.source !== 'backend' || data.more || !Array.isArray(data.lines)) throw new Error();
      for (const [id, finding] of panelEvidence(rows, data.lines, true)) {
        if (!evidence.panels.has(id)) evidence.panels.set(id, finding);
      }
    } catch {
      evidence.notes.push('未取得近期后端日志，请按面板编号核对。');
    }
  }
  async function preview() {
    const targets = rows.filter(row => row.panel_count === 0);
    if (!targets.length) return;
    if (rule?.panel_depth === maxDepth) {
      evidence.notes.push('当前已搜索到 8 层，请检查源模型的房间节点和边界面板。');
      return;
    }
    const batches = depthProbes(targets, rule);
    if (!batches.length) {
      evidence.notes.push('缺少有效的生效规则或房间名称，无法试算搜索层数。');
      return;
    }
    // 每批都需要扫描工程，串行处理，离开向导时不继续发起后续扫描。
    for (const batch of batches) {
      if (signal.aborted) return;
      try {
        const data = await api('/v1/config/rooms/preview', { ...options, method: 'POST', body: JSON.stringify(batch.body) });
        for (const [id, n] of matchProbe(batch, data)) evidence.depth.set(id, n);
      } catch {
        evidence.notes.push('规则试算中断，已保留取得的结果。请稍后复查。');
        return;
      }
    }
    if (evidence.depth.size < targets.length) evidence.notes.push('部分房间未能与预览样本一一匹配，需单独核对。');
  }
  async function audit() {
    if (!selected.length) return;
    if (memberIssue) { evidence.audit = memberIssue; return; }
    try {
      evidence.audit = auditSummary(await api('/v1/rooms/audit', options), generation, selected);
    } catch {
      evidence.audit = '暂时无法读取计算复核结果，请到房间页复核。';
    }
  }
  await Promise.all([logs(), preview(), audit()]);
  return evidence;
}
