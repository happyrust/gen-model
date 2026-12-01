<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import ModalFrame from '../../components/common/ModalFrame.vue';
import { siteKey, siteTitle } from '../../domain/servers.js';
import { useFleetStore } from '../../stores/fleetStore';
import { useMetaRulesStore, type RuleSetSummary } from '../../stores/metaRulesStore';
import { useUiStore } from '../../stores/uiStore';

const fleet = useFleetStore();
const store = useMetaRulesStore();
const ui = useUiStore();

const sourceSite = ref('');
const sourceSets = ref<RuleSetSummary[]>([]);
const sourceSetId = ref('');
const sourceErr = ref('');
const nameOverride = ref('');
const bindAfter = ref(true);
let reqSeq = 0;

const siteChoices = computed(() =>
  (fleet.sites || [])
    .filter((s) => s.state !== 'missing')
    .map((s) => ({ key: siteKey(s) as string, label: siteTitle(s) + (s.is_default ? '（默认站点）' : '') }))
);

async function loadSource(): Promise<void> {
  const seq = ++reqSeq;
  sourceErr.value = '';
  const res = await store.fetchSiteRuleSets(sourceSite.value);
  if (seq !== reqSeq || !ui.isModalOpen('mr-copy-site-modal')) return;
  sourceSets.value = res.items;
  sourceErr.value = res.error;
  sourceSetId.value = sourceSets.value[0]?.meta.id || '';
}

watch(() => [fleet.activeBase, fleet.curSite], () => {
  sourceSite.value = '';
  sourceSets.value = [];
  sourceSetId.value = '';
  sourceErr.value = '';
});

watch([() => ui.isModalOpen('mr-copy-site-modal'), sourceSite], ([open]) => {
  if (open) {
    if (sourceSite.value && !siteChoices.value.some((s) => s.key === sourceSite.value)) {
      sourceSite.value = '';
    }
    void loadSource();
  }
});

async function submitCopy(): Promise<void> {
  if (!sourceSetId.value) return;
  await store.copyFromSite(sourceSite.value, sourceSetId.value, nameOverride.value, bindAfter.value);
}
</script>

<template>
  <ModalFrame id="mr-copy-site-modal" labelledby="mr-copy-title" @close="store.closeCopyFromSite()">
    <div class="modal-head">
      <h2 id="mr-copy-title">从其他站点复制规则库</h2>
    </div>
    <div class="modal-body">
      <div v-if="sourceErr" id="mr-copy-err" class="db-banner warn" role="status">读取源站点规则库失败：{{ sourceErr }}</div>
      <div class="mr-field">
        <label for="mr-copy-site-select">源站点</label>
        <div class="select-wrap">
          <select id="mr-copy-site-select" v-model="sourceSite">
            <option v-if="!siteChoices.length" value="">默认站点</option>
            <option v-for="s in siteChoices" :key="s.key" :value="s.key">{{ s.label }}</option>
          </select>
        </div>
      </div>
      <div class="mr-field">
        <label for="mr-copy-set-select">源规则库</label>
        <div class="select-wrap">
          <select id="mr-copy-set-select" v-model="sourceSetId">
            <option v-if="!sourceSets.length" value="">（该站点暂无可读规则库）</option>
            <option v-for="r in sourceSets" :key="r.meta.id" :value="r.meta.id">
              {{ r.meta.name }} (rev {{ r.meta.revision }} · {{ r.classCount }} 类 / {{ r.dnCount }} 口径 / {{ r.dqMaterialCount ?? 0 }} 电气材料)
            </option>
          </select>
        </div>
      </div>
      <div class="mr-field">
        <label for="mr-copy-name">目标新名称（可选）</label>
        <input id="mr-copy-name" v-model="nameOverride" type="text" placeholder="留空则沿用源规则库名称">
      </div>
      <label class="mr-inline-check" for="mr-copy-bind">
        <input id="mr-copy-bind" v-model="bindAfter" type="checkbox"> 导入后立即绑定并热更新到当前站点
      </label>
    </div>
    <div class="modal-foot">
      <button id="btn-mr-copy-cancel" type="button" @click="store.closeCopyFromSite()">取消</button>
      <button id="btn-mr-copy-submit" type="button" class="primary" :disabled="!sourceSetId || store.copyBusy" @click="submitCopy">
        {{ store.copyBusy ? '复制中…' : '确认复制' }}
      </button>
    </div>
  </ModalFrame>
</template>
