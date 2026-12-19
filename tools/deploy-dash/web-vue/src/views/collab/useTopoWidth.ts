import { onBeforeUnmount, onMounted, ref, type Ref } from 'vue';

// 面板常驻，切换视图和收起侧栏都可能改变画布宽度，不能只听窗口 resize。
export function useTopoWidth(host: Ref<HTMLElement | null>) {
  const width = ref(0);
  let observer: ResizeObserver | undefined;
  onMounted(() => {
    if (!host.value || typeof ResizeObserver === 'undefined') return;
    observer = new ResizeObserver(([entry]) => {
      if (entry?.contentRect.width) width.value = Math.floor(entry.contentRect.width);
    });
    observer.observe(host.value);
  });
  onBeforeUnmount(() => observer?.disconnect());
  return width;
}
