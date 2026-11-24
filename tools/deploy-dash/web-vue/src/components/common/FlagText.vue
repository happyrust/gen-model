<script setup lang="ts">
// 旧的 flagHtml(text, tone)：卡片脚注里的一句话。有色调（bad / warn）时是带图标的标记，没有色调时只是文字、外面不包东西。
import AppIcon from '../icons/AppIcon.vue';

defineProps<{ text: string; tone?: string }>();
</script>

<template>
  <span v-if="tone" class="flag" :class="tone"><AppIcon :name="tone === 'bad' ? 'x' : 'alert'" cls="sm" />{{ text }}</span>
  <template v-else>{{ text }}</template>
</template>
