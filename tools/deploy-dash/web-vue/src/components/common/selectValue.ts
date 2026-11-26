// 下拉框「现在选着哪一项」：<select v-select-value="当前值">。
// 旧页面是画完选项以后写 sel.value = 当前值，只改选中状态。用 :value 或选项上的 :selected 绑定的话，框架还会在元素上多写一个
// value / selected 属性（旧页面没有），所以改用这个指令：选项画好、每次重画以后，把选中项对回当前值。
import type { ObjectDirective } from 'vue';

function apply(el: HTMLSelectElement, value: string): void {
  if (el.value !== value) el.value = value;
}

export const vSelectValue: ObjectDirective<HTMLSelectElement, string> = {
  mounted: (el, binding) => apply(el, binding.value),
  updated: (el, binding) => apply(el, binding.value)
};
