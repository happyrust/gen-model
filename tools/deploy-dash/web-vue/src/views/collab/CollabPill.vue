<script setup lang="ts">
// 旧的 collabPill(tone, text)：tone 是 ok / warn / bad / off / dis 这几种颜色
defineProps<{ tone: string; text: string }>();
</script>

<template>
  <span class="st-pill" :class="tone">{{ text }}</span>
</template>
