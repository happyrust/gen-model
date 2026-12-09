<script setup lang="ts">
// 数据库存储架构版本不一致时的阻断确认弹窗（支持强制写入、取消并切换配置、取消）。
import ModalFrame from '../components/common/ModalFrame.vue';
import AppIcon from '../components/icons/AppIcon.vue';
import { useStorageVersionGateStore } from '../stores/storageVersionGate';

const gate = useStorageVersionGateStore();
</script>

<template>
  <ModalFrame id="storage-version-modal" role="alertdialog" labelledby="sv-modal-title" describedby="sv-modal-desc" @close="gate.cancelModal()">
    <div class="modal-head">
      <h2 id="sv-modal-title">数据库存储版本不兼容</h2>
      <button class="icon-btn" type="button" aria-label="关闭" :disabled="gate.busy" @click="gate.cancelModal()"><AppIcon name="x" /></button>
    </div>
    <div class="modal-body">
      <div class="cmp-diff-banner changed">
        <span>目标数据库中的 <code>storage_version:current</code> 与当前 <code>aios-database</code> 期望版本不一致，已暂停「{{ gate.triggerLabel || '启动后端' }}」。</span>
      </div>
      <div v-if="gate.check" class="cmp-kv">
        <span class="k">数据库</span><span class="v">{{ gate.check.addr || '—' }}（{{ gate.check.ns || '—' }} / {{ gate.check.db || '—' }}）</span>
        <span class="k">库中版本</span><span class="v is-warn">{{ gate.check.stored == null ? '未记录' : `v${gate.check.stored}` }}</span>
        <span class="k">后端期望</span><span class="v is-same">v{{ gate.check.expected }}</span>
        <template v-if="gate.check.reason">
          <span class="k">检测说明</span><span class="v is-warn">{{ gate.check.reason }}</span>
        </template>
        <template v-if="gate.check.schema_version != null">
          <span class="k">表结构版</span><span class="v">v{{ gate.check.schema_version }}</span>
        </template>
        <template v-if="gate.check.shape">
          <span class="k">库内口径</span><span class="v">{{ gate.check.shape }}</span>
        </template>
        <template v-if="gate.check.rebuild">
          <span class="k">升级说明</span><span class="v">{{ gate.check.rebuild }}</span>
        </template>
      </div>
      <p id="sv-modal-desc" class="modal-desc">
        若连错了数据库或项目命名空间，请点「取消并切换配置」前去修改；若确认该库已完成迁移或需要继续使用，可点「强制写入并启动」（仅合并更新 <code>storage_version:current.version</code>，不会清空库内业务数据）。
      </p>
    </div>
    <div id="sv-modal-err" class="field-msg err modal-err" role="alert">{{ gate.errMsg }}</div>
    <div class="modal-foot">
      <button id="sv-cancel-btn" type="button" :disabled="gate.busy" @click="gate.cancelModal()">取消</button>
      <button id="sv-config-btn" type="button" class="primary" :disabled="gate.busy" @click="gate.cancelAndOpenConfig()">取消并切换配置</button>
      <button id="sv-force-btn" type="button" class="danger-solid" :disabled="gate.busy" @click="gate.forceWriteAndContinue()">{{ gate.busy ? '写入中…' : '强制写入并启动' }}</button>
    </div>
  </ModalFrame>
</template>
