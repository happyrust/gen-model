<script setup lang="ts">
// 页面最上面三排：结论栏（一句结论、连接状态、一键启停）、拿不到状态时的告警条、增量同步开关和外链一排。各页都看得到。
// M1 只接上连接状态（右上角那枚「更新于…」、告警条、立即刷新），其余按旧页面「正在读取状态」时的样子摆着：
// 结论、修复按钮、启停、增量同步开关、外链在 M2 由 statusStore 接上。
import { useStatusStore } from '../../stores/statusStore';
import { useUiStore } from '../../stores/uiStore';

const ui = useUiStore();
const status = useStatusStore();
</script>

<template>
  <div class="hero-row">
    <div class="hero-state">
      <span id="hero-icon" class="hero-icon" aria-hidden="true"><svg class="ico"><use href="#i-dashed" /></svg></span>
      <h1 class="hero-title"><span id="hero-title">正在读取状态</span><span id="hero-count" class="hero-count"></span></h1>
      <span id="hero-problem" class="hero-problem hidden"></span>
      <button id="hero-fix-btn" class="primary hidden"></button>
      <button id="hero-more" class="link-btn hidden" aria-haspopup="true" aria-expanded="false"></button>
    </div>
    <div class="hero-actions">
      <span id="live-stamp" class="live-stamp" :class="status.connView.stampCls" tabindex="0" :data-tip="status.connView.tip || undefined"><span id="conn-dot" class="dot" :class="status.connView.dotCls"></span><span id="conn-text">{{ status.connView.text }}</span></span>
      <button id="btn-open-web" aria-disabled="true">打开网页<svg class="ico sm" aria-hidden="true"><use href="#i-ext" /></svg></button>
      <button id="btn-up" aria-disabled="true"><svg class="ico sm" aria-hidden="true"><use href="#i-play" /></svg>一键启动</button>
      <button id="btn-down" aria-disabled="true"><svg class="ico sm" aria-hidden="true"><use href="#i-square" /></svg>全部停止…</button>
      <button id="btn-doctor" aria-disabled="true">自检</button>
      <button id="btn-refresh" class="icon-btn" aria-label="立即刷新" data-tip="立即重新检查一遍" @click="status.refreshNow()"><svg class="ico" aria-hidden="true"><use href="#i-restart" /></svg></button>
    </div>
  </div>

  <div id="page-alert" class="page-alert" :class="{ hidden: !status.connView.alertOn }" role="alert">
    <svg class="ico" aria-hidden="true"><use href="#i-alert" /></svg>
    <span id="page-alert-text" class="pa-text">{{ status.connView.alertText }}</span>
    <button id="page-alert-btn" class="btn-sm" @click="status.retryNow()">{{ status.connView.alertBtn }}</button>
  </div>

  <div class="sub-row">
    <div class="sub-left">
      <button id="queue-toggle" type="button" class="toggle-wrap" role="switch" aria-checked="false" aria-disabled="true">
        <span id="queue-switch" class="switch"></span>
        <span>增量同步</span>
        <span id="queue-desc" class="toggle-desc">—</span>
      </button>
      <button @click="ui.switchView('dbnums')">生成模型…</button>
      <span id="hero-chips" class="chips"></span>
    </div>
    <div class="sub-right">
      <a id="link-web" class="ext-link off" href="#" target="_blank" rel="noopener">plant3d-web<svg class="ico sm" aria-hidden="true"><use href="#i-ext" /></svg></a>
      <a id="link-api" class="ext-link off" href="#" target="_blank" rel="noopener">plant-ui<svg class="ico sm" aria-hidden="true"><use href="#i-ext" /></svg></a>
      <a id="link-be" class="ext-link off hidden" href="#" target="_blank" rel="noopener">后端界面<svg class="ico sm" aria-hidden="true"><use href="#i-ext" /></svg></a>
    </div>
  </div>
</template>
