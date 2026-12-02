// 勾选框标记里的 checked 属性：<input type="checkbox" v-checked-attr="画出来时勾没勾">。
// 旧页面的清单是拼标记整段画的，画的那一刻勾着的行带 checked 属性，之后点击只改勾选状态、属性不动；
// 框架的 :checked 只改勾选状态、不写属性。走查录的页面结构记着这个属性，所以挂上去时写一次：
// 还没被点过的勾选框会跟着属性勾上，之后的勾选由人点，和旧页面一样。
import type { ObjectDirective } from 'vue';

export const vCheckedAttr: ObjectDirective<HTMLInputElement, boolean> = {
  mounted(el, binding) {
    if (binding.value) el.setAttribute('checked', '');
    else el.removeAttribute('checked');
  }
};
