<script setup lang="ts">
import { computed, reactive, ref, watch } from 'vue';
import { useMetaRulesStore, type DqMaterialRule } from '../../stores/metaRulesStore';

const store = useMetaRulesStore();
const editing = ref(false);
watch(() => store.selectedSetId, () => {
  editing.value = false;
});
const dqForm = reactive({
  itemId: '',
  catrName: '',
  standerNum: '',
  code: '',
  name: '',
  desc: '',
  unit: '',
  unitEn: '',
  count: '',
  level: '',
  enabled: true
});

const totalPages = computed(() => Math.max(1, Math.ceil((store.dqTotal || 0) / store.dqLimit)));

function openAdd(): void {
  editing.value = true;
  dqForm.itemId = `dq-m-${Date.now().toString(36)}`;
  dqForm.catrName = '';
  dqForm.standerNum = '';
  dqForm.code = '';
  dqForm.name = '';
  dqForm.desc = '';
  dqForm.unit = '';
  dqForm.unitEn = '';
  dqForm.count = '';
  dqForm.level = 'QA2';
  dqForm.enabled = true;
}

function openEdit(r: DqMaterialRule): void {
  editing.value = true;
  dqForm.itemId = r.itemId;
  dqForm.catrName = r.catrName;
  dqForm.standerNum = r.standerNum || '';
  dqForm.code = r.code || '';
  dqForm.name = r.name || '';
  dqForm.desc = r.desc || '';
  dqForm.unit = r.unit || '';
  dqForm.unitEn = r.unitEn || '';
  dqForm.count = r.count || '';
  dqForm.level = r.level || '';
  dqForm.enabled = r.enabled;
}

async function saveDq(): Promise<void> {
  const itemId = dqForm.itemId.trim();
  const catrName = dqForm.catrName.trim();
  if (!itemId || !catrName) return;
  const ok = await store.upsertDqMaterial(itemId, {
    catrName,
    standerNum: dqForm.standerNum.trim() || null,
    code: dqForm.code.trim() || null,
    name: dqForm.name.trim() || null,
    desc: dqForm.desc.trim() || null,
    unit: dqForm.unit.trim() || null,
    unitEn: dqForm.unitEn.trim() || null,
    count: dqForm.count.trim() || null,
    level: dqForm.level.trim() || null,
    enabled: dqForm.enabled
  });
  if (ok) editing.value = false;
}
</script>

<template>
  <div>
    <div class="mr-toolbar">
      <div class="mr-search">
        <input id="mr-dq-search" v-model="store.dqQuery" type="search" placeholder="搜索元件等级 / 物项码 / 名称 / 质保等级…" @keyup.enter="store.loadDqMaterials(1)">
      </div>
      <button id="btn-mr-dq-search" type="button" class="btn-sm" @click="store.loadDqMaterials(1)">查询</button>
      <span class="card-note">共 {{ store.dqTotal }} 条</span>
      <div class="db-spacer"></div>
      <button id="btn-mr-add-dq" type="button" class="btn-sm primary" :disabled="!store.selectedSetId" @click="openAdd">+ 新增电气材料</button>
    </div>

    <form v-if="editing" id="mr-dq-form" class="mr-form" @submit.prevent="saveDq">
      <div class="mr-field"><label for="mr-dq-item-id">条目 ID</label><input id="mr-dq-item-id" v-model="dqForm.itemId" type="text" required></div>
      <div class="mr-field mr-bar-grow"><label for="mr-dq-catr">元件等级名称 (CATR/SPRE)</label><input id="mr-dq-catr" v-model="dqForm.catrName" type="text" placeholder="/ACP1000-LS-1-2" required></div>
      <div class="mr-field"><label for="mr-dq-code">物项代码</label><input id="mr-dq-code" v-model="dqForm.code" type="text" placeholder="CFL00005"></div>
      <div class="mr-field mr-bar-grow"><label for="mr-dq-name">名称</label><input id="mr-dq-name" v-model="dqForm.name" type="text"></div>
      <div class="mr-field"><label for="mr-dq-std">标准号</label><input id="mr-dq-std" v-model="dqForm.standerNum" type="text"></div>
      <div class="mr-field"><label for="mr-dq-unit">单位 / UNIT</label><input id="mr-dq-unit" v-model="dqForm.unit" type="text" placeholder="套"></div>
      <div class="mr-field"><label for="mr-dq-unit-en">UNIT(英)</label><input id="mr-dq-unit-en" v-model="dqForm.unitEn" type="text" placeholder="Set"></div>
      <div class="mr-field mr-bar-grow"><label for="mr-dq-count">数量 / 表达式</label><input id="mr-dq-count" v-model="dqForm.count" type="text" placeholder="2 或 RPRO TLEN /450"></div>
      <div class="mr-field"><label for="mr-dq-level">质保等级</label><input id="mr-dq-level" v-model="dqForm.level" type="text" placeholder="QA2"></div>
      <div class="mr-field mr-bar-grow"><label for="mr-dq-desc">DESIGNATION</label><input id="mr-dq-desc" v-model="dqForm.desc" type="text"></div>
      <label class="mr-inline-check" for="mr-dq-enabled"><input id="mr-dq-enabled" v-model="dqForm.enabled" type="checkbox"> 启用</label>
      <button id="btn-mr-dq-save" type="submit" class="btn-sm primary">保存</button>
      <button id="btn-mr-dq-cancel" type="button" class="btn-sm ghost" @click="editing = false">取消</button>
    </form>

    <div class="table-scroll mr-table-scroll">
      <table class="data-table">
        <thead>
          <tr><th>ID</th><th>元件等级名称</th><th>物项代码</th><th>名称</th><th>数量</th><th>单位</th><th>质保</th><th></th></tr>
        </thead>
        <tbody id="mr-dq-tbody">
          <tr v-for="r in store.dqMaterials" :key="r.itemId" :data-item="r.itemId">
            <td class="cell-mono">{{ r.itemId }}</td>
            <td class="cell-mono">{{ r.catrName }}</td>
            <td class="cell-mono">{{ r.code || '（空）' }}</td>
            <td>{{ r.name || r.desc || '-' }}</td>
            <td class="cell-mono">{{ r.count || '-' }}</td>
            <td>{{ r.unit || r.unitEn || '-' }}</td>
            <td><span class="chip" :class="{ ok: r.enabled }">{{ r.level || (r.enabled ? '启用' : '停用') }}</span></td>
            <td class="col-act">
              <span class="mr-actions">
                <button type="button" class="btn-sm ghost" @click="openEdit(r)">编辑</button>
                <button type="button" class="btn-sm danger" @click="store.deleteDqMaterial(r.itemId)">删除</button>
              </span>
            </td>
          </tr>
          <tr v-if="!store.dqMaterials.length"><td colspan="8" class="empty-cell">暂无电气大宗材料规则</td></tr>
        </tbody>
      </table>
    </div>

    <div class="mr-pager">
      <span class="card-note">第 {{ store.dqPage }} / {{ totalPages }} 页</span>
      <button id="btn-mr-dq-prev" type="button" class="btn-sm" :disabled="store.dqPage <= 1" @click="store.loadDqMaterials(store.dqPage - 1)">上一页</button>
      <button id="btn-mr-dq-next" type="button" class="btn-sm" :disabled="store.dqPage >= totalPages" @click="store.loadDqMaterials(store.dqPage + 1)">下一页</button>
    </div>
  </div>
</template>
