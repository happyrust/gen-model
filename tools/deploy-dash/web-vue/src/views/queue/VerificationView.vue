<script setup lang="ts">
import { onUnmounted, ref, watch } from 'vue';
import VerificationAudit from './VerificationAudit.vue';
import { useFleetStore } from '../../stores/fleetStore';
import {
  active, bytes, categories, counts, diagnosis, duration, geometry, pageSize, phases, print, rate, states, tone, useVerificationStore
} from '../../stores/verificationStore';

const fleet = useFleetStore();
const v = useVerificationStore();
watch(() => fleet.epoch, () => { void v.load(true, 0); }, { immediate: true });
const detailPanel = ref<HTMLElement>();
watch(() => v.detail?.job.job_key, id => {
  if (id) detailPanel.value?.scrollIntoView?.({ block: 'nearest' });
}, { flush: 'post' });
const timer = setInterval(() => {
  if (!document.hidden && !v.reading && !v.busy) {
    if (v.error) void v.refresh();
    else void v.load(true);
  }
}, 3000);
onUnmounted(() => { clearInterval(timer); v.clearBatches(); });

function verifyTask(task: string) {
  v.focusTask(task);
  void v.load(false, 0);
}
function changeAttempt(e: Event) {
  const n = Number((e.target as HTMLSelectElement).value);
  void v.open(v.key, n);
}
function time(ms?: number) {
  return ms ? new Date(ms).toLocaleString('zh-CN', { hour12: false }) : '—';
}
function filter() { v.close(); void v.load(false, 0); }
</script>

<template>
  <div class="rvm-verify">
    <section class="panel-card" aria-label="实时校核设置">
      <div class="card-head">
        <div class="card-head-left">
          <h3 class="card-title">实时校核</h3>
          <span v-if="v.settings" class="card-note">{{ v.settings.project }} · {{ v.settings.mdb }}</span>
          <span v-if="v.policy" class="chip" :class="{ accent: v.policy.enabled }">{{ v.stateLabel }}</span>
        </div>
        <button type="button" class="btn-sm ghost" :disabled="v.busy || v.reading" @click="v.load(true)">刷新</button>
      </div>
      <form v-if="v.policy" class="rvm-verify-tools" @submit.prevent="v.save(true)">
        <label v-if="v.policy.scope_mode !== undefined">校核范围
          <select v-model="v.scope" aria-label="校核范围" :disabled="v.busy || v.disabled">
            <option value="monitored">跟随监控范围</option>
            <option value="selected">指定库号</option>
          </select>
        </label>
        <span v-else class="q-note">旧版服务仅支持指定库号</span>
        <label v-if="v.scope === 'selected'">验证库号 <input v-model="v.dbs" placeholder="多个库号用逗号分隔" aria-label="验证库号" :disabled="v.busy || v.disabled"></label>
        <button type="submit" class="btn-sm primary" :disabled="v.busy || v.disabled || v.conflict">{{ v.policy.enabled ? '保存范围' : '开启校核' }}</button>
        <button v-if="v.policy.enabled" type="button" class="btn-sm ghost" :disabled="v.busy || v.disabled" @click="v.save(false)">关闭校核</button>
        <button v-if="v.draft" type="button" class="btn-sm ghost" :disabled="v.busy" @click="v.resetDraft()">放弃草稿</button>
        <span role="status" class="q-note">{{ v.message || '下一个批次生效，关闭后已登记的任务继续运行' }}</span>
      </form>
      <div v-if="v.settings && !v.unavailable" class="rvm-verify-meta">
        <span>已保存范围：{{ v.scopeLabel }}</span>
        <span v-if="v.settings.preflight === '' && !v.capability">导出预检通过</span>
        <span>最近实际导出：{{ v.settings.last_export_ms ? time(v.settings.last_export_ms) : '未记录' }}</span>
      </div>
      <div v-if="v.blocked" class="rvm-verify-notice" role="status">{{ v.blocked }}</div>
      <div v-if="v.settings?.preflight && !v.capability" class="rvm-verify-notice" role="status">
        导出未就绪：{{ v.settings.preflight }}。<span v-if="!v.disabled">可先开启登记，预检不代表实际导出成功。</span>
      </div>
      <div v-if="v.conflict || v.configError" class="rvm-verify-notice" role="alert">
        {{ v.conflict ? '配置版本冲突：已保留草稿。请核对已保存范围，放弃草稿后重新编辑。' : v.configError }}
      </div>
      <details v-if="v.policy" class="qn-more">
        <summary>当前判定容差 · 配置版本 {{ v.policy.revision }}</summary>
        位置 {{ v.policy.position_mm }} mm · 角度 {{ v.policy.angle_deg }}° · 数值 {{ v.policy.number }} ·
        双向表面距离 P95 {{ v.policy.surface_p95_mm }} mm · 最大 {{ v.policy.surface_max_mm }} mm
      </details>
    </section>
    <div v-if="v.settings?.audit_error && !v.unavailable" class="rvm-verify-notice" role="alert">{{ v.settings.audit_error }}</div>
    <VerificationAudit v-if="v.settings?.audit && !v.unavailable && v.settings.durable" :audit="v.settings.audit" @verify="verifyTask" />
    <div v-if="v.error" class="rvm-verify-notice rvm-verify-error" role="alert">{{ v.error }} <button type="button" class="link-btn" @click="v.load(true)">重新读取</button></div>
    <section class="panel-card" aria-label="模型增量正确性核对表">
      <div class="card-head">
        <div class="card-head-left"><h3 class="card-title">模型增量正确性核对表</h3><span class="card-note">{{ v.total }} 个批次</span></div>
        <span class="card-note">前台每 3 秒刷新 · 差异数 / 已核对数 · 缺证单列</span>
      </div>
      <form class="rvm-verify-tools" @submit.prevent="filter">
        <input v-model="v.query.dbnum" type="number" min="1" placeholder="库号" aria-label="筛选库号">
        <input v-model="v.query.sesno" type="number" min="1" placeholder="会话号" aria-label="筛选会话">
        <input v-model="v.query.task_id" placeholder="任务号" aria-label="筛选任务号">
        <input v-model="v.query.date" type="date" aria-label="提交日期">
        <select v-model="v.query.status" aria-label="校核状态"><option value="">全部状态</option><option v-for="(label, id) in states" :key="id" :value="id">{{ label }}</option></select>
        <button class="btn-sm" type="submit">筛选</button>
      </form>
      <div class="table-scroll">
        <table class="data-table rvm-verify-batches">
          <thead><tr><th>提交时间</th><th>库号 · 会话</th><th>综合判定</th><th>几何判定</th><th>根覆盖率</th><th>覆盖对象</th><th>几何</th><th>属性</th><th>落库</th><th>耗时</th><th>执行</th></tr></thead>
          <tbody>
            <tr v-for="r in v.jobs" :key="r.job_key" class="pick" :class="{ selected: r.job_key === v.key }" @click="v.open(r.job_key)">
              <td>{{ time(r.created_ms) }}</td>
              <td><button type="button" class="link-btn" @click.stop="v.open(r.job_key)">{{ r.dbnum }} · {{ r.start_sesno }} → {{ r.end_sesno }}</button></td>
              <td><span class="chip" :class="tone(r.status)" :data-tip="r.note || undefined">{{ states[r.status] || r.status }}</span></td>
              <td><span class="chip" :class="tone(r.summary?.geometry_verdict || '')">{{ geometry(r.summary) }}</span></td>
              <td>{{ rate(r.summary?.verified_roots, r.summary?.expected_roots) }}</td>
              <td>{{ r.summary ? r.summary.verified_objects + ' / ' + r.summary.objects : '—' }}</td>
              <td>{{ counts(r.summary?.geometry) }}</td><td>{{ counts(r.summary?.attributes) }}</td><td>{{ counts(r.summary?.storage) }}</td>
              <td>{{ r.summary ? (r.summary.elapsed_ms / 1000).toFixed(1) + ' s' : '—' }}</td>
              <td><button class="link-btn" type="button" @click.stop="v.open(r.job_key)">第 {{ r.attempt }} 次 · 详情</button></td>
            </tr>
            <tr v-if="!v.jobs.length"><td colspan="11" class="empty-cell">{{ v.reading ? '正在读取…' : v.error || v.unavailable || !v.settings?.durable ? '暂无可用校核数据' : v.query.task_id ? '未找到该任务的校核记录' : v.policy?.enabled ? '暂无符合条件的批次' : '校核已关闭，开启后将自动登记新的增量批次' }}</td></tr>
          </tbody>
        </table>
      </div>
      <div v-if="v.total > pageSize || v.page" class="qn-pager">
        <button class="btn-sm ghost" :disabled="!v.page" @click="v.load(false, v.page - 1)">上一页</button>
        <span class="card-note">第 {{ v.page + 1 }} 页</span>
        <button class="btn-sm ghost" :disabled="(v.page + 1) * pageSize >= v.total" @click="v.load(false, v.page + 1)">下一页</button>
      </div>
    </section>
    <section v-if="v.detail" ref="detailPanel" class="panel-card" aria-label="批次校核明细">
      <div class="card-head">
        <div class="card-head-left">
          <h3 class="card-title">库 {{ v.detail.job.dbnum }} · {{ v.detail.job.start_sesno }} → {{ v.detail.job.end_sesno }}</h3>
          <span class="card-note">{{ v.detail.job.task_id }}</span>
        </div>
        <button type="button" class="btn-sm ghost" @click="v.close()">收起</button>
      </div>
      <div class="rvm-verify-tools">
        <select :value="v.attempt" aria-label="执行历史" @change="changeAttempt">
          <option :value="0">最新 · {{ states[v.detail.job.status] }}</option>
          <option v-for="r in v.detail.attempts" :key="r.attempt" :value="r.attempt">第 {{ r.attempt }} 次 · {{ states[r.status] }}</option>
        </select>
        <button class="btn-sm" type="button" :disabled="v.busy || v.disabled || active(v.detail.job.status)" @click="v.retry()">重验本批</button>
        <button class="btn-sm ghost" :disabled="v.busy || !v.selected?.report_hash" @click="v.exportFile('report')">完整报告</button>
        <button class="btn-sm ghost" :disabled="v.busy || !v.selected?.report_hash" @click="v.exportFile('csv')">差异 CSV</button>
        <button class="btn-sm ghost" :disabled="v.busy || !v.selected?.report_hash" @click="v.exportFile('samples')">回归样本</button>
      </div>
      <div v-if="v.selected?.note || (!v.selected && v.detail.job.note)" class="rvm-verify-notice">{{ v.selected?.note || v.detail.job.note }}</div>
      <div v-if="v.detail.manifest" class="rvm-verify-meta">
        <span v-if="v.selected" class="chip" :class="tone(v.selected.status)">第 {{ v.selected.attempt }} 次 · {{ states[v.selected.status] }}</span>
        <span>模型基线 {{ v.detail.manifest.base }}</span><span>合并会话 {{ v.detail.manifest.sessions.join('、') || '—' }}</span>
        <span v-if="v.detail.manifest.net_changed != null">净变更 {{ v.detail.manifest.net_changed }} 个</span>
        <span v-if="v.detail.job.captured_ms">取证 {{ ((v.detail.job.captured_ms - v.detail.job.created_ms) / 1000).toFixed(1) }} s</span>
        <span v-if="v.selected?.summary?.rvm_files != null">RVM {{ v.selected.summary.rvm_files }} 份</span>
        <span v-if="v.selected?.summary">{{ phases[v.selected.summary.diagnosis_status] }}</span>
        <span>配置版本 {{ v.detail.manifest.policy.revision }}</span><span>{{ v.detail.manifest.rules }}</span>
        <span v-if="v.selected">完成于 {{ time(v.selected.finished_ms) }}</span>
      </div>
      <div v-if="v.selected?.summary" class="rvm-verify-meta" aria-label="所选执行结果">
        <span>第 {{ v.selected.attempt }} 次 · 综合判定：{{ states[v.selected.status] }}</span>
        <span>几何判定：{{ geometry(v.selected.summary) }}</span>
        <span>根覆盖率 {{ rate(v.selected.summary.verified_roots, v.selected.summary.expected_roots) }}</span>
        <span>差异 / 已核对</span>
        <span>几何 {{ counts(v.selected.summary.geometry) }}</span>
        <span>属性 {{ counts(v.selected.summary.attributes) }}</span>
        <span>落库 {{ counts(v.selected.summary.storage) }}</span>
      </div>
      <div v-if="v.selected?.summary" class="rvm-verify-meta">
        <span>导出 {{ duration(v.selected.summary.export_ms) }}</span>
        <span>比较 {{ duration(v.selected.summary.compare_ms) }}</span>
        <span>隔离重算 {{ duration(v.selected.summary.rebuild_ms) }}</span>
        <span>证据占用 {{ bytes(v.selected.summary.evidence_bytes) }}</span>
      </div>
      <form class="rvm-verify-tools" @submit.prevent="v.open(v.key, v.attempt)">
        <select v-model="v.filters.gap" aria-label="核对结果"><option value="">全部结果</option><option value="false">只看差异</option><option value="true">只看缺证</option></select>
        <select v-model="v.filters.category" aria-label="核对类别"><option value="">全部类别</option><option v-for="(label, id) in categories" :key="id" :value="id">{{ label }}</option></select>
        <select v-model="v.filters.diagnosis" aria-label="归因"><option value="">全部归因</option><option v-for="(label, id) in diagnosis" :key="id" :value="id">{{ label }}</option></select>
        <input v-model="v.filters.refno" placeholder="参考号" aria-label="参考号">
        <input v-model="v.filters.field" placeholder="字段或指标" aria-label="字段或指标">
        <input v-model="v.filters.reason" placeholder="原因" aria-label="原因">
        <button class="btn-sm">筛选明细</button><span class="q-note">{{ v.detail.total }} 条</span>
      </form>
      <div class="table-scroll">
        <table class="data-table rvm-verify-detail">
          <thead><tr><th>对象</th><th>类别 · 字段</th><th>参考值</th><th>实际值</th><th>隔离重算</th><th>原因</th><th>归因</th></tr></thead>
          <tbody>
            <tr v-for="(r, i) in v.detail.items" :key="i">
              <td>{{ r.noun }} {{ r.refno || '全批' }}</td>
              <td>{{ categories[r.category] || r.category }} · {{ r.field }}</td>
              <td>{{ print(r.expected) }}</td><td>{{ print(r.actual) }}</td><td>{{ print(r.rebuilt) }}</td>
              <td>{{ r.reason }}</td><td><span class="chip" :class="r.gap ? 'warn' : 'bad'">{{ r.gap ? '缺证' : diagnosis[r.diagnosis] || r.diagnosis }}</span></td>
            </tr>
            <tr v-if="!v.detail.items.length"><td colspan="7" class="empty-cell">{{ !v.selected ? '等待本次执行完成' : v.selected.status === 'passed' ? '核对通过，未发现差异' : v.selected.note && !v.selected.report_hash ? v.selected.note : '没有符合条件的差异明细' }}</td></tr>
          </tbody>
        </table>
      </div>
      <div v-if="v.detail.total > pageSize || v.detailPage" class="qn-pager">
        <button class="btn-sm ghost" :disabled="!v.detailPage" @click="v.open(v.key, v.attempt, v.detailPage - 1)">上一页</button>
        <span class="card-note">第 {{ v.detailPage + 1 }} 页</span>
        <button class="btn-sm ghost" :disabled="(v.detailPage + 1) * pageSize >= v.detail.total" @click="v.open(v.key, v.attempt, v.detailPage + 1)">下一页</button>
      </div>
    </section>
  </div>
</template>
