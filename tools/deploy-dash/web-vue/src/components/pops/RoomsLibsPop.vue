<script setup lang="ts">
// 旧的 openRoomsLibs()：房间页「所在库」按钮的弹层。清单里出现过的库各一项，可多选，点一项弹层不关；
// 「不按库筛」是 pop-item，点了清掉筛选，弹层和旧实现一样跟着关掉。
import { useRoomsStore } from '../../stores/roomsStore';
import AppIcon from '../icons/AppIcon.vue';

const rooms = useRoomsStore();
</script>

<template>
  <div class="pop-title">只看这些库的房间（可多选）</div>
  <button
    v-for="o in rooms.libChoices"
    :key="o.key"
    type="button"
    class="rooms-lib-opt"
    role="menuitemcheckbox"
    :aria-checked="o.on ? 'true' : 'false'"
    :data-lib="o.key"
    @click="rooms.toggleLib(o.key)"
  ><span class="rooms-lib-box" aria-hidden="true"><AppIcon name="check" cls="sm" /></span><span class="rooms-lib-name">{{ o.label }}</span><span class="rooms-lib-n">{{ o.n }} 间</span></button>
  <div class="pop-sep"></div>
  <button type="button" class="pop-item" @click="rooms.clearLibs()"><AppIcon name="x" />不按库筛</button>
</template>
