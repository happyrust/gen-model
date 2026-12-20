<script setup lang="ts">
import { useUiStore } from '../../stores/uiStore';
import { computed, ref, watch } from 'vue';
import { useDeploymentStore } from '../../stores/deploymentStore';
import { useFleetStore } from '../../stores/fleetStore';
import { useSiteStore } from '../../stores/siteStore';
import { useStatusStore } from '../../stores/statusStore';
import ServiceHelp from './ServiceHelp.vue';
const flow = useDeploymentStore();
const fleet = useFleetStore();
const site = useSiteStore();
const status = useStatusStore();
const ui = useUiStore();
const titles = ['准备部署', '配置工程', '启动与初始化'];
const tips = [
  '本机指运行部署面板的电脑。可在本机或获授权的外部设备上打开面板，请填写部署电脑上的 E3D 目录、工程代号和 MDB。',
  '工程目录和版本决定如何读取工程。MDB 决定加载哪组数据库，选错时设计库或房间可能不全。',
  '服务启动后会先读取系统库和字典库。必备数据就绪后自动进入监控部署面板，设计库模型可以随后按需生成。'
];
const title = ref<HTMLElement>();
const creating = computed(() => flow.first || flow.draft.newSite);
const canNew = computed(() => fleet.agentInfo?.caps?.includes('sites.v1'));
watch(() => flow.step, () => title.value?.focus(), { flush: 'post' });
</script>

<template>
  <section class="guide panel-card" aria-label="快速部署">
    <header><strong>快速部署</strong><span>网页 · 本机 · {{ fleet.curSite || '默认站点' }}</span>
      <button class="btn-sm ghost" @click="flow.finish()">退出向导</button>
    </header>
    <div class="guide-grid">
      <nav aria-label="部署步骤">
        <button v-for="(name, i) in titles" :key="name" :disabled="i+1 > flow.step || flow.busy"
          :aria-current="i+1 === flow.step ? 'step' : undefined" @click="flow.go(i+1)">
          <b>{{ i+1 < flow.step ? '✓' : i+1 }}</b><span>{{ name }}</span>
        </button>
      </nav>
      <div class="guide-body">
        <div class="guide-heading">
          <h2 ref="title" tabindex="-1">{{ titles[flow.step - 1] }}</h2>
          <button class="btn-sm" :disabled="flow.loading" @click="flow.refresh()">重新检查</button>
        </div>
        <p v-if="flow.step > 1 && flow.resourceNotice" class="guide-note" role="status">
          <strong>资源提醒</strong> · {{ flow.resourceNotice }}。
        </p>
        <template v-if="flow.step === 1">
          <p>在本机完成配置和初始化，再到监控部署面板查看房间、生成模型、验收元数据和三维数据接口。</p>
          <dl>
            <dt>监控代理</dt><dd :class="{ 'guide-ok': flow.connected }">{{ flow.connected ? '已连接' : '等待连接' }}</dd>
            <dt>部署目录</dt><dd>{{ status.lastStatus?.stack?.root || (flow.connected ? '代理未提供路径' : '等待检查') }}</dd>
            <dt>当前工程</dt><dd>{{ flow.first ? '首次部署，尚未配置' : flow.project?.name || '等待检查' }}</dd>
          </dl>
          <p v-if="flow.registeredSites != null" class="guide-note">
            目标主机 · {{ status.lastStatus?.host?.cores || '未知' }} 个逻辑核心 ·
            物理内存 {{ status.lastStatus?.host?.mem_total_gb?.toFixed(1) ?? '未知' }} GiB ·
            已登记 {{ flow.registeredSites }} 站 · 预计同时运行 {{ Math.max(1, flow.registeredSites + (flow.first || flow.draft.newSite ? 1 : 0)) }} 站
          </p>
          <section class="guide-checks" aria-label="环境体检">
            <strong>环境体检</strong><span>当前站点 · 自动检查</span>
            <div v-for="check in flow.checks" :key="check.label" class="guide-check">
              <span>{{ check.label }}</span>
              <span :class="'check-' + check.tone">{{ check.tone === 'warn' ? '注意 · ' : '' }}{{ check.detail }}</span>
            </div>
          </section>
          <fieldset v-if="!flow.first && flow.project?.name">
            <legend>部署方式</legend>
            <label><input v-model="flow.draft.newSite" type="radio" :value="false"> 继续部署当前站点</label>
            <label><input v-model="flow.draft.newSite" type="radio" :disabled="!canNew" :value="true"> 新建独立站点{{ canNew ? '' : '（需支持多站点的代理）' }}</label>
          </fieldset>
          <button v-if="!flow.connected" @click="status.retryNow()">重新连接</button>
        </template>
        <template v-else-if="flow.step === 2 && creating">
          <p>点下方「配置工程并核对站点」。填写存放各工程的上级目录，检测目录后选择工程并填写数字代号。</p>
          <p>默认启用房间计算，工程服务允许本机和外网访问。在「高级设置」核对访问范围和端口。<span v-if="flow.registeredSites != null">资源配置已按目标主机预填，可逐项调整。</span></p>
        </template>
        <template v-else-if="flow.step === 2 || flow.step === 3">
          <dl>
            <dt>工程</dt><dd>{{ flow.project?.name }} · {{ flow.project?.code }}</dd>
            <dt>MDB</dt><dd>{{ flow.project?.mdb }}</dd>
            <dt>工程目录</dt><dd>{{ flow.project?.e3d_root }} {{ flow.project?.dir }}</dd>
          </dl>
          <button v-if="flow.step === 2" class="btn-sm" @click="ui.switchView('config')">查看站点设置</button>
          <template v-else>
            <div v-for="s in flow.services" :key="s.name" class="guide-svc">
              <span>{{ s.title || s.name }} · 端口 {{ s.port || "未提供" }}</span>
              <strong :class="{ 'guide-ok': s.state === 'ok' }">{{ s.state === 'ok' ? '正常' : s.reason || '等待启动' }}</strong>
            </div>
            <p>{{ flow.essential?.text || '正在检查必备数据' }}</p>
            <button v-if="flow.services.some(s => s.state !== 'ok')" :disabled="flow.busy || !!flow.configIssue || flow.loading || !flow.connected" @click="flow.startServices()">启动服务</button>
            <button v-if="flow.serviceIssue" class="ghost" @click="ui.switchView('overview')">查看服务日志</button>
          </template>
        </template>
        <ServiceHelp />
        <p v-if="flow.step <= 3 && flow.configIssue && !flow.loading" class="guide-note">{{ flow.configIssue }}</p>
        <p v-if="flow.issue || flow.message || status.ctx?.busyTip" role="status" class="guide-note">{{ flow.issue || flow.message || status.ctx?.busyTip }}</p>
      </div>
      <aside><strong>第 {{ flow.step }} 步 / 共 3 步</strong><p>{{ tips[flow.step-1] }}</p>
      </aside>
    </div>
    <footer>
      <button :disabled="flow.step === 1 || flow.busy" @click="flow.go(flow.step-1)">上一步</button>
      <button v-if="flow.step === 2 && creating" class="primary" :disabled="flow.busy || !!flow.issue || flow.loading" @click="site.openGuidedSite()">配置工程并核对站点</button>
      <button v-else-if="flow.step === 3" class="primary" :disabled="!flow.ready || flow.loading || flow.busy" @click="flow.showPanel(4)">进入监控部署面板 →</button>
      <button v-else class="primary" :disabled="!!flow.issue || flow.busy || flow.loading" @click="flow.go(flow.step+1)">下一步 · {{ titles[flow.step] }} →</button>
    </footer>
  </section>
</template>
