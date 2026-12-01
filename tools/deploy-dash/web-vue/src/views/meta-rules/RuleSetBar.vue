<script setup lang="ts">
import { ref } from 'vue';
import { useMetaRulesStore } from '../../stores/metaRulesStore';

const store = useMetaRulesStore();
const creating = ref(false);
const newName = ref('');
const newDesc = ref('');
const cloneFrom = ref('');

function openCreate(): void {
  creating.value = true;
  newName.value = '';
  newDesc.value = '';
  cloneFrom.value = store.selectedSetId || '';
}

async function submitCreate(): Promise<void> {
  const name = newName.value.trim();
  if (!name) return;
  const created = await store.createRuleSet(name, newDesc.value.trim(), cloneFrom.value || undefined);
  if (created) creating.value = false;
}

function onSelectChange(e: Event): void {
  const val = (e.target as HTMLSelectElement).value;
  if (val) void store.selectRuleSet(val);
}
</script>

<template>
  <div class="mr-bar">
    <div class="mr-field mr-bar-grow">
      <label for="mr-set-select">当前编辑规则库</label>
      <div class="select-wrap">
        <select id="mr-set-select" class="mr-select" :value="store.selectedSetId" :disabled="!store.state?.ruleSets?.length" @change="onSelectChange">
          <option v-if="!store.state?.ruleSets?.length" value="">（暂无规则库）</option>
          <option v-for="s in (store.state?.ruleSets || [])" :key="s.meta.id" :value="s.meta.id">
            {{ s.meta.name }} (rev {{ s.meta.revision }} · {{ s.classCount }} 类 / {{ s.dnCount }} 口径 / {{ s.dqMaterialCount ?? 0 }} 电气材料){{ s.isBound ? ' [已绑定]' : '' }}
          </option>
        </select>
      </div>
    </div>

    <span id="mr-binding-badge" class="tag-pill" :data-tip="store.state?.activeChecksumSha256 ? 'SHA256: ' + store.state.activeChecksumSha256 : undefined">
      <template v-if="store.state?.binding">
        站点绑定：{{ store.state.binding.ruleSetId }} · rev {{ store.state.binding.boundRevision }} · {{ store.state.activeChecksumSha256.slice(0, 8) }}
      </template>
      <template v-else>未绑定规则库</template>
    </span>

    <button id="btn-mr-new-set" type="button" class="btn-sm" @click="openCreate">新建 / 克隆…</button>
    <button id="btn-mr-bind-set" type="button" class="btn-sm primary" :disabled="!store.selectedSetId || store.isSelectedBound" @click="store.bindRuleSet(store.selectedSetId)">
      {{ store.isSelectedBound ? '已生效' : '绑定生效' }}
    </button>
    <button id="btn-mr-delete-set" type="button" class="btn-sm danger" :disabled="!store.selectedSetId || store.isSelectedBound" @click="store.deleteRuleSet(store.selectedSetId)">删除</button>
  </div>

  <form v-if="creating" id="mr-new-set-form" class="mr-form" @submit.prevent="submitCreate">
    <div class="mr-field mr-bar-grow">
      <label for="mr-new-set-name">新规则库名称</label>
      <input id="mr-new-set-name" v-model="newName" type="text" placeholder="例如：二期装置规则库" required>
    </div>
    <div class="mr-field mr-bar-grow">
      <label for="mr-new-set-desc">说明（可选）</label>
      <input id="mr-new-set-desc" v-model="newDesc" type="text" placeholder="用途或来源备注">
    </div>
    <div class="mr-field">
      <label for="mr-new-set-clone">基于已有规则库克隆</label>
      <div class="select-wrap">
        <select id="mr-new-set-clone" v-model="cloneFrom">
          <option value="">空白规则库</option>
          <option v-for="s in (store.state?.ruleSets || [])" :key="s.meta.id" :value="s.meta.id">{{ s.meta.name }}</option>
        </select>
      </div>
    </div>
    <button id="btn-mr-new-set-submit" type="submit" class="btn-sm primary">创建</button>
    <button id="btn-mr-new-set-cancel" type="button" class="btn-sm ghost" @click="creating = false">取消</button>
  </form>
</template>
