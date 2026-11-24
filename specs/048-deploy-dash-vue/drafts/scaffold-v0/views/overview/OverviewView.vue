<script setup lang="ts">
// 概览与日志主视图（4 张 KPI 磁贴 + 服务表 + 房间模型摘要卡 + 实时日志卡）
const w = () => (typeof window !== 'undefined' ? (window as any) : {});

function onSwitchToQueue() {
  if (typeof w().switchView === 'function') w().switchView('queue');
}
function onToggleWatchdog() {
  if (typeof w().toggleWatchdog === 'function') w().toggleWatchdog();
}
function onCompareServerChange(ev: Event) {
  const val = (ev.target as HTMLSelectElement)?.value || '';
  if (typeof w().onCompareServerChange === 'function') w().onCompareServerChange(val);
}
function onComparePackageDir(ev: Event) {
  const files = (ev.target as HTMLInputElement)?.files;
  if (typeof w().handleComparePackageDir === 'function') w().handleComparePackageDir(files);
}
function onClickCompareDir() {
  const el = document.getElementById('pkg-compare-dir');
  if (el) el.click();
}
function onOpenUpgradeBackend() {
  if (typeof w().openUpgradeModal === 'function') w().openUpgradeModal('backend');
}
function onRefreshVersions() {
  if (typeof w().refreshVersionsAndPeer === 'function') w().refreshVersionsAndPeer();
}
function onSwitchToRooms() {
  if (typeof w().switchView === 'function') w().switchView('rooms');
}
function onConfirmRebuildRooms() {
  if (typeof w().confirmRebuildRooms === 'function') w().confirmRebuildRooms();
}
function onSetLogSource(src: string) {
  if (typeof w().setLogSource === 'function') w().setLogSource(src);
}
function onSetLogLevel(lv: string) {
  if (typeof w().setLogLevel === 'function') w().setLogLevel(lv);
}
function onLogSearchInput() {
  if (typeof w().onLogSearchInput === 'function') w().onLogSearchInput();
}
function onTogglePauseLog() {
  if (typeof w().togglePauseLog === 'function') w().togglePauseLog();
}
function onClearLogs() {
  if (typeof w().clearLogs === 'function') w().clearLogs();
}
function onJumpLogBottom() {
  if (typeof w().jumpLogBottom === 'function') w().jumpLogBottom();
}
</script>

<template>
  <div id="view-overview">
    <div class="kpi-grid" id="kpi-grid">
      <div class="kpi-card" id="kpi-svc">
        <div class="kpi-top"><span class="kpi-label">服务</span><span class="kpi-hint">近 15 分钟</span></div>
        <div class="kpi-val-row"><span class="kpi-val skel" id="kpi-svc-val">0 / 0</span><span class="kpi-unit" id="kpi-svc-unit"></span></div>
        <div class="kpi-viz"><div class="ticks" id="kpi-svc-ticks"></div></div>
        <div class="kpi-foot"><span id="kpi-svc-f1"></span><span id="kpi-svc-f2"></span></div>
      </div>
      <div class="kpi-card" id="kpi-job">
        <div class="kpi-top"><span class="kpi-label">后端任务</span><span class="kpi-top-r"><span class="kpi-hint" id="kpi-job-hint"></span><button type="button" class="link-btn" @click="onSwitchToQueue">看队列 →</button></span></div>
        <div class="kpi-val-row"><span class="kpi-val skel" id="kpi-job-val">0</span><span class="kpi-unit" id="kpi-job-unit"></span></div>
        <div class="kpi-viz" id="kpi-job-ticks"></div>
        <div class="kpi-foot"><span id="kpi-job-f1"></span><span id="kpi-job-f2"></span></div>
      </div>
      <div class="kpi-card" id="kpi-disk">
        <div class="kpi-top"><span class="kpi-label" id="kpi-disk-label">磁盘</span><span class="kpi-hint" id="kpi-disk-hint"></span></div>
        <div class="kpi-val-row"><span class="kpi-val skel" id="kpi-disk-val">00.0</span><span class="kpi-unit" id="kpi-disk-unit"></span></div>
        <div class="kpi-viz" id="kpi-disk-bar"></div>
        <div class="kpi-foot"><span id="kpi-disk-f1"></span><span id="kpi-disk-f2"></span></div>
      </div>
      <div class="kpi-card" id="kpi-mem">
        <div class="kpi-top"><span class="kpi-label">内存</span><span class="kpi-hint" id="kpi-mem-hint"></span></div>
        <div class="kpi-val-row"><span class="kpi-val skel" id="kpi-mem-val">00.0</span><span class="kpi-unit" id="kpi-mem-unit"></span></div>
        <div class="kpi-viz" id="kpi-mem-bar"></div>
        <div class="kpi-foot"><span id="kpi-mem-f1"></span><span id="kpi-mem-f2"></span></div>
      </div>
    </div>

    <section class="panel-card" id="services-card" aria-label="服务">
      <div class="card-head">
        <div class="card-head-left">
          <h2 class="card-title">服务</h2>
          <button type="button" class="toggle-wrap hidden" id="wd-toggle" role="switch" aria-checked="false" aria-disabled="true" @click="onToggleWatchdog">
            <span class="switch" id="wd-switch"></span>
            <span>自动重启</span>
            <span class="toggle-desc" id="wd-desc">—</span>
          </button>
          <span id="pkg-cmp-summary" class="card-note"></span>
        </div>
        <div class="card-tools">
          <div class="select-wrap cmp-srv-wrap"><select id="cmp-server-select" @change="onCompareServerChange" aria-label="对比其他服务器版本"></select></div>
          <input type="file" id="pkg-compare-dir" class="hidden" webkitdirectory multiple @change="onComparePackageDir">
          <button class="btn-sm ghost" id="btn-pkg-compare" @click="onClickCompareDir" data-tip="选一个本地发布包目录，和服务器上装的版本逐个对比"><svg class="ico sm" aria-hidden="true"><use href="#i-folder"/></svg>对比本地包…</button>
          <button class="btn-sm ghost" id="btn-open-upgrade" @click="onOpenUpgradeBackend"><svg class="ico sm" aria-hidden="true"><use href="#i-upload"/></svg>版本推送…</button>
          <button class="btn-sm ghost icon-only" id="btn-refresh-versions" @click="onRefreshVersions" aria-label="刷新版本信息" data-tip="刷新当前与对比服务器的版本信息"><svg class="ico sm" aria-hidden="true"><use href="#i-restart"/></svg></button>
        </div>
      </div>
      <div class="table-scroll">
        <table class="svc-table">
          <thead>
            <tr>
              <th class="col-svc">服务</th>
              <th class="col-state">状态</th>
              <th class="col-hist">近 15 分钟</th>
              <th class="col-cpu num">CPU</th>
              <th class="col-mem num">内存</th>
              <th class="col-up">已运行</th>
              <th class="col-ver">版本</th>
              <th class="col-act"><span class="sr-only">操作</span></th>
            </tr>
          </thead>
          <tbody id="services-tbody">
            <tr><td colspan="8"><span class="skel skel-bar"></span></td></tr>
            <tr><td colspan="8"><span class="skel skel-bar"></span></td></tr>
            <tr><td colspan="8"><span class="skel skel-bar"></span></td></tr>
            <tr><td colspan="8"><span class="skel skel-bar"></span></td></tr>
          </tbody>
        </table>
      </div>
    </section>

    <section class="panel-card" id="room-card" aria-label="房间模型">
      <div class="card-head">
        <div class="card-head-left">
          <h2 class="card-title">房间模型</h2>
          <button type="button" id="room-counts" class="link-btn" @click="onSwitchToRooms" data-tip="看房间清单"></button>
        </div>
        <div class="card-tools">
          <button class="btn-sm" id="btn-room-rebuild" @click="onConfirmRebuildRooms" aria-disabled="true">重新初始化房间模型…</button>
        </div>
      </div>
      <div class="room-body">
        <span class="st-pill off" id="room-badge">未知</span>
        <div class="room-meta">
          <div class="room-line" id="room-line">还没有房间模型状态</div>
          <div class="room-sub" id="room-phase"></div>
          <div class="room-err" id="room-error"></div>
          <div class="room-sub room-pre hidden" id="room-empty"></div>
          <div class="room-sub room-pre room-receipt hidden" id="room-receipt"></div>
          <div class="room-err hidden" id="room-hint"></div>
        </div>
      </div>
    </section>

    <section class="panel-card log-card" id="log-card" aria-label="日志">
      <div class="card-head">
        <div class="log-left">
          <h2 class="card-title">日志</h2>
          <div class="pill-group" id="log-sources" role="group" aria-label="日志来源">
            <button class="pill-btn" data-src="all" aria-pressed="false" @click="onSetLogSource('all')">全部</button>
            <button class="pill-btn" data-src="database" aria-pressed="false" @click="onSetLogSource('database')">数据库</button>
            <button class="pill-btn active" data-src="backend" aria-pressed="true" @click="onSetLogSource('backend')">后端</button>
            <button class="pill-btn" data-src="rs_server" aria-pressed="false" @click="onSetLogSource('rs_server')">rs-server</button>
            <button class="pill-btn" data-src="frontend" aria-pressed="false" @click="onSetLogSource('frontend')">前端</button>
            <button class="pill-btn" data-src="job" aria-pressed="false" @click="onSetLogSource('job')">任务</button>
            <button class="pill-btn" data-src="stack" aria-pressed="false" @click="onSetLogSource('stack')">stack</button>
            <button class="pill-btn" data-src="agent" aria-pressed="false" @click="onSetLogSource('agent')">面板</button>
          </div>
          <div class="pill-group" id="log-levels" role="group" aria-label="日志级别">
            <button class="pill-btn active" data-lv="all" aria-pressed="true" @click="onSetLogLevel('all')">全部</button>
            <button class="pill-btn" data-lv="warn" aria-pressed="false" @click="onSetLogLevel('warn')">警告以上</button>
            <button class="pill-btn" data-lv="err" aria-pressed="false" @click="onSetLogLevel('err')">错误</button>
          </div>
        </div>
        <div class="log-right">
          <span id="log-count" class="log-count"></span>
          <div class="search-wrap"><svg class="ico" aria-hidden="true"><use href="#i-search"/></svg><input type="search" id="log-search" placeholder="搜索" aria-label="搜索日志" @input="onLogSearchInput"></div>
          <button class="btn-sm" id="btn-log-pause" aria-pressed="false" @click="onTogglePauseLog">暂停</button>
          <button class="btn-sm ghost" @click="onClearLogs">清空</button>
        </div>
      </div>
      <div class="log-body">
        <div class="log-scroll" id="log-view" tabindex="0" role="log" aria-label="日志内容"></div>
        <button class="btn-sm log-jump hidden" id="log-jump" @click="onJumpLogBottom"></button>
      </div>
    </section>
  </div>
</template>
