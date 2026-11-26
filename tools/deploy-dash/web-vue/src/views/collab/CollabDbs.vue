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
const mode: 'loading' | 'err' | 'none' | 'list' = !m || m.dbnums == null ? 'loading' : (m.dbnumsErr ? 'err' : (!m.dbnums.length ? 'none' : 'list'));
const err: string = m && m.dbnumsErr ? String(m.dbnumsErr) : '';
const key: string = m ? collabMemberKey(m) : '';
const have0 = new Set(m ? collabDbList(m.location_dbs) : []);
const pills = mode === 'list'
  ? m.dbnums.map((d: Loose) => {
    const n = Number(d.dbnum);
    return { n, label: String(n) + (d.name ? ' ' + d.name : ''), checked0: have0.has(n) };
  })
  : [];

// 勾选框外面那一层的高亮（旧实现在 collabOnDb 里跟着勾选框切换）
const have = computed(() => {
  void collab.paint;
  return new Set(m ? collabDbList(m.location_dbs) : []);
});
</script>

<template>
  <span v-if="mode === 'loading'" class="card-note">正在读取设计库…</span>
  <template v-else-if="mode === 'err'"><span class="field-msg err">{{ err }}</span> <CollabBtn act="reload-dbs" label="再读一次" kind="btn-sm" /></template>
  <span v-else-if="mode === 'none'" class="card-note">这个站点没有设计库，可以只收不发。</span>
  <template v-else>
    <div class="ct-dbs-head">自有设计库（只勾选由本站写入的库；不勾表示只接收对端库）：</div>
    <div class="collab-dbs"><label v-for="p in pills" :key="p.n" class="ct-db-pill" :class="{ 'ct-db-pill-on': have.has(p.n) }"><input v-checked-attr="p.checked0" type="checkbox" :data-collab-db="p.n" :data-member="key" :value="p.n"><span>{{ p.label }}</span></label></div>
  </template>
</template>
