<script setup lang="ts">
// 前置校验卡片的内容（旧的 collabAssignCheckBoxHtml）：6 类校验项，过了标绿，没过标红并写出原因。
// frozen 时只按画出来那一刻算一次（check 阶段旧实现不修补它），否则跟着每次重画重算（assign 阶段）。
import { computed } from 'vue';
import { validateCollabPlan } from '../../domain/collabPlan.js';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabPill from './CollabPill.vue';

type Loose = CollabData;
const props = defineProps<{ frozen?: boolean }>();
const collab = useCollabStore();

function build() {
  const plan = collab.planFromDraft() as Loose;
  const check = validateCollabPlan(plan);
  const byRule: Record<string, string[]> = {};
  for (let i = 0; i < check.errors.length; i++) {
    const e = check.errors[i];
    if (!byRule[e.rule]) byRule[e.rule] = [];
    byRule[e.rule].push(e.message);
  }
  const rules = [
    { label: '组标识与成员人数', errs: (byRule.group_id || []).concat(byRule.member_count || []) },
    { label: '成员 location 唯一且合法', errs: (byRule.location || []).concat(byRule.location_dup || []) },
    { label: '自有库两两不重叠', errs: (byRule.db_overlap || []).concat(byRule.db_dup || []).concat(byRule.db_range || []) },
    { label: '至少一个成员有自有库', errs: byRule.no_owned || [] },
    { label: '成员工程代号一致', errs: byRule.code_mismatch || [] },
    { label: '中继与对外下载地址合法', errs: (byRule.broker_host || []).concat(byRule.advertise_bad || []).concat(byRule.advertise_dup || []) }
  ];
  return {
    badge: check.ok ? { tone: 'ok', text: '全部通过' } : { tone: 'bad', text: check.errors.length + ' 项没过' },
    items: rules.map((r) => ({ label: r.label, errs: r.errs.join('；'), bad: r.errs.length > 0 }))
  };
}
const frozenView = props.frozen ? build() : null;
const v = computed(() => {
  if (frozenView) return frozenView;
  void collab.paint;
  return build();
});
</script>

<template>
  <div class="ct-card-head"><h3 class="ct-card-title">前置校验</h3><CollabPill :tone="v.badge.tone" :text="v.badge.text" /></div>
  <ul class="collab-check">
    <li v-for="it in v.items" :key="it.label"><template v-if="it.bad"><CollabPill tone="bad" text="不过" /> <b>{{ it.label }}</b>：{{ it.errs }}</template><template v-else><CollabPill tone="ok" text="通过" /> {{ it.label }}</template></li>
  </ul>
</template>
