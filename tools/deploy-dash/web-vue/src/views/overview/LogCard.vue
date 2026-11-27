<script setup lang="ts">
// 日志卡片：来源和级别两排按钮、行数、搜索框、暂停、清空，下面是日志区和「回到最新」按钮。
// 显示哪些行、跟不跟随由 logStore 算；这里只管画和滚动（旧的 logRowHtml / hlText / onLogScroll / jumpLogBottom / onLogSearchInput）。
// 搜索框不绑定到状态（契约 C10）：每次重算时 logStore 来问它现在的值。
import { onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { LOG_LV_WORD, LOG_SRC_NAME, hlParts, logLv, logText } from '../../domain/status.js';
import AppIcon from '../../components/icons/AppIcon.vue';
import { useLogStore, type LogLine } from '../../stores/logStore';

const log = useLogStore();

const SOURCES = Object.entries(LOG_SRC_NAME as Record<string, string>);
const LEVELS: Array<[string, string]> = [['all', '全部'], ['warn', '警告以上'], ['err', '错误']];

const cardEl = ref<HTMLElement | null>(null);
const viewEl = ref<HTMLElement | null>(null);
const searchEl = ref<HTMLInputElement | null>(null);

// ── 一行日志怎么画 ──
const lvOf = (ln: LogLine): 'err' | 'warn' | 'info' => logLv(ln);
const lvCls = (ln: LogLine): string => { const lv = lvOf(ln); return lv === 'info' ? '' : lv; };
const lvWord = (ln: LogLine): string => (LOG_LV_WORD as Record<string, string>)[lvOf(ln)] + ' ';
const srcName = (ln: LogLine): string => (LOG_SRC_NAME as Record<string, string>)[ln.src || ''] || ln.src || '';
// 正文：行首和级别重复的那个词去掉，再按搜索词切成「命中 / 没命中」几段
const parts = (ln: LogLine): Array<{ t: string; hit: boolean }> => hlParts(logText(ln, lvOf(ln)), log.shownQuery);

// ── 搜索：输入停 180 毫秒再筛；清空搜索词马上恢复 ──
let searchTimer = 0;
function onSearchInput(): void {
  clearTimeout(searchTimer);
  const q = ((searchEl.value && searchEl.value.value) || '').trim();
  if (!q) { log.renderLogs(); return; }
  searchTimer = window.setTimeout(() => log.renderLogs(), 180);
}

// ── 滚动 ──
function toBottom(): void {
  const v = viewEl.value;
  if (v) v.scrollTop = v.scrollHeight;
}
function onScroll(): void {
  const v = viewEl.value;
  // 页面藏着的时候（在别的页）高度是 0，这时的滚动事件不算
  if (!v || !v.clientHeight) return;
  log.onScroll(v.scrollHeight - v.scrollTop - v.clientHeight < 24);
}
// 每次重算之后（页面已经更新）：还在跟随就滚到底
watch(() => log.renderSeq, () => {
  if (log.rows.length && log.logFollow) toBottom();
}, { flush: 'post' });
// 点了「回到最新」，或者切回概览页
watch(() => log.bottomAsk, (ask) => {
  toBottom();
  if (ask.focus && viewEl.value) viewEl.value.focus({ preventScroll: true });
}, { flush: 'post' });
// 点了某处的「看日志」：把日志卡片滚进视野
watch(() => log.focusSeq, () => {
  const calm = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  if (cardEl.value) cardEl.value.scrollIntoView({ block: 'nearest', behavior: calm ? 'auto' : 'smooth' });
}, { flush: 'post' });

onMounted(() => log.bindView({ query: () => (searchEl.value ? searchEl.value.value : '') }));
onBeforeUnmount(() => {
  clearTimeout(searchTimer);
  log.bindView(null);
});
</script>

<template>
  <section id="log-card" ref="cardEl" class="panel-card log-card" aria-label="日志">
    <div class="card-head">
      <div class="log-left">
        <h2 class="card-title">日志</h2>
        <div id="log-sources" class="pill-group" role="group" aria-label="日志来源">
          <button v-for="[src, name] in SOURCES" :key="src" class="pill-btn" :class="{ active: log.logSource === src }" :data-src="src" :aria-pressed="log.logSource === src ? 'true' : 'false'" @click="log.setLogSource(src)">{{ name }}</button>
        </div>
        <div id="log-levels" class="pill-group" role="group" aria-label="日志级别">
          <button v-for="[lv, name] in LEVELS" :key="lv" class="pill-btn" :class="{ active: log.logLevel === lv }" :data-lv="lv" :aria-pressed="log.logLevel === lv ? 'true' : 'false'" @click="log.setLogLevel(lv)">{{ name }}</button>
        </div>
      </div>
      <div class="log-right">
        <span id="log-count" class="log-count" :data-tip="log.countTip || undefined">{{ log.countText }}</span>
        <div class="search-wrap"><AppIcon name="search" /><input id="log-search" ref="searchEl" type="search" placeholder="搜索" aria-label="搜索日志" @input="onSearchInput"></div>
        <button id="btn-log-pause" class="btn-sm" :aria-pressed="log.logPaused ? 'true' : 'false'" :data-tip="log.logPaused ? '已暂停：新日志先不取。点一下接着取。' : undefined" @click="log.togglePauseLog()">{{ log.logPaused ? '继续' : '暂停' }}</button>
        <button id="btn-log-copy" class="btn-sm" :disabled="!log.rows.length" @click="log.copyLogs()">复制</button>
        <button class="btn-sm ghost" @click="log.clearLogs()">清空</button>
      </div>
    </div>
    <div class="log-body">
      <div id="log-view" ref="viewEl" class="log-scroll" tabindex="0" role="log" aria-label="日志内容" @scroll.passive="onScroll"><div v-if="log.empty" class="log-empty" :class="{ bad: log.empty.bad }">{{ log.empty.msg }}</div><template v-for="ln in log.rows" :key="ln.i"><div v-if="ln.gap" class="log-gap" :data-i="ln.i">{{ '… 中间有 ' + ln.gap + ' 行没取 …' }}</div><div v-else class="log-line" :class="lvCls(ln)" :data-i="ln.i"><span class="t">{{ (ln.t || '') + ' ' }}</span><span v-if="log.logSource === 'all'" class="src">{{ srcName(ln) }}</span><span class="lv">{{ lvWord(ln) }}</span><span class="x"><template v-for="(p, k) in parts(ln)" :key="k"><mark v-if="p.hit">{{ p.t }}</mark><template v-else>{{ p.t }}</template></template></span></div></template></div>
      <button id="log-jump" class="btn-sm log-jump" :class="{ hidden: !log.jumpShow }" @click="log.jumpBottom()"><template v-if="log.jumpLabel !== null"><AppIcon name="down" cls="sm" />{{ log.jumpLabel }}</template></button>
    </div>
  </section>
</template>
