export interface GuideRoom {
  refno: string;
  room_num: string;
  name: string;
  dbnum?: number | null;
  panel_count: number | null;
  panel_refnos?: string[];
  missing_panel_refnos?: string[];
  member_count?: number | null;
  member_counts_by_dbnum?: Record<string, number>;
}

// 空映射表示已确认没有构件，缺字段、非法值或总数不一致均为统计未知。
export function knownCounts(room: GuideRoom) {
  const byLibrary = room.member_counts_by_dbnum;
  if (!byLibrary || typeof byLibrary !== 'object' || Array.isArray(byLibrary)) return false;
  let total = 0;
  for (const [key, n] of Object.entries(byLibrary)) {
    if (!/^[1-9]\d*$/.test(key) || Number(key) > 0xffffffff || !Number.isSafeInteger(n) || n < 0) return false;
    total += n;
  }
  return room.member_count === undefined || room.member_count === null || total === room.member_count;
}

export function previewRooms(rows: GuideRoom[], selected: number[]) {
  const scope = new Set(selected.map(String));
  return rows.flatMap(room => {
    if (!knownCounts(room) || !room.panel_count || room.panel_count < 1 || !/^\d+_\d+$/.test(room.refno)) return [];
    const matched = Object.entries(room.member_counts_by_dbnum || {})
      .filter(([id, n]) => scope.has(id) && Number.isSafeInteger(n) && n > 0);
    const members = matched.reduce((sum, [, n]) => sum + n, 0);
    return members ? [{ room, members, dbnums: matched.map(([id]) => Number(id)) }] : [];
  }).sort((a, b) => Number(!!a.room.missing_panel_refnos?.length) - Number(!!b.room.missing_panel_refnos?.length) ||
    b.dbnums.length - a.dbnums.length || a.members - b.members || a.room.refno.localeCompare(b.room.refno));
}

export function classifyRooms(rows: GuideRoom[], previews: ReturnType<typeof previewRooms>) {
  const hits = new Set(previews.map(p => p.room.refno));
  const noPanel: GuideRoom[] = [], unknown: GuideRoom[] = [], unmatched: GuideRoom[] = [];
  for (const room of rows) {
    if (room.panel_count === 0) noPanel.push(room);
    else if (room.panel_count == null || !knownCounts(room) || !/^\d+_\d+$/.test(room.refno)) unknown.push(room);
    else if (!hits.has(room.refno)) unmatched.push(room);
  }
  return { noPanel, unknown, unmatched };
}

// 面板几何和构件归属是两项检查，同一房间可以同时出现在两组。
export function roomDiagnostics(quality: ReturnType<typeof classifyRooms>, rooms: GuideRoom[],
  panels: { ready: number; total: number } | null, includeMembers: boolean) {
  const gapRooms = rooms.filter(room => room.missing_panel_refnos?.length);
  const ids = new Set(gapRooms.flatMap(room => room.missing_panel_refnos!));
  const pending = panels ? panels.total - panels.ready : null;
  const panelNote = pending === null
    ? '尚未取得面板就绪总数。'
    : pending !== ids.size
      ? '状态显示 ' + pending + ' 块未就绪，清单能定位 ' + ids.size + ' 块。请重新检查，若仍不一致请核对后端和代理版本。'
      : '';
  const outside: GuideRoom[] = [], empty: GuideRoom[] = [];
  if (includeMembers) for (const row of quality.unmatched) {
    // 所有面板都不可用时，先修几何，再判断是否确实没有关联构件。
    if (row.panel_count && row.panel_count === row.missing_panel_refnos?.length && !linkedLibraries(row).length) continue;
    (linkedLibraries(row).length ? outside : empty).push(row);
  }
  const groups = [
    { kind: 'geometry', title: '面板几何未就绪', rows: gapRooms,
      hint: '按面板编号检查源模型，修补开口、重叠边或无效三角形。更新模型后核对面板就绪数，再复查关联构件。' },
    { kind: 'rules', title: '无登记面板', rows: quality.noPanel,
      hint: '核对源模型中是否有边界面板。检查房间节点类型和面板搜索层数，先预览规则，再决定是否重新初始化。' },
    { kind: 'outside', title: '关联构件在其他库', rows: outside,
      hint: '可将对应库加入第 5 步的选择，保留原有范围。添加后不会自动生成模型。' },
    { kind: 'empty', title: '当前未查到关联构件', rows: empty,
      hint: '先确认可能包含构件的设计库已生成，再到房间页复核归属。空房间也可能是正常情况。' },
    { kind: 'unknown', title: '统计未知', rows: includeMembers ? quality.unknown : [],
      hint: '检查房间归属是否仍在计算。完成后重新检查，若仍无结果请核对后端和代理版本。' }
  ].filter(group => group.rows.length);
  return { groups, panelNote };
}

export function linkedLibraries(room: GuideRoom): number[] {
  if (!knownCounts(room)) return [];
  return Object.entries(room.member_counts_by_dbnum || {}).filter(([, count]) => count > 0).map(([id]) => Number(id));
}

export interface GuideDraft {
  step: number;
  selected: number[];
  jobId: string;
  newSite: boolean;
}

export function readDraft(raw: string | null): GuideDraft {
  const empty = { step: 1, selected: [], jobId: '', newSite: false };
  if (!raw) return empty;
  try {
    const data = JSON.parse(raw);
    if (!Number.isInteger(data.step) || data.step < 1 || data.step > 6 || !Array.isArray(data.selected)) return empty;
    return {
      step: data.step, newSite: data.newSite === true,
      selected: [...new Set<number>(data.selected.filter((n: unknown) => typeof n === 'number' &&
        Number.isSafeInteger(n) && n > 0 && n <= 0xffffffff))],
      jobId: typeof data.jobId === 'string' && /^\d+$/.test(data.jobId) ? data.jobId : ''
    };
  } catch {
    return empty;
  }
}
