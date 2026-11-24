<script setup lang="ts">
// 旧的 icon(name, cls)：引用 SvgSprite 里的图标。cls 可以是 sm（14px）、solid 等
defineProps<{ name: string; cls?: string }>();
</script>

<template>
  <svg class="ico" :class="cls" aria-hidden="true"><use :href="'#i-' + name" /></svg>
</template>
