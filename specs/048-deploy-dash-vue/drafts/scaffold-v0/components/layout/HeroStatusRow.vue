<script setup lang="ts">
// 首屏健康状态结论、头号问题修复按钮、一键启停、增量同步开关与任务进度横幅组件
const w = () => (typeof window !== 'undefined' ? (window as any) : {});

function onOpenProblemList(ev: MouseEvent) {
  if (typeof w().openProblemList === 'function') w().openProblemList(ev.currentTarget);
}
function onOpenFrontend() {
  if (typeof w().openFrontend === 'function') w().openFrontend();
}
function onRunUp() {
  if (typeof w().runJob === 'function') w().runJob('up', {}, false);
}
function onConfirmDown() {
  if (typeof w().confirmDown === 'function') w().confirmDown();
}
function onRunDoctor() {
  if (typeof w().runJob === 'function') w().runJob('doctor', {}, false);
}
function onRefreshNow() {
  if (typeof w().refreshNow === 'function') w().refreshNow();
}
function onRetryNow() {
  if (typeof w().retryNow === 'function') w().retryNow();
}
function onToggleQueue() {
  if (typeof w().toggleQueue === 'function') w().toggleQueue();
}
function onGoDbnums() {
  if (typeof w().goDbnums === 'function') w().goDbnums();
}
</script>

<template>
  <div class="hero-row">
    <div class="hero-state">
      <span class="hero-icon" id="hero-icon" aria-hidden="true"><svg class="ico"><use href="#i-dashed"/></svg></span>
      <h1 class="hero-title"><span id="hero-title">正在读取状态</span><span class="hero-count" id="hero-count"></span></h1>
      <span id="hero-problem" class="hero-problem hidden"></span>
      <button id="hero-fix-btn" class="primary hidden"></button>
      <button id="hero-more" class="link-btn hidden" aria-haspopup="true" aria-expanded="false" @click="onOpenProblemList"></button>
    </div>
    <div class="hero-actions">
      <span class="live-stamp" id="live-stamp" tabindex="0"><span class="dot" id="conn-dot"></span><span id="conn-text">连接中…</span></span>
      <button id="btn-open-web" @click="onOpenFrontend" aria-disabled="true">打开网页<svg class="ico sm" aria-hidden="true"><use href="#i-ext"/></svg></button>
      <button id="btn-up" @click="onRunUp" aria-disabled="true"><svg class="ico sm" aria-hidden="true"><use href="#i-play"/></svg>一键启动</button>
      <button id="btn-down" @click="onConfirmDown" aria-disabled="true"><svg class="ico sm" aria-hidden="true"><use href="#i-square"/></svg>全部停止…</button>
      <button id="btn-doctor" @click="onRunDoctor" aria-disabled="true">自检</button>
      <button class="icon-btn" id="btn-refresh" @click="onRefreshNow" aria-label="立即刷新" data-tip="立即重新检查一遍"><svg class="ico" aria-hidden="true"><use href="#i-restart"/></svg></button>
    </div>
  </div>

  <div id="page-alert" class="page-alert hidden" role="alert">
    <svg class="ico" aria-hidden="true"><use href="#i-alert"/></svg>
    <span class="pa-text" id="page-alert-text"></span>
    <button class="btn-sm" id="page-alert-btn" @click="onRetryNow">重试</button>
  </div>

  <div class="sub-row">
    <div class="sub-left">
      <button type="button" class="toggle-wrap" id="queue-toggle" role="switch" aria-checked="false" aria-disabled="true" @click="onToggleQueue">
        <span class="switch" id="queue-switch"></span>
        <span>增量同步</span>
        <span class="toggle-desc" id="queue-desc">—</span>
      </button>
      <button @click="onGoDbnums">生成模型…</button>
      <span class="chips" id="hero-chips"></span>
    </div>
    <div class="sub-right">
      <a class="ext-link off" id="link-web" href="#" target="_blank" rel="noopener">plant3d-web<svg class="ico sm" aria-hidden="true"><use href="#i-ext"/></svg></a>
      <a class="ext-link off" id="link-api" href="#" target="_blank" rel="noopener">plant-ui<svg class="ico sm" aria-hidden="true"><use href="#i-ext"/></svg></a>
      <a class="ext-link off hidden" id="link-be" href="#" target="_blank" rel="noopener">后端界面<svg class="ico sm" aria-hidden="true"><use href="#i-ext"/></svg></a>
    </div>
  </div>

  <div id="job-banner" class="banner hidden" role="status">
    <span class="spin" aria-hidden="true"></span>
    <strong id="job-title"></strong>
    <span id="job-detail" class="banner-detail"></span>
    <span class="banner-bar hidden" id="job-bar"><span id="job-bar-fill"></span></span>
    <span id="job-elapsed" class="banner-time"></span>
  </div>
</template>
