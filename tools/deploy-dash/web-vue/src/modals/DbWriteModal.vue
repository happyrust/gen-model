<script setup lang="ts">
// 数据管理写模式的确认框（ADR-109）：每次用 root 执行之前列出目标和全部语句。内容和结果在 dataStore 的 ask / settleAsk。
import { ref, watch } from 'vue';
import ModalFrame from '../components/common/ModalFrame.vue';
import { useDataStore } from '../stores/dataStore';

const data = useDataStore();
const backed = ref(false);
watch(() => data.ask.statements, () => { backed.value = false; });
</script>

<template>
  <ModalFrame id="db-write-modal" role="alertdialog" labelledby="db-write-title" describedby="db-write-target" size="modal-lg" @close="data.settleAsk(false)">
    <div class="modal-head"><h2 id="db-write-title">{{ data.ask.title }}</h2></div>
    <div class="modal-body">
      <p id="db-write-target" class="modal-desc"><b v-if="data.ask.actionLabel">目标旧库：</b><template v-else>用 <b>root</b> 账号在这里执行：</template>{{ data.ask.target }}</p>
      <p v-if="data.ask.warn" class="db-banner warn">{{ data.ask.warn }}</p>
      <p v-if="data.ask.migration" class="card-note">操作清单（含跳过）共 {{ data.ask.statements.length }} 张表，表名和操作会记入审计。</p>
      <p v-else-if="data.ask.actionLabel" class="card-note">请核对以下操作。代理会记录本次请求和执行结果。</p>
      <p v-else class="card-note">将要执行 {{ data.ask.statements.length }} 条语句（会记进审计）：</p>
      <ol class="db-ask-list">
        <li v-for="(s, i) in data.ask.statements" :key="i"><pre class="db-code">{{ s }}</pre></li>
      </ol>
      <label v-if="data.ask.migration"><input v-model="backed" type="checkbox" id="db-migration-backup"> 我确认是同一工程，已备份目标库和附件，已暂停两端写入及结构变更。</label>
    </div>
    <div class="modal-foot">
      <button id="db-write-cancel" @click="data.settleAsk(false)">取消</button>
      <button id="db-write-ok" :disabled="data.ask.migration && !backed" class="danger-solid" @click="data.settleAsk(true)">{{ data.ask.actionLabel || (data.ask.migration ? '确认迁移' : '以 root 执行') }}</button>
    </div>
  </ModalFrame>
</template>
