<script setup lang="ts">
// 组上操作（启停推拉）没全做成时逐个成员的结果：谁做成了、谁没做成和原因；「重试没做成的」只发给没做成的那几台。
import { computed } from 'vue';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabPill from './CollabPill.vue';

type Loose = CollabData;
const collab = useCollabStore();

const r = computed(() => {
  void collab.paint;
  const o: Loose = collab.s.opResult;
  if (!o) return null;
  return { title: o.title as string, rows: (o.rows || []) as Loose[], canRetry: !!(o.resumable || (o.act && o.failed?.length)), dis: collab.s.busy };
});
</script>

<template>
  <section v-if="r" class="ct-card ct-op-result" data-collab-op-result>
    <div class="ct-card-head">
      <h3 class="ct-card-title">{{ r.title }}</h3>
      <div class="ct-detail-acts">
        <button v-if="r.canRetry" type="button" class="primary btn-sm" data-collab-act="op-retry-failed" :aria-disabled="r.dis ? 'true' : undefined">重试没做成的</button>
        <button type="button" class="btn-sm" data-collab-act="op-result-close">关闭</button>
      </div>
    </div>
    <div class="table-scroll">
      <table class="data-table">
        <thead><tr><th>成员</th><th>结果</th><th>步骤</th><th>说明</th></tr></thead>
        <tbody>
          <tr v-for="row in r.rows" :key="row.key"><td>{{ row.name }}</td><td><CollabPill :tone="row.cls" :text="row.word" /></td><td>{{ row.step }}</td><td>{{ row.message || '正常' }}</td></tr>
        </tbody>
      </table>
    </div>
  </section>
</template>
