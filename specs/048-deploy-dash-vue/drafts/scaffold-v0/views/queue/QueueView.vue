<script setup lang="ts">
// 增量任务视图组件（正在跑的库、队列、最近完成与耗时对比）
const w = () => (typeof window !== 'undefined' ? (window as any) : {});

function onToggleQueue() {
  if (typeof w().toggleQueue === 'function') w().toggleQueue();
}
function onOpenFailList(ev: MouseEvent) {
  if (typeof w().openFailList === 'function') w().openFailList(ev.currentTarget);
}
</script>

<template>
  <div id="view-queue" class="hidden">
    <div class="q-head"><h2 class="q-title">增量任务</h2><span class="q-note">文件变了先解析保存，再生成模型</span></div>
    <div id="q-paused" class="q-paused hidden" role="status">
      <svg class="ico" aria-hidden="true"><use href="#i-clock"/></svg>
      <strong>增量同步已暂停</strong>
      <span class="q-paused-text">巡检和人工排的批次停在队里不出队；有人在模型里点了缺数据的节点，那个库照样跑</span>
      <button type="button" class="primary" id="q-resume" @click="onToggleQueue"><svg class="ico sm" aria-hidden="true"><use href="#i-play"/></svg>恢复增量同步</button>
    </div>
    <div class="kpi-grid">
      <div class="kpi-card" id="q-k-run">
        <div class="kpi-top"><span class="kpi-label"><span class="q-dot accent"></span>在跑</span><span class="kpi-hint">一次一个库</span></div>
        <div class="kpi-val-row"><span class="kpi-val" id="q-k-run-val">—</span><span class="kpi-unit">个库</span></div>
        <div class="kpi-foot"><span id="q-k-run-f1"></span><span id="q-k-run-f2"></span></div>
      </div>
      <div class="kpi-card" id="q-k-wait">
        <div class="kpi-top"><span class="kpi-label">排队</span><span class="kpi-hint" id="q-k-wait-hint">按出队顺序</span></div>
        <div class="kpi-val-row"><span class="kpi-val" id="q-k-wait-val">—</span><span class="kpi-unit">批</span></div>
        <div class="kpi-foot"><span id="q-k-wait-f1"></span></div>
      </div>
      <div class="kpi-card" id="q-k-held" tabindex="0" data-tip="挂起：巡检发现的变更，这个库来一次真实变更、或者后端空闲时才跑">
        <div class="kpi-top"><span class="kpi-label"><span class="q-dot warn"></span>挂起</span><span class="kpi-hint">等真实变更</span></div>
        <div class="kpi-val-row"><span class="kpi-val" id="q-k-held-val">—</span><span class="kpi-unit">批</span></div>
        <div class="kpi-foot"><span id="q-k-held-f1"></span></div>
      </div>
      <div class="kpi-card" id="q-k-day">
        <div class="kpi-top"><span class="kpi-label">近 24 小时</span><span class="kpi-hint">完成 / 失败</span></div>
        <div class="kpi-val-row"><span class="kpi-val" id="q-k-day-val">—</span><span class="kpi-unit" id="q-k-day-unit"></span></div>
        <div class="kpi-foot"><span id="q-k-day-f1"></span><button type="button" class="link-btn hidden" id="q-k-day-go" aria-haspopup="true" @click="onOpenFailList">看失败</button></div>
      </div>
    </div>
    <div class="q-cols">
      <div class="q-main">
        <section class="panel-card q-run" id="q-run" aria-label="正在跑"></section>
        <section class="panel-card" aria-label="队列">
          <div class="card-head">
            <div class="card-head-left"><h3 class="card-title">队列</h3><span class="chips" id="q-chips"></span></div>
            <span class="q-note" id="q-rule"></span>
          </div>
          <div class="table-scroll">
            <table class="data-table q-table">
              <thead><tr><th>位次</th><th>库</th><th>类型</th><th>要做的</th><th>会话区间</th><th>来源</th><th>状态</th><th class="num">已等</th></tr></thead>
              <tbody id="q-body"><tr><td colspan="8" class="empty-cell">正在读取…</td></tr></tbody>
            </table>
          </div>
          <div class="q-foot"><span id="q-foot-l"></span><span id="q-foot-r"></span></div>
        </section>
      </div>
      <div class="q-side">
        <section class="panel-card" aria-label="最近完成">
          <div class="card-head"><h3 class="card-title">最近完成</h3><span class="q-note" id="q-recent-n"></span></div>
          <div class="q-recent" id="q-recent"></div>
        </section>
        <section class="panel-card" aria-label="怎么读">
          <div class="card-head"><h3 class="card-title">怎么读</h3></div>
          <dl class="q-dl">
            <dt>增量</dt><dd>只解析新保存的会话，再重算变了的模型</dd>
            <dt>首次导入</dt><dd>库里还没有数据，从头解析整个库</dd>
            <dt>整库重建</dt><dd>清掉这个库重来；上次写库中途断了时会自动排</dd>
            <dt>只生成模型</dt><dd>数据不动，只把模型重新生成一遍</dd>
            <dt>节点带出</dt><dd>有人在模型里点了缺数据的节点；增量同步暂停时只有它照样跑</dd>
            <dt>挂起</dt><dd>巡检发现的变更，等这个库来一次真实变更、或者后端空闲时再跑</dd>
            <dt>等系统库</dt><dd>设计库用到的系统库还在队里，等它跑完自动放行</dd>
          </dl>
        </section>
      </div>
    </div>
  </div>
</template>
