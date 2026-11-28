<script setup lang="ts">
// 任务记录视图组件（代理任务列表与任务输出终端）
const w = () => (typeof window !== 'undefined' ? (window as any) : {});

function onLoadJobs() {
  if (typeof w().loadJobs === 'function') w().loadJobs();
}
</script>

<template>
  <section id="view-jobs" class="panel-card hidden" aria-label="任务记录">
    <div class="card-head">
      <div class="card-head-left"><h2 class="card-title">任务记录</h2></div>
      <div class="card-tools">
        <button class="btn-sm ghost icon-only" @click="onLoadJobs" aria-label="刷新任务列表" data-tip="刷新任务列表"><svg class="ico sm" aria-hidden="true"><use href="#i-restart"/></svg></button>
      </div>
    </div>
    <div class="table-scroll short">
      <table class="data-table">
        <thead><tr><th>编号</th><th>任务</th><th>状态</th><th>开始</th><th class="num">用时</th><th>结果</th></tr></thead>
        <tbody id="jobs-body"><tr><td colspan="6" class="empty-cell">正在读取…</td></tr></tbody>
      </table>
    </div>
    <div class="job-out">
      <div class="job-out-head"><span id="job-out-title">输出</span></div>
      <div class="log-scroll" id="job-out-view" tabindex="0">点一条任务，在这里看它的输出</div>
    </div>
  </section>
</template>
