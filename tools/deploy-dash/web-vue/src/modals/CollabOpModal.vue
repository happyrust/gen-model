<script setup lang="ts">
// 异地协同的解散、移出、轮换确认弹窗（旧的 #collab-op-modal）。逻辑在 collabStore：标题、步骤、确定按钮在 s.op，
// 哪一块显示看 s.opKind，确定能不能点看 opOkOn()。两个输入框的值以页面上的为准（契约 C10），
// 协同页登记的读写函数按 id 现读现写；弹窗里一有输入就重画确定按钮（旧的 collabOpSync）。
import { computed } from 'vue';
import ModalFrame from '../components/common/ModalFrame.vue';
import { useCollabStore } from '../stores/collabStore';

const collab = useCollabStore();
const v = computed(() => {
  void collab.paint;
  const s = collab.s;
  return { kind: s.opKind, op: s.op, okOn: collab.opOkOn() };
});
</script>

<template>
  <ModalFrame id="collab-op-modal" labelledby="collab-op-title" size="ct-modal" @close="collab.opCancel()" @input="collab.opSync()" @change="collab.opSync()">
    <div class="modal-head">
      <h2 id="collab-op-title">{{ v.op.heading || '请确认' }}</h2>
    </div>
    <div id="collab-op-body" class="modal-body">
      <div id="collab-op-dissolve" :class="{ hidden: v.kind !== 'dissolve' }">
        <ul id="collab-dissolve-steps" class="ct-op-steps"><li v-for="(t, i) in v.op.dissolveSteps" :key="i">{{ t }}</li></ul>
        <p class="ct-op-bad">解散后各站不再互相同步。别站库的副本仍是只读，需要手工清除。</p>
        <label class="ct-op-label" for="collab-dissolve-input"><span id="collab-dissolve-label">{{ v.op.dissolveLabel || '输入组标识确认' }}</span> <input id="collab-dissolve-input" type="text" autocomplete="off" spellcheck="false"></label>
        <p class="card-note">一个成员失败不影响其他成员；失败的会列出来，可再操作。</p>
      </div>
      <div id="collab-op-remove" :class="{ hidden: v.kind !== 'remove' }">
        <ul id="collab-remove-steps" class="ct-op-steps"><li v-for="(t, i) in v.op.removeSteps" :key="i">{{ t }}</li></ul>
        <label class="check" for="collab-remove-rotate"><input id="collab-remove-rotate" type="checkbox">移出后轮换全组密钥</label>
        <p class="card-note">建议勾上：它还知道旧密钥。</p>
      </div>
      <div id="collab-op-rotate" :class="{ hidden: v.kind !== 'rotate' }">
        <ul id="collab-rotate-steps" class="ct-op-steps"><li v-for="(t, i) in v.op.rotateSteps" :key="i">{{ t }}</li></ul>
        <p class="ct-op-warn">轮换期间大约十几秒会有验签失败，收敛后恢复。密钥只留在本页内存，不回显。</p>
      </div>
    </div>
    <div class="modal-foot">
      <button id="collab-op-cancel" type="button" @click="collab.opCancel()">取消</button>
      <button id="collab-op-ok" type="button" :class="v.op.okClass" :disabled="!v.okOn" :aria-disabled="v.okOn ? undefined : 'true'" @click="collab.opOk()">{{ v.op.okLabel }}</button>
    </div>
  </ModalFrame>
</template>
