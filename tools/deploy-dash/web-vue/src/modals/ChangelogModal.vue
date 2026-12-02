<script setup lang="ts">
// 全栈更新日志汇总弹窗：汇总部署面板、后端、stack 入口、前端、plant-ui 与 rs-server 的版本演进，并对比当前连接站点的实时版本。
import { computed, ref } from 'vue';
import ModalFrame from '../components/common/ModalFrame.vue';
import AppIcon from '../components/icons/AppIcon.vue';
import {
  CHANGELOG_RELEASES,
  CHANGELOG_TABS,
  extractLiveBadges,
  filterChangelogReleases,
  type ChangelogCompId
} from '../stores/changelogModel';
import { useStatusStore } from '../stores/statusStore';
import { useUiStore } from '../stores/uiStore';

const ui = useUiStore();
const status = useStatusStore();

const activeComp = ref<ChangelogCompId>('all');
const keyword = ref<string>('');

const liveBadges = computed(() => extractLiveBadges(status.lastStatus));
const filtered = computed(() => filterChangelogReleases(CHANGELOG_RELEASES, activeComp.value, keyword.value));
const totalItems = computed(() =>
  filtered.value.reduce((acc, rel) => acc + rel.sections.reduce((s, sec) => s + sec.items.length, 0), 0)
);

function closeModal(): void {
  ui.hideModal('changelog-modal');
}

function selectComp(id: ChangelogCompId): void {
  activeComp.value = id;
}
</script>

<template>
  <ModalFrame id="changelog-modal" labelledby="changelog-modal-title" size="modal-lg" @close="closeModal()">
    <div class="modal-head">
      <h2 id="changelog-modal-title">全栈版本与更新日志汇总</h2>
      <button class="icon-btn" aria-label="关闭" @click="closeModal()"><AppIcon name="x" /></button>
    </div>
    <div class="modal-body cl-body">
      <div class="cl-live-box" role="region" aria-label="组件版本总览">
        <div class="cl-live-head">
          <span class="cl-live-title">各组件当前运行版本 / 最新基线版本</span>
          <span class="cl-live-sub">{{ status.lastStatus ? '已连站点实时对表' : '未连接站点（仅展示最新基线版本）' }}</span>
        </div>
        <div class="cl-live-grid">
          <div v-for="b in liveBadges" :key="b.comp" class="cl-live-chip" :class="{ 'is-match': b.upToDate }">
            <span class="cl-chip-name">{{ b.label }}</span>
            <span class="cl-chip-ver">
              <strong>{{ b.current }}</strong>
              <span class="cl-chip-target">最新 {{ b.latest }}</span>
            </span>
          </div>
        </div>
      </div>

      <div class="cl-toolbar">
        <div class="cl-tabs" role="tablist" aria-label="按组件筛选更新日志">
          <button
            v-for="tab in CHANGELOG_TABS"
            :key="tab.id"
            type="button"
            class="chip"
            :class="{ ok: activeComp === tab.id }"
            :data-cl-comp="tab.id"
            :aria-selected="activeComp === tab.id"
            @click="selectComp(tab.id)"
          >
            {{ tab.label }}
          </button>
        </div>
        <div class="cl-search-row">
          <input
            id="changelog-search"
            v-model="keyword"
            type="search"
            placeholder="搜索版本号、特性、ADR 或问题编号（如 0.1.57、Ubuntu、校审、#403）…"
            aria-label="搜索更新日志"
          >
          <span id="changelog-count" class="cl-count">{{ filtered.length }} 个版本批次 · {{ totalItems }} 条记录</span>
        </div>
      </div>

      <div v-if="filtered.length === 0" id="changelog-empty" class="empty-hint">
        没有匹配的更新记录，请尝试清空搜索词或切换「全部组件」。
      </div>

      <div v-else id="changelog-list" class="cl-list">
        <section v-for="rel in filtered" :key="rel.id" class="cl-release-card">
          <div class="cl-release-head">
            <div>
              <div class="cl-release-title">{{ rel.headline }}</div>
              <div class="cl-release-meta">{{ rel.date }}</div>
            </div>
            <span class="tag-pill">{{ rel.tag }}</span>
          </div>
          <div v-for="sec in rel.sections" :key="rel.id + ':' + sec.comp" class="cl-comp-group">
            <div class="cl-comp-head">
              <span class="cl-comp-name">{{ sec.compLabel }}</span>
              <span class="st-pill ok">v{{ sec.version }}</span>
            </div>
            <ul class="cl-items">
              <li v-for="(item, idx) in sec.items" :key="idx">{{ item }}</li>
            </ul>
          </div>
        </section>
      </div>
    </div>
    <div class="modal-foot">
      <button type="button" @click="closeModal()">关闭</button>
    </div>
  </ModalFrame>
</template>
