import { api, type ApiData } from '../services/apiClient';
import { isDesignDb } from '../domain/dbnums.js';
import { useDbnumsStore } from './dbnumsStore';

// 复用已有列表。缺列表时单独读，避免刷新设计库页的勾选。
export async function readDesignDbs(signal: AbortSignal): Promise<number[]> {
  const dbs = useDbnumsStore();
  const rows: ApiData[] = dbs.loaded && !dbs.err ? dbs.list : (await api('/v1/dbnums', { signal })).dbnums;
  return rows.filter(isDesignDb)
    .filter(d => Number.isInteger(d.dbnum) && d.dbnum > 0 && !d.not_in_project && !d.excluded)
    .map(d => d.dbnum);
}

export type Query = Record<string, string | number | boolean>;
type Row = {
  name: string; noun: string; category: 'added' | 'deleted' | 'modified';
  old_refno: string | null; new_refno: string | null; reasons: string[];
};
export type Report = {
  dbnum: number; a: number | null; b: number | null; by_name: boolean; by_unit: boolean;
  first_save: string | null; last_save: string | null; sites: { name: string; refno: string; paired_refno?: string; previous_name?: string }[];
  total: number; added: number; deleted: number; modified: number; hidden_renumbered: number;
  hidden_coordinate_roundoff?: number;
  unassigned: number; items: Row[]; next_cursor: number | null; warnings: string[];
};

export async function readIncrement(query: Query, signal: AbortSignal): Promise<Report> {
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) params.set(key, String(value));
  const response = await api('/v1/increment-view?' + params.toString(), { signal });
  if (response?.state !== 'ok' || !response.report) throw new Error(response?.reason || '请升级部署面板和模型服务');
  return response.report as Report;
}
