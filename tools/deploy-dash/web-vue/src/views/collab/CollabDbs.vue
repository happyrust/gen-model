<script setup lang="ts">
// 一个成员的自有库勾选（旧的 collabDbsHtml）。父组件按「库号清单有几个 | 读取出错的话」给它换 key（旧的 collabFillDbs 重画记号），
// 记号没变就不重建，人勾过的不会被刷掉；外面那一层的高亮跟着草稿里的 location_dbs 画。
import { computed } from 'vue';
import { vCheckedAttr } from '../../components/common/checkedAttr';
import { collabDbList, collabDraftMember, collabMemberKey } from '../../domain/collabPlan.js';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabBtn from './CollabBtn.vue';

type Loose = CollabData;
const props = defineProps<{ memberKey: string }>();
const collab = useCollabStore();

// ---- 画出来那一刻的样子 ----
const m: Loose = collabDraftMember(collab.s.draft, props.memberKey);
const err = String(m?.dbnumsErr || '');
const key: string = m ? collabMemberKey(m) : '';
const have0 = new Set<number>(collabDbList(m?.location_dbs));
// 清单可能只返回部分库号。保留现有分配，只有用户取消勾选才从草稿移除。
const labels = new Map<number, string>();
for (const db of m?.dbnums || []) {
  const n = Number(db?.dbnum ?? db);
  if (Number.isInteger(n) && db != null) labels.set(n, db.name || '');
}
for (const n of have0) if (!labels.has(n)) labels.set(n, '清单未返回');
const pills = Array.from(labels, ([n, name]) => ({ n, label: [n, name].join(' ').trim(), checked0: have0.has(n) }));
const mode = m?.dbnums == null ? 'loading' : err ? 'err' : pills.length ? 'list' : 'none';

// 勾选框外面那一层的高亮（旧实现在 collabOnDb 里跟着勾选框切换）
const have = computed(() => {
  void collab.paint;
  return new Set(m ? collabDbList(m.location_dbs) : []);
});
</script>

<template>
  <span v-if="mode === 'loading'" class="card-note">正在读取设计库…</span>
  <template v-else-if="mode === 'err'"><span class="field-msg err">{{ err }}</span> <CollabBtn act="reload-dbs" :data-member="key" label="再读一次" kind="btn-sm" /></template>
  <span v-else-if="mode === 'none'" class="card-note">这个站点没有设计库，可以只收不发。</span>
  <template v-else>
    <div class="ct-dbs-head">自有设计库 · {{ have.size ? '已选 ' + have.size + ' 个' : '未选择，本站只收不发' }}</div>
    <div class="collab-dbs"><label v-for="p in pills" :key="p.n" class="ct-db-pill" :class="{ 'ct-db-pill-on': have.has(p.n) }"><input v-checked-attr="p.checked0" type="checkbox" :data-collab-db="p.n" :data-member="key" :value="p.n"><span>{{ p.label }}</span></label></div>
  </template>
</template>
