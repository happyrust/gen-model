import { defineStore } from 'pinia';
import { computed } from 'vue';
import { api, isStale } from '../services/apiClient';
import { useDataStore } from './dataStore';
import { useFleetStore } from './fleetStore';
import { useJobsStore } from './jobsStore';

type State = 'pending' | 'running' | 'succeeded' | 'failed' | 'cancelled';
type Phase = 'checking' | 'staging' | 'committing' | 'verifying' | 'cleanup' | 'finished';
type Commit = 'not_started' | 'unknown' | 'rolled_back' | 'committed';
export interface Row {
  name: string; group: string; fields: string[]; total: number | null;
  target_count: number; staged: number; cleared: number;
  inserted: number; generated: number; verified: number; state: State;
}
interface Mirror {
  source: string; target: string; trial: boolean; digest: string; tables: Row[];
}
export interface Plan extends Mirror {
  plan: string; writable: boolean; excluded: Record<string, string>; warnings: string[];
}
export interface Report extends Mirror {
  phase: Phase; commit: Commit; cleanup_pending: boolean; verified: boolean;
  job_id: number; state: State; message: string;
}

const path = '/v1/db/legacy-export/';
const post = (action: string, body: object) => api(path + action, { method: 'POST', body: JSON.stringify(body) });

function targetOf(form: HTMLFormElement) {
  const fields = new FormData(form);
  (form.elements.namedItem('password') as HTMLInputElement).value = '';
  return { ...Object.fromEntries(fields), port: Number(fields.get('port')) };
}

export const useDbLegacyExportStore = defineStore('dbLegacyExport', () => {
  const data = useDataStore();
  const fleet = useFleetStore();
  const jobs = useJobsStore();
  const supported = computed(() => !!fleet.agentInfo?.caps?.includes('db.legacy_export.v3'));
  const writable = computed(() => data.writeAllowed && data.writeMode && supported.value);

  async function preview(form: HTMLFormElement): Promise<Plan> {
    return post('preview', fleet.agentInfo?.mock ? {} : { target: targetOf(form) });
  }
  async function start(plan: Plan, backup: boolean, paused: boolean): Promise<number> {
    const epoch = fleet.epoch;
    const accepted = await post('start', {
      plan: plan.plan, confirm: true, confirm_cleanup: true, backup_confirmed: backup,
      writes_paused: paused, confirm_trial: plan.trial
    });
    if (epoch === fleet.epoch) jobs.myJobs.add(String(accepted.job_id));
    return accepted.job_id;
  }
  async function progress(id?: number): Promise<Report | null> {
    const result = await api(path + 'progress' + (id == null ? '' : '?job_id=' + encodeURIComponent(id)));
    const next: Report | null = result.progress;
    if (id != null && next?.job_id !== id) throw new Error('镜像任务号不一致');
    return next;
  }
  async function cancel(id: number) {
    await post('cancel', { job_id: id, confirm: true });
  }
  async function recover(id: number, form: HTMLFormElement): Promise<Report> {
    return post('recover', { job_id: id, target: targetOf(form), confirm: true });
  }
  return { supported, writable, preview, start, progress, cancel, recover, isStale };
});
