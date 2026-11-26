<script setup lang="ts">
// 旧的 openDriftList()：点「配置不一致 N」标签弹出的清单，列出面板配置和后端配置对不上的各项，底下给「去后端设置」。清单是打开那一刻的。
import { useStatusStore } from '../../stores/statusStore';
import AppIcon from '../icons/AppIcon.vue';

defineProps<{ drift: Array<{ key: string; want: unknown; have: unknown }> }>();

const status = useStatusStore();
</script>

<template>
  <div class="pop-title">面板配置和后端配置有 {{ drift.length }} 项不一致</div>
  <div v-for="(d, i) in drift" :key="i" class="pop-row warn"><AppIcon name="alert" cls="sm" /><span class="pop-row-text">{{ d.key }}<span class="pop-row-sub">应当是 {{ d.want }}，现在是 {{ d.have }}</span></span></div>
  <div class="pop-sep"></div>
  <button type="button" class="pop-item" data-pop-act="config" data-svc="backend" @click="status.openServiceConfig('backend')"><AppIcon name="gear" />去后端设置</button>
</template>
