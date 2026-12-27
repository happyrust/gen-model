<script setup lang="ts">
// 「任务记录」页（旧的 loadJobs / viewJobOut 画的那一块）：上半截是任务列表，点一条，下半截看它的结果和输出。
// 列表进页时读一遍，有任务做完或点刷新时再读；读和算都在 jobsStore。视图常驻页面，切页只切换 .hidden（方案 D6）。
import { ref, watch } from 'vue';
import AppIcon from '../../components/icons/AppIcon.vue';
import { useJobsStore } from '../../stores/jobsStore';
import { useUiStore } from '../../stores/uiStore';
import DbMigrationReport from '../data/DbMigrationReport.vue';
import DoctorReport from './DoctorReport.vue';
import MirrorJobSummary from './MirrorJobSummary.vue';
import JobStateCell from './JobStateCell.vue';
import UpgradeReport from './UpgradeReport.vue';

const ui = useUiStore();
const jobs = useJobsStore();

const outEl = ref<HTMLElement | null>(null);
// 换了一条任务的结果：从头看起
watch(() => jobs.jobOut, (o) => {
  if (o.phase === 'ready' && outEl.value) outEl.value.scrollTop = 0;
}, { flush: 'post' });

function onRow(id: string): void {
  // 正在拖选行里的字：不算点这一行
  if (String(window.getSelection && window.getSelection()).trim()) return;
  void jobs.viewJobOut(id);
}
</script>

<template>
  <section id="view-jobs" class="panel-card" :class="{ hidden: ui.curView !== 'jobs' }" aria-label="任务记录">
    <div class="card-head">
      <div class="card-head-left"><h2 class="card-title">任务记录</h2></div>
      <div class="card-tools">
        <button class="btn-sm ghost icon-only" aria-label="刷新任务列表" data-tip="刷新任务列表" @click="jobs.loadJobs()"><AppIcon name="restart" cls="sm" /></button>
      </div>
    </div>
    <div class="table-scroll short">
      <table class="data-table">
        <thead><tr><th>编号</th><th>任务</th><th>状态</th><th>开始</th><th class="num">用时</th><th>结果</th></tr></thead>
        <tbody id="jobs-body">
          <tr v-if="jobs.jobsErr"><td colspan="6" class="empty-cell bad">读不到任务记录：{{ jobs.jobsErr }}</td></tr>
          <tr v-else-if="jobs.jobs === null"><td colspan="6" class="empty-cell">正在读取…</td></tr>
          <tr v-else-if="!jobs.jobs.length"><td colspan="6" class="empty-cell">还没有任务记录</td></tr>
          <template v-else>
            <tr v-for="r in jobs.jobs" :key="r.id" class="pick" :class="{ selected: r.id === jobs.selectedJobId }" :data-job="r.id" @click="onRow(r.id)"><td class="cell-mono">{{ r.id }}</td><td><button type="button" class="link-btn" :data-job="r.id" data-tip="看这个任务的结果和输出">{{ r.label }}</button></td><td><JobStateCell :job="r.job" /></td><td class="cell-mono" :data-tip="r.whenTip || undefined">{{ r.when }}</td><td class="num">{{ r.dur }}</td><td class="cell-wrap">{{ r.msg }}</td></tr>
          </template>
        </tbody>
      </table>
    </div>
    <div class="job-out">
      <div class="job-out-head"><span id="job-out-title">{{ jobs.jobOut.title }}</span></div>
      <div id="job-out-view" ref="outEl" class="log-scroll" tabindex="0"><template v-if="jobs.jobOut.phase === 'none'">点一条任务，在这里看它的输出</template><div v-else-if="jobs.jobOut.phase === 'loading'" class="log-empty">正在读取…</div><div v-else-if="jobs.jobOut.phase === 'error'" class="log-empty bad">读不到任务 {{ jobs.jobOut.id }}：{{ jobs.jobOut.err }}</div><template v-else><div class="job-sum"><JobStateCell :job="jobs.jobOut.job" /><span>{{ jobs.jobOut.bits }}</span></div><div v-if="jobs.jobOut.msg" class="job-msg">{{ jobs.jobOut.msg }}</div><div v-if="jobs.jobOut.reasons" class="job-msg">{{ jobs.jobOut.reasons }}</div><MirrorJobSummary v-if="jobs.jobOut.job.legacy_export" :report="jobs.jobOut.job.legacy_export.progress" /><DbMigrationReport v-if="jobs.jobOut.job.migration" :report="jobs.jobOut.job.migration" /><DoctorReport v-if="jobs.jobOut.job.result && jobs.jobOut.job.result.doctor" :doctor="jobs.jobOut.job.result.doctor" /><UpgradeReport v-if="jobs.jobOut.job.result && jobs.jobOut.job.result.upgrade" :upgrade="jobs.jobOut.job.result.upgrade" /><div v-if="jobs.jobOut.preview" class="job-lines">{{ jobs.jobOut.preview }}</div><div v-if="jobs.jobOut.lines" class="job-lines">{{ jobs.jobOut.lines }}</div><div v-else-if="jobs.jobOut.none" class="job-none">{{ jobs.jobOut.none }}</div></template></div>
    </div>
  </section>
</template>
