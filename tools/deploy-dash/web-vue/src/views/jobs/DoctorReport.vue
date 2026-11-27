<script setup lang="ts">
// 自检的结论（旧的 doctorHtml）：一句话（能不能启动）、没过的每一项（查的是什么、结果、下一步、配置项）、几条说明。
import { computed } from 'vue';
import AppIcon from '../../components/icons/AppIcon.vue';

interface DoctorProblem {
  what?: string;
  checked?: string;
  result?: string;
  next?: string;
  field?: string;
}
const props = defineProps<{ doctor: { can_start?: boolean; problems?: DoctorProblem[]; notes?: string[] } }>();

const v = computed(() => {
  const d = props.doctor;
  const probs = d.problems || [], notes = d.notes || [];
  const head = d.can_start === false ? { cls: 'bad', icon: 'x', text: `现在不能启动：${probs.length} 项要处理` }
    : probs.length ? { cls: 'warn', icon: 'alert', text: `可以启动；有 ${probs.length} 项要留意` }
    : { cls: 'ok', icon: 'check', text: '自检通过，可以启动' };
  const items = probs.map((p) => ({
    what: p.what || '',
    kv: ([['查的是', p.checked], ['结果', p.result], ['下一步', p.next], ['配置项', p.field]] as Array<[string, string | undefined]>).filter((x) => x[1])
  }));
  return { head, items, notes };
});
</script>

<template>
  <div class="doc"><div class="doc-head" :class="v.head.cls"><AppIcon :name="v.head.icon" />{{ v.head.text }}</div><div v-for="(it, i) in v.items" :key="i" class="doc-item"><div class="doc-what">{{ it.what }}</div><div v-if="it.kv.length" class="doc-kv"><template v-for="(x, k) in it.kv" :key="k"><span class="k">{{ x[0] }}</span><span>{{ x[1] }}</span></template></div></div><ul v-if="v.notes.length" class="doc-notes"><li v-for="(n, i) in v.notes" :key="i">{{ n }}</li></ul></div>
</template>
