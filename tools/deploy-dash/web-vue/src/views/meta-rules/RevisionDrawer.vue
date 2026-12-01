<script setup lang="ts">
import { fmtDateTime } from '../../domain/core.js';
import { useMetaRulesStore } from '../../stores/metaRulesStore';

const store = useMetaRulesStore();
</script>

<template>
  <aside v-if="store.revisionsOpen" id="mr-revisions-drawer" class="db-drawer mr-rev-drawer" aria-label="规则库版本历史">
    <div class="db-drawer-head">
      <b class="db-drawer-title">版本历史 · {{ store.selectedSet?.meta.name || store.selectedSetId }}</b>
      <button id="btn-mr-revisions-close" type="button" class="btn-sm ghost" @click="store.closeRevisions()">关闭</button>
    </div>
    <div class="db-drawer-body">
      <p class="card-note">每次修改、导入或回滚均会生成完整快照，可随时回滚到历史修订版本；若当前规则库正在绑定使用中，回滚后立即热更新生效。</p>
      <div class="table-scroll">
        <table class="data-table mr-rev-table">
          <thead>
            <tr><th class="num">版本</th><th>动作</th><th>摘要</th><th>操作人</th><th>时间</th><th></th></tr>
          </thead>
          <tbody id="mr-revisions-tbody">
            <tr v-for="r in store.revisions" :key="r.revision">
              <td class="num cell-mono">rev {{ r.revision }}</td>
              <td class="cell-mono">{{ r.action }}</td>
              <td class="mr-rev-summary">{{ r.summary }}</td>
              <td>{{ r.operator }}</td>
              <td class="cell-muted" :data-tip="r.createdAt">{{ fmtDateTime(r.createdAt) }}</td>
              <td class="col-act">
                <button
                  type="button"
                  class="btn-sm danger"
                  :disabled="r.revision === store.currentRevision"
                  @click="store.rollbackTo(r.revision)"
                >回滚至此</button>
              </td>
            </tr>
            <tr v-if="!store.revisions.length"><td colspan="6" class="empty-cell">暂无历史记录</td></tr>
          </tbody>
        </table>
      </div>
    </div>
  </aside>
</template>
