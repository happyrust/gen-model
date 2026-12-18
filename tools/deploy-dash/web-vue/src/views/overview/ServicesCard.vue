<script setup lang="ts">
// 「服务」卡片：标题旁的「自动重启」开关（服务守护，规范 045）和版本对比的摘要，右边的对比下拉框和几个版本按钮，下面是服务表。
// 接替旧的 renderServices、renderWatchdogToggle，以及 renderEmpty 里服务表的那一段。
// 和版本、升级有关的几个按钮看着默认站点以外的站点时置灰（旧的 renderUpgradeEntries），点了只亮出原因。
import { computed, ref } from 'vue';
import { SVC_ORDER, watchdogToggleView } from '../../domain/status.js';
import { vSelectValue } from '../../components/common/selectValue';
import AppIcon from '../../components/icons/AppIcon.vue';
import { useFleetStore } from '../../stores/fleetStore';
import { useStatusStore } from '../../stores/statusStore';
import { useUiStore } from '../../stores/uiStore';
import { useUpgradeStore } from '../../stores/upgradeStore';
import ServiceRow from './ServiceRow.vue';
import BootStartPanel from './BootStartPanel.vue';

// 代理答复里的一项：字段按接口约定取，这一层不逐个定类型
type Data = any;

const ui = useUiStore();
const fleet = useFleetStore();
const status = useStatusStore();
const upgrade = useUpgradeStore();

// 「自动重启」开关。代理不会守护时整个不出：老代理不自动重启，不能让人以为它会
const wd = computed(() => {
  // 手上有没有令牌要现读（别的标签页可能改过），跟着每秒的时刻重算
  void ui.now;
  return watchdogToggleView(fleet.agentInfo, status.ctx ? status.lastStatus : null, status.connNow, !!fleet.getActiveToken());
});

const cmp = computed(() => upgrade.cmpSelect);
const entry = computed(() => upgrade.entries);
const pkgDirEl = ref<HTMLInputElement | null>(null);
async function onPkgDir(e: Event): Promise<void> {
  const inp = e.target as HTMLInputElement;
  try {
    await upgrade.handleComparePackageDir(inp.files);
  } finally {
    inp.value = '';
  }
}
function onCmpChange(e: Event): void {
  const sel = e.target as HTMLSelectElement;
  // 选的是「添加…」：不算换了对比对象，下拉框回到原来那一项
  if (!upgrade.onCompareServerChange(sel.value)) sel.value = cmp.value.value;
}

// 服务按固定次序排：数据库、后端、rs-server、前端，不认识的排最后
const rows = computed<Data[]>(() => {
  const st = status.lastStatus;
  if (!st || !status.ctx) return [];
  const idx = (s: Data) => { const i = (SVC_ORDER as string[]).indexOf(s.name); return i < 0 ? 99 : i; };
  return (st.services || []).slice().sort((a: Data, b: Data) => idx(a) - idx(b));
});
</script>

<template>
  <section id="services-card" class="panel-card" aria-label="服务">
    <div class="card-head">
      <div class="card-head-left">
        <h2 class="card-title">服务</h2>
        <button id="wd-toggle" type="button" class="toggle-wrap" :class="{ hidden: !wd.show }" role="switch" :aria-checked="wd.on ? 'true' : 'false'" :aria-disabled="wd.off ? 'true' : undefined" :data-tip="wd.tip || undefined" @click="status.toggleWatchdog()">
          <span id="wd-switch" class="switch" :class="{ on: wd.on }"></span>
          <span>自动重启</span>
          <span id="wd-desc" class="toggle-desc">{{ wd.desc }}</span>
        </button>
        <span id="pkg-cmp-summary" class="card-note">{{ upgrade.cmpSummary }}</span>
      </div>
      <div class="card-tools">
        <div class="select-wrap cmp-srv-wrap" :data-tip="cmp.tip"><select id="cmp-server-select" v-select-value="cmp.value" aria-label="对比其他服务器版本" :disabled="cmp.off" @change="onCmpChange"><option v-for="o in cmp.options" :key="o.value" :value="o.value">{{ o.label }}</option></select></div>
        <input id="pkg-compare-dir" ref="pkgDirEl" type="file" class="hidden" webkitdirectory multiple @change="onPkgDir">
        <button id="btn-pkg-compare" class="btn-sm ghost" :aria-disabled="entry['btn-pkg-compare'].off ? 'true' : undefined" :data-tip="entry['btn-pkg-compare'].tip" @click="pkgDirEl && pkgDirEl.click()"><AppIcon name="folder" cls="sm" />对比本地包…</button>
        <button id="btn-open-upgrade" class="btn-sm ghost" :aria-disabled="entry['btn-open-upgrade'].off ? 'true' : undefined" :data-tip="entry['btn-open-upgrade'].tip || undefined" @click="upgrade.openUpgradeModal('backend')"><AppIcon name="upload" cls="sm" />版本推送…</button>
        <button id="btn-refresh-versions" class="btn-sm ghost icon-only" aria-label="刷新版本信息" :aria-disabled="entry['btn-refresh-versions'].off ? 'true' : undefined" :data-tip="entry['btn-refresh-versions'].tip" @click="upgrade.refreshVersionsAndPeer()"><AppIcon name="restart" cls="sm" /></button>
      </div>
    </div>
    <BootStartPanel />
    <div class="table-scroll">
      <table class="svc-table">
        <thead>
          <tr>
            <th class="col-svc">服务</th>
            <th class="col-state">状态</th>
            <th class="col-hist">近 15 分钟</th>
            <th class="col-cpu num">CPU</th>
            <th class="col-mem num">内存</th>
            <th class="col-up">已运行</th>
            <th class="col-ver">版本</th>
            <th class="col-act"><span class="sr-only">操作</span></th>
          </tr>
        </thead>
        <tbody id="services-tbody">
          <template v-if="!status.ctx">
            <template v-if="status.connNow === 'loading'">
              <tr v-for="i in 4" :key="i"><td colspan="8"><span class="skel skel-bar"></span></td></tr>
            </template>
            <tr v-else><td colspan="8" class="empty-cell">还没有拿到过这台服务器的状态</td></tr>
          </template>
          <tr v-else-if="!rows.length"><td colspan="8" class="empty-cell">这套里还没有服务</td></tr>
          <template v-else>
            <ServiceRow v-for="s in rows" :key="s.name" :s="s" :ctx="status.ctx" />
          </template>
        </tbody>
      </table>
    </div>
  </section>
</template>
