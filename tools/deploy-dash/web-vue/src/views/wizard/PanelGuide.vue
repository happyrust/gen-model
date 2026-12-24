<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue';
import { useDeploymentStore } from '../../stores/deploymentStore';
import { useRoomsStore } from '../../stores/roomsStore';
import { useDbnumsStore, MAX_DBNUMS } from '../../stores/dbnumsStore';
import { useUiStore } from '../../stores/uiStore';
import { fmtFileSize } from '../../domain/core.js';
import RoomDiagnostics from './RoomDiagnostics.vue';
import ServiceHelp from './ServiceHelp.vue';
import { useStatusStore } from '../../stores/statusStore';
import { useFleetStore } from '../../stores/fleetStore';
import { serviceWebUrl } from '../../domain/status.js';

const flow = useDeploymentStore();
const db = useDbnumsStore();
const rooms = useRoomsStore();
const ui = useUiStore();
const guide = ref<HTMLElement>();
const status = useStatusStore();
const fleet = useFleetStore();
const metadata = computed(() => ui.curView === 'meta-rules');
const server = computed(() => {
  const st = status.lastStatus;
  if (!st || status.connView.wrapStale || !flow.connected) return '';
  const rs = st.services?.find((item: { name: string }) => item.name === 'rs_server');
  if (!rs || rs.enabled === false || rs.state !== 'ok') return '';
  const url = serviceWebUrl(rs, st, fleet.activeBase, fleet.origin);
  if (!url) return '';
  try {
    const target = new URL(url, location.origin);
    if (target.username || target.password || !/^https?:$/.test(target.protocol)) return '';
    target.hash = '';
    target.search = '';
    return target.href.endsWith('/') ? target.href : target.href + '/';
  } catch { return ''; }
});
function openMetadata(path: 'metadata' | 'meta-data' | 'api/docs') {
  if (server.value) window.open(server.value + path, '_blank', 'noopener,noreferrer');
}
function showMetadata() {
  ui.showPanelGuide('meta-rules');
  void nextTick(() => guide.value?.scrollIntoView?.({ block: 'nearest' }));
}
const topics = [
  { step: 4, title: '查看房间数' }, { step: 5, title: '选库生成模型' }, { step: 6, title: '打开模型' }
] as const;
const size = computed(() => {
  const ids = new Set(flow.missing);
  const missing = flow.picked.filter(row => ids.has(row.dbnum));
  return missing.length && missing.every(row => Number.isFinite(row.file_size) && row.file_size > 0)
    ? fmtFileSize(missing.reduce((n, row) => n + row.file_size, 0)) : '';
});
const receipt = computed(() => {
  const { state, loaded, total } = flow.receipt;
  const count = total ? '（' + loaded + '/' + total + '）' : '';
  return {
    idle: '', ready: '已显示关联构件' + count + (loaded < total ? '，部分构件未加载，请检查模型资源。' : '。'),
    blocked: '新窗口被拦截。请允许面板打开弹窗，再试一次。',
    loading: '正在加载模型' + count + '，请在新窗口查看进度或处理加载提示。',
    closed: '预览窗口已关闭，可以重新打开。',
    timeout: '暂未收到加载结果，请检查新窗口提示、服务端口和模型资源。',
    failed: '未能显示模型。请检查服务和设计库，或换一个房间。'
  }[state];
});
watch(() => flow.step, () => guide.value?.scrollIntoView?.({ block: 'nearest' }), { flush: 'post' });
async function inspectRules() {
  if (flow.step !== 4) flow.showPanel(4);
  rooms.rulePanelHidden = false;
  await nextTick();
  document.getElementById('rooms-rule-panel')?.scrollIntoView?.({ block: 'center' });
}
function choose(mode: 'quick' | 'all' | 'clear') {
  flow.chooseScope(mode);
  db.query = '';
}
</script>

<template>
  <section ref="guide" class="guide panel-guide panel-card" aria-label="监控部署面板使用向导">
    <div class="guide-heading">
      <strong>监控部署面板 · 使用向导</strong>
      <div class="guide-actions">
        <button v-for="t in topics" :key="t.step" class="btn-sm" :class="{ primary: !metadata && t.step === flow.step }"
          :aria-current="!metadata && t.step === flow.step ? 'step' : undefined" @click="flow.showPanel(t.step)">{{ t.title }}</button>
        <button id="guide-metadata" class="btn-sm" :class="{ primary: metadata }"
          :aria-current="metadata ? 'step' : undefined" @click="showMetadata">元数据验收</button>
      </div>
      <button class="btn-sm ghost" @click="flow.finish()">关闭提示</button>
    </div>
    <p v-if="flow.resourceNotice" class="guide-note">{{ flow.resourceNotice }}</p>
    <p v-if="!metadata && flow.loginFailed.length" class="guide-note" role="alert">
      库 {{ flow.loginFailed.join('、') }} 写入失败。请在普华重新登录（HTTP 401，site_access.login），重试时在本站账号菜单确认配对。选择已保留，不会自动写入。
      <button v-if="flow.step !== 5" class="btn-sm" @click="flow.showPanel(5)">返回重试</button>
    </p>
    <template v-if="metadata">
      <p><strong>{{ flow.project?.name }} · MDB {{ flow.project?.mdb }}</strong>　先在下方核对当前规则集和映射，再选一个已生成设计库中的构件。记录它的参考号。</p>
      <div class="guide-actions">
        <button id="guide-preview-meta" class="primary" :disabled="!server" @click="openMetadata('metadata')">打开元数据预览 ↗</button>
        <button :disabled="!server" @click="openMetadata('meta-data')">结果对比 ↗</button>
        <button id="guide-plant-data" :disabled="!server" @click="status.openServiceWeb('rs_server')">打开 Plant UI · 三维数据接口 ↗</button>
        <button :disabled="!server" @click="openMetadata('api/docs')">接口说明 ↗</button>
      </div>
      <p v-if="!server" class="guide-note" role="status">请检查代理连接和 rs-server 状态。元数据与三维数据接口需要当前站点的 rs-server。</p>
      <ol>
        <li>元数据预览中选专业和对象类，输入参考号，点「生成预览」。打开实例详情，查看属性与 JSON。若没有实例，点「诊断范围」核对类型和范围。</li>
        <li>三维数据接口在 Plant UI 的「创建 → 普通提资」。先搜索参考号并选中构件，填写标题，选择匹配的提资内容，点「添加」再点「预览」。验收不点「提交」。</li>
        <li>核对两边的工程、参考号、实例编码和关键属性。实例非空且数据一致才算通过。外网使用者还需从授权设备复查页面和模型。</li>
      </ol>
      <p>预览接口顺序为 GET /api/metadata/meta → POST /api/metadata/previews → GET /api/metadata/previews/{id}。使用任务返回的 previewId，检查状态为 done 和实际实例内容。</p>
    </template>
    <template v-else-if="flow.step === 4">
      <div class="guide-summary">
        <span>在册房间 <b>{{ flow.roomCount ?? '—' }}</b></span>
        <span v-if="flow.panels">面板就绪 <b>{{ flow.panels.ready }}/{{ flow.panels.total }}</b></span>
        <button class="btn-sm" :disabled="!!flow.serviceIssue" @click="rooms.openPlantUiRoom('')">打开完整房间树 ↗</button>
        <button class="btn-sm" @click="inspectRules">查看识别规则</button>
      </div>
      <p>下方「房间」页可搜房间号、名称和编号。点击房间号可在 Plant UI 定位，左侧房间树显示在册总数。要显示三维构件，请先选库。</p>
      <p>关键字和节点类型决定识别哪些房间，搜索层数影响面板数量。先预览规则。重新初始化会清理房间数据，取消重建仍会保留已保存的规则。</p>
    </template>
    <template v-else-if="flow.step === 5">
      <p>在下方「设计库」勾选要显示的库。范围越大，通常越耗时、占用空间越多。已有模型可直接使用。</p>
      <div class="guide-actions">
        <button :disabled="flow.busy || flow.loading || !flow.recommendation.ids.length" @click="choose('quick')">选用推荐库 {{ flow.recommendation.ids.join('、') }}</button>
        <button :disabled="flow.busy || flow.loading || !db.design.length || db.design.length > MAX_DBNUMS" @click="choose('all')">选择全部设计库（{{ db.design.length }}）</button>
        <button class="ghost" :disabled="flow.busy || flow.loading" @click="choose('clear')">清空选择</button>
      </div>
      <p>{{ flow.recommendation.reason }}</p>
      <div class="guide-actions">
        <strong>已选 {{ flow.draft.selected.length }} 个库 · {{ flow.waitingCatalog || flow.inQueue ? '待核对' : '待生成' }} {{ flow.missing.length }} 个</strong>
        <span v-if="size">源文件 {{ size }}</span>
        <button v-if="flow.missing.length" class="primary" :disabled="flow.busy || !!flow.issue || flow.loading" @click="flow.generate()">
          {{ flow.loginFailed.length ? '仅重试未完成库 ' + flow.retry.join('、') : db.initActive ? '正在生成…' : flow.inQueue ? '等待后台任务' : flow.waitingCatalog ? '等待清单同步' : '生成所选模型' }}
        </button>
        <button v-if="flow.available.length" :disabled="flow.busy || flow.loading || !!flow.serviceIssue" @click="flow.showPanel(6)">查看已有模型 · {{ flow.available.join('、') }} →</button>
      </div>
    </template>
    <template v-else>
      <p v-if="!flow.draft.selected.length">先点「选库生成模型」选择有构件的设计库。也可以直接点面板上方的 plant-ui 打开模型树。</p>
      <p v-else>在册房间 <b>{{ flow.roomCount ?? '—' }}</b> 间 · 所选库中已有模型可预览 <b>{{ flow.loading ? '—' : flow.previews.length }}</b> 间。{{ flow.libraryCoverage }}</p>
      <div class="guide-actions">
        <button v-if="!flow.preview && !flow.loading" class="primary" @click="flow.showPanel(5)">去选设计库 →</button>
        <select v-if="flow.preview" id="guide-room" :value="flow.preview.room.refno" aria-label="选择房间"
          @change="flow.chosen = ($event.target as HTMLSelectElement).value">
          <option v-for="p in flow.previews" :key="p.room.refno" :value="p.room.refno">{{ p.room.room_num }} {{ p.room.name }} ({{ p.room.refno }}) · {{ p.members }} 个构件</option>
        </select>
        <button v-if="flow.preview" class="primary" :disabled="!!flow.issue || flow.busy || flow.loading" @click="flow.openPreview()">打开 Plant UI 查看模型 ↗</button>
        <button :disabled="!!flow.serviceIssue" @click="rooms.openPlantUiRoom('')">打开完整房间树 ↗</button>
      </div>
      <p v-if="flow.preview?.room.missing_panel_refnos?.length" class="guide-note">该房间仍有面板未就绪，已关联的构件可以单独显示。</p>
      <p v-if="receipt" role="status" :class="flow.opened ? 'guide-ok' : 'guide-note'">{{ receipt }}</p>
      <p>超过 200 个模型时，在左上角核对数量并确认加载。打开模型后，在房间树展开专业和构件，用眼睛图标控制显示。没有可预览房间时，可从面板上方的 plant-ui 进入模型树，或返回「选库生成模型」。</p>
    </template>
    <p v-if="!metadata && (flow.issue || flow.message) && !(flow.step === 6 && !flow.draft.selected.length && !flow.serviceIssue)" class="guide-note" role="status">{{ flow.issue || flow.message }}
      <button class="btn-sm" :disabled="flow.loading" @click="flow.refresh()">重新检查</button>
    </p>
    <RoomDiagnostics v-if="!metadata" @rules="inspectRules" />
    <ServiceHelp />
    <div class="guide-shortcuts">
      <span>继续探索</span>
      <button class="link-btn" @click="ui.switchView('overview')">概览与日志 · 自检和启停服务</button>
      <button class="link-btn" @click="ui.switchView('queue')">增量任务 · 查看排队进度</button>
      <button class="link-btn" @click="ui.switchView('jobs')">任务记录 · 查失败原因</button>
      <button class="link-btn" @click="ui.switchView('config')">设置 · 调整服务配置</button>
    </div>
  </section>
</template>
