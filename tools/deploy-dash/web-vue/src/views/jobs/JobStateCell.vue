<script setup lang="ts">
// 任务的状态（旧的 jobStateHtml）：在跑、排队、完成、失败（带退出码）、没收下、已取消、没跑完；不认识的状态原样写出来。
// 任务列表的「状态」一列和任务结果的第一行都用它。
import { computed } from 'vue';
import AppIcon from '../../components/icons/AppIcon.vue';

const props = defineProps<{ job: { kind?: string; state?: string; exit_code?: number | null; migration_acceptance?: { passed: boolean } } }>();

interface StateView {
  /** pill：带底色的状态词；text：不认识的状态，原样写 */
  kind: 'running' | 'queued' | 'ok' | 'pill' | 'text';
  cls: string;
  icon: string;
  word: string;
  why: string;
  tip: string;
}
const plain = (kind: StateView['kind'], word = ''): StateView => ({ kind, cls: '', icon: '', word, why: '', tip: '' });
const pill = (cls: string, icon: string, word: string, why = '', tip = ''): StateView => ({ kind: 'pill', cls, icon, word, why, tip });

const v = computed<StateView>(() => {
  const j = props.job;
  if (j.state === 'running') return plain('running');
  if (j.state === 'queued') return plain('queued');
  if (j.kind === 'db_migration' && j.state === 'done' && j.exit_code === 0) {
    if (!j.migration_acceptance) return pill('warn', 'clock', '待验收');
    return j.migration_acceptance.passed ? plain('text', '验收通过') : pill('bad', 'x', '验收未通过');
  }
  if (j.state === 'done' && !j.exit_code) return plain('ok');
  if (j.kind === 'db_migration' && j.state === 'done' && j.exit_code === 7) return pill('warn', 'alert', '部分完成');
  if (j.state === 'done') return pill('bad', 'x', '失败', '退出码 ' + j.exit_code);
  if (j.state === 'rejected') return pill('warn', 'alert', '没收下', '', '发起的时候被拒绝了，没有执行');
  if (j.state === 'cancelled') return pill('off', '', '已取消');
  if (j.state === 'lost') return pill('bad', 'x', '没跑完', '', '没有留下结束记录，多半是面板程序中途重启了');
  return plain('text', j.state || '—');
});
</script>

<template>
  <span v-if="v.kind === 'running'" class="st"><span class="spin"></span>在跑</span>
  <span v-else-if="v.kind === 'queued'" class="st"><AppIcon name="clock" />排队</span>
  <span v-else-if="v.kind === 'ok'" class="st"><span class="dot ok"></span>完成</span>
  <span v-else-if="v.kind === 'pill'" class="st" :data-tip="v.tip || undefined"><span class="st-pill" :class="v.cls"><AppIcon v-if="v.icon" :name="v.icon" />{{ v.word }}</span><span v-if="v.why" class="st-why">{{ v.why }}</span></span>
  <template v-else>{{ v.word }}</template>
</template>
