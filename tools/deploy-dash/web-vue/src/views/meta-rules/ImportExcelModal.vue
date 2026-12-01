<script setup lang="ts">
import { ref, watch } from 'vue';
import ModalFrame from '../../components/common/ModalFrame.vue';
import { useMetaRulesStore } from '../../stores/metaRulesStore';
import { useUiStore } from '../../stores/uiStore';

const store = useMetaRulesStore();
const ui = useUiStore();
const fileInput = ref<HTMLInputElement | null>(null);

watch([() => ui.isModalOpen('mr-import-modal'), () => store.importKind], () => {
  if (fileInput.value) fileInput.value.value = '';
});

async function onFileChange(e: Event): Promise<void> {
  const input = e.target as HTMLInputElement;
  const f = input.files && input.files[0];
  if (!f) {
    store.importFile = null;
    store.importPreview = null;
    return;
  }
  const buf = await f.arrayBuffer();
  store.importFile = { name: f.name, bytes: new Uint8Array(buf) };
  store.importPreview = null;
}

async function runPreview(): Promise<void> {
  if (!store.importFile) return;
  await store.previewImport(store.importFile.name, store.importFile.bytes);
}
</script>

<template>
  <ModalFrame id="mr-import-modal" labelledby="mr-import-title" describedby="mr-import-desc" size="modal-lg" @close="store.closeImport()">
    <div class="modal-head">
      <h2 id="mr-import-title">{{ store.importKind === 'excel' ? '导入布置密码本 (.xlsx)' : store.importKind === 'dq' ? '导入电气大宗材料表 (.xls / .xlsx)' : '导入公称直径对照表 (.txt)' }}</h2>
    </div>
    <div class="modal-body">
      <p id="mr-import-desc" class="modal-desc">
        目标规则库：<b>{{ store.selectedSet?.meta.name || store.selectedSetId }}</b>（先执行「预览解析」确认统计与告警，再点「确认导入」写入并热更新）。
      </p>
      <div class="mr-form">
        <div class="mr-field mr-bar-grow">
          <label for="mr-import-file">{{ store.importKind === 'dn' ? '选择文本文件 (.txt)' : store.importKind === 'dq' ? '选择 Excel 文件 (.xls / .xlsx)' : '选择 Excel 文件 (.xlsx)' }}</label>
          <input id="mr-import-file" ref="fileInput" type="file" :accept="store.importKind === 'dn' ? '.txt' : store.importKind === 'dq' ? '.xls,.xlsx' : '.xlsx'" @change="onFileChange">
        </div>
        <div class="mr-field">
          <label for="mr-import-strategy">导入策略</label>
          <div class="select-wrap">
            <select id="mr-import-strategy" v-model="store.importStrategy">
              <option value="replace">全量替换 (replace)</option>
              <option value="merge">增量合并 (merge)</option>
            </select>
          </div>
        </div>
        <button id="btn-mr-import-preview" type="button" class="btn-sm" :disabled="!store.importFile || store.importBusy" @click="runPreview">
          {{ store.importBusy ? '解析中…' : '预览解析' }}
        </button>
      </div>

      <div v-if="store.importPreview" id="mr-import-report">
        <div class="mr-stat-row">
          <span class="tag-pill">类目：{{ store.importPreview.classCount }}</span>
          <span class="tag-pill">属性：{{ store.importPreview.attrCount }}</span>
          <span class="tag-pill">口径：{{ store.importPreview.dnCount }}</span>
          <span v-if="(store.importPreview.dqMaterialCount ?? 0) > 0 || store.importKind === 'dq'" class="tag-pill">电气材料：{{ store.importPreview.dqMaterialCount ?? 0 }}</span>
          <span v-if="(store.importPreview.dqEmptyCodeCount ?? 0) > 0" class="tag-pill">空物项码：{{ store.importPreview.dqEmptyCodeCount }}</span>
          <span v-if="(store.importPreview.dqExprCountRows ?? 0) > 0" class="tag-pill">表达式数量：{{ store.importPreview.dqExprCountRows }}</span>
          <span class="tag-pill">跳过行：{{ store.importPreview.skippedRows.length }}</span>
          <span class="tag-pill">告警：{{ store.importPreview.warnings.length }}</span>
        </div>
        <div v-if="store.importPreview.warnings.length" class="db-banner warn">
          <b>解析告警（{{ store.importPreview.warnings.length }}）</b>
          <ul class="mr-issues">
            <li v-for="(w, i) in store.importPreview.warnings.slice(0, 20)" :key="i">
              {{ w.sheet ? w.sheet + ' ' : '' }}行 {{ w.rowNumber }}：{{ w.detail }}
            </li>
          </ul>
        </div>
        <div v-if="store.importPreview.skippedRows.length" class="db-banner">
          <b>已跳过不完整行（{{ store.importPreview.skippedRows.length }}）</b>
          <ul class="mr-issues">
            <li v-for="(s, i) in store.importPreview.skippedRows.slice(0, 20)" :key="i">
              {{ s.sheet ? s.sheet + ' ' : '' }}行 {{ s.rowNumber }}：{{ s.detail }}
            </li>
          </ul>
        </div>
      </div>
    </div>
    <div class="modal-foot">
      <button id="btn-mr-import-cancel" type="button" @click="store.closeImport()">取消</button>
      <button id="btn-mr-import-apply" type="button" class="primary" :disabled="!store.importPreview || store.importBusy" @click="store.applyImport()">确认导入</button>
    </div>
  </ModalFrame>
</template>
