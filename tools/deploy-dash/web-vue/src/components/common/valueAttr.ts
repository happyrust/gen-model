// 输入框标记里的 value 属性：<input v-value-attr="画出来时的值">。
// 旧页面的协同向导是拼标记整段画的，输入框带着画那一刻的 value 属性，之后人改了只动框里的值、属性不动，
// 重画也不会把人改过的值改回去。框架的 :value 每次重画都会把值对回绑定的状态（契约 C10），走查录的页面结构又记着这个属性，
// 所以挂上去时写一次属性：还没被改过的输入框跟着属性显示这个值，之后由人改，和旧页面一样。
import type { ObjectDirective } from 'vue';

export const vValueAttr: ObjectDirective<HTMLInputElement, string | number> = {
  mounted(el, binding) {
    el.setAttribute('value', String(binding.value ?? ''));
  }
};
