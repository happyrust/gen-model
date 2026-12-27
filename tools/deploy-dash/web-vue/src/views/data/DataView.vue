<script setup lang="ts">
// 「数据管理」页（ADR-109）：所有子页共用写模式。视图常驻页面，切页只切换 .hidden，
// 进页时读一次库的概况和表清单（boot.ts 登记）。
import { computed } from 'vue';
import AppIcon from '../../components/icons/AppIcon.vue';
import { useDataStore } from '../../stores/dataStore';
import { useFleetStore } from '../../stores/fleetStore';
import { useUiStore } from '../../stores/uiStore';
import DbLegacyExportPane from './DbLegacyExportPane.vue';
import DbMigrationPane from './DbMigrationPane.vue';
import DbQueryPane from './DbQueryPane.vue';
import DbRecordDrawer from './DbRecordDrawer.vue';
import DbRecordsPane from './DbRecordsPane.vue';
import DbTablesPane from './DbTablesPane.vue';

const ui = useUiStore();
const fleet = useFleetStore();
const data = useDataStore();
const summary = computed(() => {
  const i = data.info;
  if (!i || i.state !== 'ok') return '';
  return [i.version, `${i.ns} / ${i.db}`, `${i.tables} 张表`].filter(Boolean).join(' · ');
});
</script>

<template>
  <section id="view-data" class="panel-card db-view" :class="{ hidden: ui.curView !== 'data', 'db-writing': data.writeMode }" aria-label="数据管理">
    <div class="card-head">
      <div class="card-head-left">
        <h2 class="card-title">数据管理</h2>
        <nav class="seg-tabs" aria-label="数据管理">
          <button id="db-tab-explore" class="seg-btn" :class="{ active: data.section === 'explore' }" @click="data.section = 'explore'">表浏览</button>
          <button id="db-tab-query" class="seg-btn" :class="{ active: data.section === 'query' }" @click="data.section = 'query'">查询</button>
          <button id="db-tab-migration" class="seg-btn" :class="{ active: data.section === 'migration' }" @click="data.section = 'migration'">数据迁移</button>
          <button id="db-tab-legacy-export" class="seg-btn" :class="{ active: data.section === 'legacy-export' }" @click="data.section = 'legacy-export'">旧库镜像</button>
        </nav>
        <span id="db-summary" class="card-note">{{ summary }}</span>
      </div>
      <div class="card-tools">
        <button v-if="data.writeMode" id="btn-db-write-exit" class="btn-sm" @click="data.exitWriteMode()">退出写模式</button>
        <template v-else>
          <span class="tag-pill">只读</span>
          <button id="btn-db-write-enter" class="btn-sm" :aria-disabled="data.writeAllowed ? undefined : 'true'" :data-tip="data.writeAllowed ? '用 root 账号改数据：每次执行都要确认、进审计' : '这台服务器的代理关掉了写模式（agent.toml 的 db_write）'" @click="data.enterWriteMode()">写模式…</button>
        </template>
        <button class="btn-sm ghost icon-only" aria-label="刷新" data-tip="重读库的情况和表清单" @click="data.enter()"><AppIcon name="restart" cls="sm" /></button>
      </div>
    </div>
    <div v-if="data.writeMode" id="db-write-banner" class="db-banner bad db-write-banner" role="status">
      <AppIcon name="alert" cls="sm" />
      <template v-if="data.section === 'legacy-export'"><b>写模式</b>：只写入确认框中指定的独立旧库，闲置 15 分钟自动退出。</template>
      <template v-else><b>写模式 · root</b>：{{ data.targetText() }}。执行的语句会直接改站点在用的库，闲置 15 分钟自动退出。</template>
    </div>
    <div v-if="data.problem" id="db-problem" class="db-banner warn" role="status">{{ data.problem }}</div>
    <div class="db-explore" :class="{ hidden: data.section !== 'explore' }">
      <DbTablesPane />
      <DbRecordsPane />
    </div>
    <DbQueryPane :class="{ hidden: data.section !== 'query' }" />
    <DbMigrationPane v-if="data.section === 'migration' && ui.curView === 'data'" :key="fleet.epoch" />
    <DbLegacyExportPane v-if="data.section === 'legacy-export' && ui.curView === 'data'" :key="fleet.epoch" />
    <DbRecordDrawer />
  </section>
</template>
