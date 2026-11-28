<script setup lang="ts">
// 旧的 collabBtn(act, label, kind, off, tip)：协同页的按钮都带 data-collab-act，由整页的委托交给 collabStore.onAct；
// 灰着的只写 aria-disabled（点了由委托拦掉），和旧页面一样不用 disabled
defineProps<{ act: string; label: string; kind: string; off?: boolean; tip?: string }>();
</script>

<template>
  <button type="button" :class="kind" :data-collab-act="act" :aria-disabled="off ? 'true' : undefined" :data-tip="tip || undefined">{{ label }}</button>
</template>
