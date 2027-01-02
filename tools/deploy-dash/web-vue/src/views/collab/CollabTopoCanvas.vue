<script setup lang="ts">
// 组状态的拓扑图（旧的 collabPaintTopo 后半段）：宿主元素里的卡片和连线由 topoMount 按 key 就地更新，
// 轮询重画时已有的元素不重建、动画不重头开始。布局和连线由组状态页算好传进来（model），
// 列表视图下传 null，这里不动；布局超限时只写原因和「改看列表」。模板里宿主元素保持是空的。
import { onMounted, ref, watch } from 'vue';
import type { CollabData } from '../../stores/collabStore';
import { useTopoWidth } from './useTopoWidth';
import { topoMount } from './topoMount';

const props = defineProps<{ model: CollabData }>();
const host = ref<HTMLElement | null>(null);
const emit = defineEmits<{ resize: [width: number] }>();
watch(useTopoWidth(host), width => emit('resize', width));

function paint(): void {
  const el = host.value;
  const model = props.model;
  if (!el || !model) return;
  if (model.overflow) {
    if (el.dataset.mode !== 'overflow') {
      el.dataset.mode = 'overflow';
      el.style.height = '';
      const why = document.createElement('p');
      why.className = 'ct-overflow';
      why.textContent = String(model.reason);
      const back = document.createElement('p');
      back.className = 'ct-overflow';
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'btn-sm';
      btn.setAttribute('data-collab-act', 'view-list');
      btn.textContent = '改看列表';
      back.appendChild(btn);
      el.textContent = '';
      el.append(why, back);
    }
    return;
  }
  if (el.dataset.mode !== 'canvas') {
    el.dataset.mode = 'canvas';
    el.textContent = '';
  }
  topoMount(el, model.mount);
}
onMounted(paint);
watch(() => props.model, paint, { flush: 'post' });
</script>

<template>
  <div ref="host" data-collab-topo-host class="ct-host" role="group" aria-label="协同拓扑，选择站点或连线查看详情"></div>
</template>
