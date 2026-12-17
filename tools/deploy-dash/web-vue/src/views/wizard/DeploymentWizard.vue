<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue';
import { fmtFileSize } from '../../domain/core.js';
import { useDeploymentStore } from '../../stores/deploymentStore';
import { useFleetStore } from '../../stores/fleetStore';
import { useRoomsStore } from '../../stores/roomsStore';
import { useSiteStore } from '../../stores/siteStore';
import { useStatusStore } from '../../stores/statusStore';
import { deploymentReport } from '../../domain/deploymentReport';
import { useDbnumsStore, MAX_DBNUMS, downloadBlobFile } from '../../stores/dbnumsStore';
import { useUiStore } from '../../stores/uiStore';
import InitProgressPanel from '../dbnums/InitProgressPanel.vue';
import RoomDiagnostics from './RoomDiagnostics.vue';
import RoomRulePanel from '../rooms/RoomRulePanel.vue';

const flow = useDeploymentStore();
const fleet = useFleetStore();
const site = useSiteStore();
const status = useStatusStore();
const ui = useUiStore();
const rooms = useRoomsStore();
const db = useDbnumsStore();
const titles = ['准备部署', '配置工程', '启动站点', '检查房间', '生成模型', '查看部署成果'];
const tips = [
  '准备好服务器上的工程目录。完成向导后，你可以在 Plant UI 中查看模型和项目房间总数。',
  '工程目录在目标服务器上。选择工程后，从系统库中读取 MDB，确定要使用的数据库集合。',
  '站点启动后，系统会先读取系统库和字典库等必备数据。大型工程可能需要几分钟。',
  '先核对房间号和数量。若没有识别到房间，展开下方规则并预览。重新初始化会清理原有的房间数据。',
  '首次查看模型可选快速体验。完整部署请选择全部设计库，也可以在表格中自定义范围。后端可能已开始生成含房间的库，等它完成即可。其他库需确认后才会提交。',
  '核对房间树左侧的在册总数和三维视图中的模型。每次验收抽查一个房间，不代表全部设计库或面板都已通过检查。'
];
const term = ref('');
const rows = computed(() => {
  const q = term.value.trim().toLowerCase();
  return db.design.filter(d => !q || String(d.dbnum).includes(q) || String(d.name || '').toLowerCase().includes(q));
});
const title = ref<HTMLElement>();
const sizeHint = computed(() => {
  const pending = new Set(flow.missing);
  const files = flow.picked.filter(d => pending.has(d.dbnum));
  if (!files.length) return '';
  if (files.some(d => !Number.isFinite(d.file_size) || d.file_size <= 0)) return '部分源文件大小未知';
  return '待生成的源文件共 ' + fmtFileSize(files.reduce((sum, d) => sum + d.file_size, 0)) + '，请为模型和数据库预留空间';
});
function exportReport() {
  if (!flow.canReport) return;
  downloadBlobFile('部署报告-' + Date.now() + '.txt', '\uFEFF' + deploymentReport(flow), 'text/plain;charset=utf-8');
}
const creating = computed(() => flow.first || flow.draft.newSite);
const roomPanels = computed(() => flow.roomRows.reduce((sum, row) => sum + (row.panel_count || 0), 0));
const canNew = computed(() => fleet.agentInfo?.caps?.includes('sites.v1'));
watch(() => flow.step, () => { title.value?.focus(); }, { flush: 'post' });
function exit() { ui.switchView('overview'); }
const receiptText = computed(() => {
  const { state, loaded, total } = flow.receipt;
  const progress = total ? '（' + loaded + '/' + total + '）' : '';
  switch (state) {
    case 'blocked': return '浏览器拦截了新窗口。请允许此站点打开弹窗，然后重新打开预览。';
    case 'closed': return '未收到加载结果，预览窗口已关闭或连接中断。请重新打开预览。';
    case 'timeout': return '两分钟内没有收到加载结果。请检查 Plant UI 网页版本、网络和模型资源后重试。';
    case 'failed': return '模型加载失败。请检查 Plant UI 的提示，或换一个房间重试。';
    case 'loading': return '正在等待 Plant UI 加载模型' + progress + '，请在新窗口查看进度并处理加载提示。';
    case 'ready': return 'Plant UI 已加载模型' + progress + '。请在新窗口核对模型和在册总数。';
    default: return '';
  }
});
const rules = ref<HTMLDetailsElement>();
async function inspectRules() {
  if (flow.busy) return;
  if (flow.step !== 4) flow.go(4);
  rooms.rulePanelHidden = false;
  await nextTick();
  if (!rules.value) return;
  rules.value.open = true;
  rules.value.querySelector('summary')?.focus();
  rules.value.scrollIntoView({ block: 'center' });
}
</script>

<template>
  <section class="guide panel-card" aria-label="项目部署向导">
    <header><strong>项目部署向导</strong><span>{{ fleet.activeBase || fleet.pageHost }} · {{ fleet.curSite || '默认站点' }}</span>
      <button class="btn-sm ghost" @click="exit">退出向导</button>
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
          <p>确认要部署到哪台服务器。可以在顶栏切换服务器或站点。</p>
          <dl>
            <dt>监控代理</dt><dd :class="{ 'guide-ok': flow.connected }">{{ flow.connected ? '已连接' : '等待连接' }}</dd>
            <dt>部署目录</dt><dd>{{ status.lastStatus?.stack?.root || (flow.connected ? '代理未提供路径' : '等待检查') }}</dd>
            <dt>当前工程</dt><dd>{{ flow.first ? '首次部署，尚未配置' : flow.project?.name || '等待检查' }}</dd>
          </dl>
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
          <p>在配置窗口中选择工程目录，检查工程代号和 MDB，然后核对端口并确认创建。</p>
          <p>房间计算默认开启。需要修改数据库连接、端口或网络访问范围时，展开高级设置。</p>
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
              <span>{{ s.title || s.name }}</span>
              <strong :class="{ 'guide-ok': s.state === 'ok' }">{{ s.state === 'ok' ? '正常' : s.reason || '等待启动' }}</strong>
            </div>
            <p>{{ flow.essential?.text || '正在检查必备数据' }}</p>
            <button v-if="flow.serviceIssue" :disabled="flow.busy || !!flow.configIssue || flow.loading || !flow.connected" @click="flow.startServices()">启动服务</button>
            <button v-if="flow.serviceIssue" class="ghost" @click="ui.switchView('overview')">查看服务日志</button>
          </template>
        </template>
        <template v-else-if="flow.step === 4">
          <div class="guide-summary">
            <span>在册房间 <b>{{ flow.roomRows.length || '—' }}</b></span>
            <span>登记面板 <b>{{ flow.roomRows.length ? roomPanels : '—' }}</b></span>
            <span v-if="flow.panels">面板就绪 <b>{{ flow.panels.ready }}/{{ flow.panels.total }}</b></span>
          </div>
          <RoomDiagnostics :key="fleet.epoch" @rules="inspectRules" />
          <div v-if="flow.roomRows.length" class="table-scroll guide-list">
            <table class="data-table"><thead><tr><th>房间号</th><th>名称</th><th>面板数</th></tr></thead>
              <tbody><tr v-for="r in flow.roomRows" :key="r.refno"><td>{{ r.room_num }}</td><td>{{ r.name }}</td><td>{{ r.panel_count ?? '—' }}</td></tr></tbody>
            </table>
          </div>
          <details ref="rules" @toggle="rooms.rulePanelHidden = false"><summary>检查或调整房间识别规则</summary>
            <p class="guide-note">预览不会保存规则。“保存并重新初始化”会先保存规则，再询问是否清理并重建房间数据。取消重建仍会保留已保存的规则。</p>
            <RoomRulePanel prefix="rm" />
          </details>
          <label v-if="db.gate.allowShown"><input v-model="db.allowDegraded" type="checkbox"> 已了解房间模型存在缺口，继续生成</label>
        </template>
        <template v-else-if="flow.step === 5">
          <section v-if="db.loaded && !flow.loading && !db.err" class="guide-pick" aria-label="选择生成范围">
            <strong>快速体验</strong>
            <span v-if="flow.recommendation.ids.length">推荐库 {{ flow.recommendation.ids.join('、') }}</span>
            <p>{{ flow.recommendation.reason }}</p>
            <div class="guide-actions">
              <button class="btn-sm primary" :disabled="flow.busy || !flow.recommendation.ids.length" @click="flow.chooseScope('quick'); term = ''">选用推荐库</button>
              <button class="btn-sm" :disabled="flow.busy || !db.design.length || db.design.length > MAX_DBNUMS" @click="flow.chooseScope('all'); term = ''">选择全部设计库（{{ db.design.length }}）</button>
            </div>
            <p v-if="db.design.length > MAX_DBNUMS">单次最多 {{ MAX_DBNUMS }} 个，请在下方分批选择。</p>
          </section>
          <div class="guide-heading">
            <input v-model="term" type="search" placeholder="搜索库号或名称" aria-label="搜索设计库">
            <button class="btn-sm ghost" :disabled="flow.busy" @click="flow.chooseScope('clear')">清空选择</button>
          </div>
          <div class="table-scroll guide-list">
            <table class="data-table">
              <thead><tr><th>库号</th><th>名称</th><th>大小</th><th>模型</th></tr></thead>
              <tbody>
                <tr v-for="d in rows" :key="d.dbnum">
                  <td><label><input v-model="flow.draft.selected" type="checkbox" :value="d.dbnum" :disabled="flow.busy"> {{ d.dbnum }}</label></td>
                  <td>{{ d.name || '—' }}</td><td>{{ d.file_size == null ? '—' : fmtFileSize(d.file_size) }}</td>
                  <td>{{ flow.tasks.get(d.dbnum) || (d.initialized ? '已生成 · ' + (d.pieces ?? '—') + ' 构件' : '未生成') }}</td>
                </tr>
                <tr v-if="db.loaded && !rows.length"><td colspan="4">没有符合条件的设计库</td></tr>
              </tbody>
            </table>
          </div>
          <p>已选 {{ flow.draft.selected.length }} 个库 · {{ flow.waitingCatalog || flow.inQueue ? '待核对' : '待生成' }} {{ flow.missing.length }} 个</p>
          <p v-if="sizeHint && !flow.waitingCatalog && !flow.inQueue">{{ sizeHint }}</p>
          <InitProgressPanel v-if="flow.relatedJob || db.initActive" />
        </template>
        <template v-else-if="flow.step === 6">
          <div class="guide-summary">
            <span>已就绪的服务 <b>{{ flow.services.filter(s => s.state === 'ok').length }}/{{ flow.services.length }}</b></span>
            <span>已生成的库 <b>{{ flow.picked.length - flow.missing.length }}/{{ flow.draft.selected.length }}</b></span>
            <span>项目在册房间 <b>{{ flow.roomRows.length || '—' }}</b></span>
            <span>可预览房间 <b>{{ flow.loading ? '—' : flow.previews.length }}</b></span>
            <span v-if="flow.panels">面板就绪 <b>{{ flow.panels.ready }}/{{ flow.panels.total }}</b></span>
          </div>
          <p v-if="flow.libraryCoverage && !flow.loading">{{ flow.libraryCoverage }}</p>
          <RoomDiagnostics :key="fleet.epoch" @rules="inspectRules" />
          <div class="guide-actions">
            <button class="btn-sm" :disabled="!!flow.serviceIssue" @click="rooms.openPlantUiRoom('')">查看完整房间树 ↗</button>
            <button class="btn-sm" :disabled="!flow.canReport" @click="exportReport">导出部署报告</button>
          </div>
          <div v-if="flow.preview" class="guide-preview">
            <label for="guide-room">预览房间 · 所选库的关联构件</label>
            <select id="guide-room" :value="flow.preview.room.refno" @change="flow.chosen = ($event.target as HTMLSelectElement).value">
              <option v-for="(p,i) in flow.previews" :key="p.room.refno" :value="p.room.refno">
                {{ i === 0 ? '推荐 · ' : '' }}{{ p.room.room_num }} {{ p.room.name }} ({{ p.room.refno }}) · {{ p.members }} 个构件
              </option>
            </select>
            <p v-if="flow.preview.room.missing_panel_refnos?.length" class="guide-note">该房间仍有面板几何未就绪，抽查仅验证关联构件。</p>
            <p>本次抽查的关联库 · {{ flow.preview.dbnums.join('、') }}</p>
            <p v-if="flow.coverage.length" class="guide-note">此房间未覆盖 {{ flow.coverage.join('、') }}。可切换房间继续抽查。</p>
            <button class="primary" :disabled="!!flow.issue || flow.busy || flow.loading" @click="flow.openPreview()">打开 Plant UI 查看模型 ↗</button>
            <p v-if="receiptText" role="status" :class="flow.opened ? 'guide-ok' : 'guide-note'">{{ receiptText }}</p>
            <p v-if="flow.opened && flow.receipt.loaded < flow.receipt.total" class="guide-note">部分目标未加载，请核对缺失情况。</p>
            <label class="guide-confirm"><input v-model="flow.confirmed" type="checkbox" :disabled="!flow.opened || !!flow.issue"> 我已在 Plant UI 中看到本次抽查的房间和构件，并确认在册总数为 {{ flow.roomRows.length }} 间。</label>
          </div>
        </template>
        <button v-if="flow.step > 4 && db.gate.allowShown && !db.allowDegraded" :disabled="flow.busy" @click="flow.go(4)">返回检查房间并确认缺口</button>
        <p v-if="flow.step <= 3 && flow.configIssue && !flow.loading" class="guide-note">{{ flow.configIssue }}</p>
        <p v-if="flow.issue || flow.message || status.ctx?.busyTip" role="status" class="guide-note">{{ flow.issue || flow.message || status.ctx?.busyTip }}</p>
      </div>
      <aside><strong>第 {{ flow.step }} 步 / 共 6 步</strong><p>{{ tips[flow.step-1] }}</p>
        <p v-if="flow.step > 3 && flow.project?.name">{{ flow.project.name }} · {{ flow.project.mdb }}</p>
      </aside>
    </div>
    <footer>
      <button :disabled="flow.step === 1 || flow.busy" @click="flow.go(flow.step-1)">上一步</button>
      <button v-if="flow.step === 6" class="primary" :disabled="!flow.confirmed || !flow.opened || !!flow.issue || flow.busy" @click="flow.finish()">完成验收</button>
      <button v-else-if="flow.step === 2 && creating" class="primary" :disabled="flow.busy || !!flow.issue || flow.loading" @click="site.openGuidedSite()">配置工程并核对站点</button>
      <button v-else-if="flow.step === 5 && flow.missing.length" class="primary" :disabled="flow.busy || !!flow.issue" @click="flow.generate()">
        {{ db.initActive ? '正在生成…' : flow.inQueue ? '等待后台任务' : flow.waitingCatalog ? '等待清单同步' : flow.relatedJob ? '生成剩余及异常库' : '生成所选模型' }}
      </button>
      <button v-else class="primary" :disabled="!!flow.issue || flow.busy || flow.loading" @click="flow.go(flow.step+1)">下一步 · {{ titles[flow.step] }} →</button>
    </footer>
  </section>
</template>
