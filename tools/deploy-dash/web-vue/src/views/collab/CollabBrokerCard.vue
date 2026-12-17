<script setup lang="ts">
// 向导第 1 步右栏：选一台中继、组标识、监听端口、防火墙命令（旧的 collabBrokerCardHtml）。
// 旧实现只在外壳画出来时拼一次，之后只修补单选的高亮和「组标识撞了」的提示：这里的组件随外壳重建，
// 画出来时在 setup 里取一次快照，输入框的值之后由人改（契约 C10）。
import { computed } from 'vue';
import { vCheckedAttr } from '../../components/common/checkedAttr';
import { vValueAttr } from '../../components/common/valueAttr';
import { collabAllGroups, collabBrokerChoices, collabFirewallText, collabGroupIdConflict, collabIntendGroupId } from '../../domain/collabPlan.js';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabBtn from './CollabBtn.vue';
import CollabPill from './CollabPill.vue';

type Loose = CollabData;
const collab = useCollabStore();
const s = collab.s;

// ---- 画出来那一刻的样子 ----
const choices = collabBrokerChoices(s.fleet || []);
const gid: string = collabIntendGroupId(s.draft);
const conflict = collabGroupIdConflict(gid, s.draft && s.draft.project_code, collabAllGroups(s.projects));
const radios = choices.map(c => ({
  name: c.name, pill: c.pill, origin: c.server.origin, on0: s.draft.brokerOrigin === c.server.origin, disabled: !c.selectable
}));
const port = (s.draft && s.draft.brokerPort) || 1883;
const readonly = !!(s.draft && s.draft.mode === 'add');
// 「组标识撞了」的提示先按画出来时算，之后组标识或端口一改由 collabStore 的 patchBrokerMsg 重算
s.brokerMsg = conflict.conflict ? '组标识和工程「' + conflict.project_code + '」的组撞了' : '';

// ---- 之后会被修补的部分 ----
const live = computed(() => {
  void collab.paint;
  return { origin: (s.draft && s.draft.brokerOrigin) || '', msg: s.brokerMsg, fw: collabFirewallText(s.draft, s.fleet) };
});
</script>

<template>
  <div class="collab-stack">
    <div class="ct-radio-list">
      <template v-if="radios.length">
        <label v-for="r in radios" :key="r.origin" class="ct-radio-row" :class="{ 'ct-radio-row-on': live.origin === r.origin }"><input v-checked-attr="r.on0" type="radio" name="collab-broker" data-collab-field="broker" :value="r.origin" :disabled="r.disabled"><span class="ct-radio-name">{{ r.name }}</span><CollabPill :tone="r.pill.tone" :text="r.pill.text" /></label>
      </template>
      <p v-else class="card-note">没有服务器报 broker.v1。面板服务版本较旧，或还没读到。</p>
    </div>
    <div class="ct-field-grid2"><label class="ct-field"><span>组标识 (group_id)</span><input v-value-attr="gid" type="text" data-collab-field="group-id" :readonly="readonly"></label><label class="ct-field"><span>监听端口</span><input v-value-attr="port" type="number" min="1" max="65535" data-collab-field="port"></label></div>
    <p class="field-msg" :class="{ err: !!live.msg }" data-collab-broker-msg role="status">{{ live.msg }}</p>
    <div v-if="live.fw" class="collab-fw"><div class="ct-fw-head"><span>防火墙命令（在 Broker 服务器放行端口）</span><CollabBtn act="copy-fw" label="复制命令" kind="btn-sm" /></div><textarea readonly rows="2" aria-label="中继防火墙命令" v-text="live.fw"></textarea></div>
  </div>
</template>
