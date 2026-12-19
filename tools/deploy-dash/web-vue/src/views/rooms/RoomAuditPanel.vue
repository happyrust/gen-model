<script setup lang="ts">
// 「房间 · 计算复核」：开关、每库七类计数、问题表（按构件 / 按最小交付单元 / 按面板对）。数据和动作都在 roomAuditStore。
import { onMounted, ref } from 'vue';
import AppIcon from '../../components/icons/AppIcon.vue';
import { currentRoomAudit, v2Acceptance, runCoverage, runReasons, AUDIT_CLASSES, AUDIT_VIEWS, ELEMENT_CLASSES, useRoomAuditStore } from '../../stores/roomAuditStore';
import { useRoomsStore } from '../../stores/roomsStore';
import { useUiStore } from '../../stores/uiStore';

const runLabels: Record<string, string> = {
  corrupt: '报告损坏', finalizing: '全库对账中', queued: '排队中', running: '复核中', completed: '已完成', invalidated: '数据已变更', failed: '执行失败',
  cancelled: '已取消', interrupted: '已中断', incomplete: '未完整验证', review_required: '需复查'
};
const ui = useUiStore();
const audit = useRoomAuditStore();
const rooms = useRoomsStore();
onMounted(() => {
  if (ui.curView === 'rooms') void audit.load();
});

/** 手动复核时选的库号（可从已复核过的库里挑，也可直接输入） */
const runDb = ref('');
function onRunDb(): void {
  const n = Number(runDb.value);
  if (Number.isInteger(n) && n > 0) void audit.runDbnum(n);
}

const PROBLEM_CLASSES = ELEMENT_CLASSES.filter((c) => c.key !== 'correct');

function onToggle(e: Event): void {
  void audit.setEnabled((e.target as HTMLInputElement).checked);
}
function onClass(e: Event): void {
  audit.setClass((e.target as HTMLSelectElement).value);
}
function onShowAll(e: Event): void {
  audit.showAll = (e.target as HTMLInputElement).checked;
}
/** 点库那一行的某个类计数：只看这个库、这一类的构件 */
function pick(dbnum: number, key: string): void {
  if (audit.selected !== dbnum) audit.select(dbnum);
  if (audit.curView === 'pairs') audit.setView('elements');
  audit.setClass(key);
}
</script>

<template>
  <div id="room-audit" class="rooms-notes room-audit">
    <div class="card-head">
      <div class="card-head-left">
        <h3 class="card-title">计算复核</h3>
        <span id="room-audit-head" class="rooms-note" :class="audit.head.tone || undefined">{{ audit.head.text }}</span>
      </div>
      <div class="card-tools">
        <label class="check" data-tip="写进后端配置的 room_audit，重启后端后生效。自动复核结果保存在进程内，手动整库报告可在重启后查看">
          <input id="room-audit-switch" type="checkbox" :checked="audit.head.configured" :disabled="audit.busy || (audit.data && audit.data.reachable === false && audit.data.configured === undefined)" @change="onToggle"><span>开启房间计算复核</span>
        </label>
        <span v-if="audit.head.restart" id="room-audit-restart" class="tag-pill">需重启后端</span>
        <input id="room-audit-run-dbnum" v-model="runDb" type="number" min="1" list="room-audit-dbnum-list" placeholder="库号" aria-label="要复核的库号" style="width: 6em" :disabled="!audit.head.canRun || audit.busy" @keyup.enter="onRunDb">
        <datalist id="room-audit-dbnum-list"></datalist>
        <button id="room-audit-run-one" type="button" class="btn-sm" :disabled="!audit.head.canRun || audit.busy || !runDb" data-tip="手动复核这个库里已经算完的房间归属（不是计算过程中的复核，不需要打开开关）" @click="onRunDb">复核该库</button>
        <button id="room-audit-run-all" type="button" class="btn-sm" :disabled="!audit.head.canRun || audit.busy" data-tip="手动复核在册房间所属库和当前投影所属库。仅含构件且未进入投影的库请单独输入库号。" @click="audit.runAll()">复核全部库</button>
        <button id="room-audit-refresh" class="btn-sm ghost icon-only" aria-label="重新读取复核结果" data-tip="重新读取" @click="audit.load()"><AppIcon name="restart" cls="sm" /></button>
      </div>
    </div>
    <p v-if="audit.data?.last_error" class="card-note warn">{{ audit.data.last_error }}</p>
    <div v-for="run in [...(audit.data?.active_runs || []), ...(audit.data?.last_runs || [])]" :key="run.run_id" class="card-note">
      <strong>库 {{ run.dbnum }} · {{ runLabels[run.status] || run.status }}</strong>
      <span v-if="run.started_at_ms"> · {{ new Date(run.started_at_ms).toLocaleString() }}</span>
      · 已扫描 {{ run.scanned_roots ?? '未知' }}/{{ run.roots }} · 已处理 {{ run.processed }}/{{ run.roots }} 个单元
      · 有效覆盖 {{ runCoverage(run) }}
      <template v-if="run.status === 'completed'">
        <span v-if="!currentRoomAudit(run)" class="warn">旧版报告仅供查阅</span>
        <div v-if="v2Acceptance(run)">
          <strong>{{ v2Acceptance(run) }}</strong> · 已核实未匹配 {{ run.evidence_counts?.outside_verified ?? 0 }} 件
          · 源目录断链 {{ run.evidence_counts?.catalogue_gap ?? 0 }} 项
          · 同号房间 {{ run.evidence_counts?.shared_room_number ?? 0 }} 组
        </div>
        <div :class="{ warn: run.verdict !== 'passed' }">
          {{ run.verdict === 'failed' ? '发现问题' : runLabels[run.verdict] || run.verdict }}
          · 确定问题 {{ run.issues }} · 未核证据 {{ run.unchecked }} · 失败单元 {{ run.failed_roots }}
          · V3 试算主房间变化 {{ run.changed_primary }} · 暂定变化 {{ run.provisional_changes ?? '未知' }}
        </div>
        <details v-if="runReasons(run).length">
          <summary>未核原因（按证据条目统计）</summary>
          <div>{{ runReasons(run).join(' · ') }}</div>
          <div v-if="run.observed_failures != null">原始失败记录 {{ run.observed_failures }} 条，含输入不完整的记录</div>
        </details>
      </template>
      <button v-if="['queued', 'running'].includes(run.status)" class="btn-sm ghost" :disabled="audit.busy" @click="audit.reportAction('cancel', run.run_id)">取消复核</button>
      <span v-if="run.error" class="warn">{{ run.error }}</span>
    </div>
    <button class="btn-sm ghost" :disabled="audit.busy" @click="audit.reportAction('history')">读取历史报告</button>
    <div v-for="r in audit.history" :key="r.run_id" class="card-note">
      库 {{ r.dbnum }} · {{ r.started_at_ms ? new Date(r.started_at_ms).toLocaleString() : r.run_id }} · {{ runLabels[r.status] || r.status }}
      <template v-if="r.status === 'completed'">
        <span v-if="v2Acceptance(r)"> · {{ v2Acceptance(r) }} · V3 试算变化 {{ r.changed_primary }} · 源目录断链 {{ r.evidence_counts?.catalogue_gap ?? 0 }}</span>
        <span> · {{ r.verdict === 'failed' ? '发现问题' : runLabels[r.verdict] || r.verdict }} · 覆盖 {{ runCoverage(r) }} · 暂定变化 {{ r.provisional_changes ?? '未知' }}</span>
        <span v-if="!currentRoomAudit(r)" class="warn"> · 旧版报告仅供查阅</span>
        <details v-if="runReasons(r).length"><summary>未核证据 {{ r.unchecked }} 条</summary>{{ runReasons(r).join(' · ') }}</details>
        <button class="btn-sm ghost" :disabled="audit.busy" @click="audit.reportAction('download', r.run_id)">完整 JSON</button>
        <button v-if="currentRoomAudit(r)" class="btn-sm ghost" :disabled="audit.busy" @click="audit.reportAction('plan', r.run_id)">修复清单</button>
      </template>
    </div>
    <div v-if="audit.plan" class="card-note">
      库 {{ audit.plan.dbnum }} · 过期关系构件 {{ audit.plan.stale_elements.length }} 个 · 其他记录 {{ audit.plan.other_findings }} 条
      <details><summary>查看构件编号</summary>{{ audit.plan.stale_elements.join('、') }}</details>
      <button v-if="audit.plan.can_recompute && !audit.plan.repair" class="btn-sm" :disabled="audit.busy" @click="audit.reportAction('repair', audit.plan.run_id)">重算整库关系并复验</button>
      <span v-if="audit.plan.reason && !audit.plan.repair">{{ audit.plan.reason }}</span>
      <span v-if="audit.plan.repair">{{ audit.plan.repair.status }} {{ audit.plan.repair.detail || audit.plan.repair.error }}</span>
      <button v-if="audit.plan.repair?.recheck" class="btn-sm" @click="audit.reportAction('diff', audit.plan.run_id)">查看复验差异</button>
      <p v-if="audit.difference">已解决 {{ audit.difference.resolved.length }} · 仍存在 {{ audit.difference.remaining.length }} · 新增 {{ audit.difference.introduced.length }} · 未验证 {{ audit.difference.unverified.length }}</p>
    </div>
    <p v-if="audit.msg" id="room-audit-msg" class="card-note">{{ audit.msg }}</p>
    <p v-if="audit.data && (audit.data.missing_panels || audit.data.unnumbered_room_panels)" id="room-audit-model" class="card-note warn">
      房间模型警告：<template v-if="audit.data.missing_panels">{{ audit.data.missing_panels }} 块面板没有可用几何（网格不闭合或生成失败，只记警告、不让房间功能降级）<span v-if="audit.data.missing_panel_ids && audit.data.missing_panel_ids.length" class="cell-mono">（{{ audit.data.missing_panel_ids.join('、') }}）</span>，挂在上面的构件归「房间模型生成失败」</template><template v-if="audit.data.missing_panels && audit.data.unnumbered_room_panels">；</template><template v-if="audit.data.unnumbered_room_panels">{{ audit.data.unnumbered_room_panels }} 块面板所属房间没有房间号或房间号不合命名规则，不算归属，里面的构件会落到「房间号缺失」</template>
    </p>

    <!-- 每库一行：新后端按构件七类计数；老后端只有面板对计数 -->
    <div v-if="audit.dbRows.length" class="table-scroll">
      <table id="room-audit-dbnums" class="data-table">
        <template v-if="audit.hasElements">
          <thead>
            <tr>
              <th>库</th>
              <th class="num" data-tip="已复核的生成根（最小交付单元）/ 点「复核整库」时库上应复核的">单元</th>
              <th class="num">构件</th>
              <th v-for="c in ELEMENT_CLASSES" :key="c.key" class="num" :data-tip="c.tip">{{ c.label }}</th>
              <th>复核时刻</th>
              <th></th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="r in audit.dbRows" :key="r.dbnum" :class="{ selected: r.dbnum === audit.selected }" data-tip="点一下只看这个库，再点一下回到全部库；点某一类的数字只看这一类" @click="audit.select(r.dbnum)">
              <td class="cell-mono">{{ r.dbnum }}</td>
              <td class="num cell-mono">{{ r.rootsText }}</td>
              <td class="num">{{ r.elements }}<span v-if="r.storedUnchecked" class="cell-muted" :data-tip="r.storedUnchecked + ' 根没查库里存的边（mem 档或读库失败），这几根不会出「库里的边过期」'"> *</span></td>
              <td v-for="c in ELEMENT_CLASSES" :key="c.key" class="num" :class="{ 'cell-muted': !r.classes[c.key] }">
                <button v-if="r.classes[c.key] && c.key !== 'correct'" type="button" class="link-btn room-audit-pick" @click.stop="pick(r.dbnum, c.key)">{{ r.classes[c.key] }}</button>
                <template v-else>{{ r.classes[c.key] }}</template>
              </td>
              <td class="cell-mono cell-muted">{{ r.at }}</td>
              <td><button type="button" class="btn-sm" :disabled="!audit.head.canRun || audit.busy" data-tip="把这个库库上全部生成根都复核一遍（重启前发布的也在内）" @click.stop="audit.runDbnum(r.dbnum)">复核整库</button></td>
            </tr>
          </tbody>
        </template>
        <template v-else>
          <thead>
            <tr>
              <th>库</th>
              <th class="num">复核对数</th>
              <th class="num">一致</th>
              <th v-for="c in AUDIT_CLASSES" :key="c.key" class="num" :data-tip="c.tip">{{ c.label }}</th>
              <th class="num" data-tip="读不出网格、包围盒不可用等，这几件没复核">复核失败</th>
              <th>复核时刻</th>
              <th></th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="r in audit.dbRows" :key="r.dbnum" :class="{ selected: r.dbnum === audit.selected }" data-tip="点一下只看这个库的问题，再点一下回到全部库" @click="audit.select(r.dbnum)">
              <td class="cell-mono">{{ r.dbnum }}</td>
              <td class="num">{{ r.pairs }}</td>
              <td class="num">{{ r.agree }}</td>
              <td v-for="c in AUDIT_CLASSES" :key="c.key" class="num" :class="{ 'cell-muted': !r.counts[c.key] }">{{ r.counts[c.key] }}</td>
              <td class="num" :class="{ 'cell-muted': !r.failures }">{{ r.failures }}</td>
              <td class="cell-mono cell-muted">{{ r.at }}</td>
              <td><button type="button" class="btn-sm" :disabled="!audit.head.canRun || audit.busy" @click.stop="audit.runDbnum(r.dbnum)">复核整库</button></td>
            </tr>
          </tbody>
        </template>
      </table>
    </div>

    <template v-if="audit.dbRows.length">
      <div class="card-tools">
        <div v-if="audit.hasElements" id="room-audit-views" class="seg-tabs" role="tablist">
          <button v-for="v in AUDIT_VIEWS" :key="v.key" type="button" class="seg-btn" role="tab" :class="{ active: audit.curView === v.key }" :aria-selected="audit.curView === v.key" :data-tip="v.tip" @click="audit.setView(v.key)">{{ v.label }}</button>
        </div>
        <span id="room-audit-scope" class="card-note">{{ audit.selected == null ? '全部库' : '库 ' + audit.selected }} · {{ audit.shown }} 行{{ audit.curView === 'units' ? '' : '（每库最多列 500 条）' }}</span>
        <button v-if="audit.selected != null" id="room-audit-all" type="button" class="link-btn" @click="audit.select(audit.selected)">看全部库</button>
        <select id="room-audit-class" aria-label="按类别筛" :value="audit.cls" @change="onClass">
          <option value="">全部类别</option>
          <template v-if="audit.curView === 'pairs'">
            <option v-for="c in AUDIT_CLASSES" :key="c.key" :value="c.key">{{ c.label }}</option>
            <option value="failure">复核失败</option>
          </template>
          <template v-else>
            <option v-for="c in PROBLEM_CLASSES" :key="c.key" :value="c.key">{{ c.label }}</option>
          </template>
        </select>
        <label v-if="audit.curView === 'units'" class="check" data-tip="也列出构件全部计算正确的单元">
          <input id="room-audit-show-all" type="checkbox" :checked="audit.showAll" @change="onShowAll"><span>含已核项一致的单元</span>
        </label>
        <button id="room-audit-export" type="button" class="btn-sm" :disabled="!audit.shown" data-tip="把表里眼下这些行（按库、类别筛过的）存成 CSV，Excel 可直接打开" @click="audit.exportCsv()">{{ audit.previewLimited && audit.curView !== 'units' ? '导出预览 CSV' : '导出 CSV' }}</button>
      </div>

      <p v-if="audit.previewLimited" class="card-note warn">明细已截断，筛选和构件、面板对 CSV 只包含预览行。完整结果请查看同轮整库报告。</p>
      <!-- 按构件 -->
      <div v-if="audit.curView === 'elements'" class="table-scroll">
        <table id="room-audit-elements" class="data-table">
          <thead>
            <tr><th>库</th><th>构件</th><th>最小交付单元</th><th>类别</th><th>房间号</th><th>说明</th></tr>
          </thead>
          <tbody>
            <tr v-for="(p, i) in audit.elementRows" :key="i">
              <td class="cell-mono">{{ p.dbnum }}</td>
              <td><div>{{ p.label }}</div><div class="cell-mono cell-muted">{{ p.element }}</div></td>
              <td><div>{{ p.unit }}</div><div class="cell-mono cell-muted">{{ p.root }}</div></td>
              <td>{{ p.clsLabel }}<div v-if="p.sub" class="cell-muted">{{ p.sub }}</div></td>
              <td class="cell-mono">{{ p.rooms }}</td>
              <td>{{ p.detail }}</td>
            </tr>
            <tr v-if="!audit.elementRows.length"><td colspan="6" class="empty-cell">{{ audit.previewLimited ? '当前预览未包含匹配项，请核对汇总和完整报告' : '没有问题' }}</td></tr>
          </tbody>
        </table>
      </div>

      <!-- 按最小交付单元 -->
      <div v-else-if="audit.curView === 'units'" class="table-scroll">
        <table id="room-audit-units" class="data-table">
          <thead>
            <tr>
              <th>库</th><th>最小交付单元</th><th class="num">构件</th><th>最差类</th>
              <th v-for="c in PROBLEM_CLASSES" :key="c.key" class="num" :data-tip="c.tip">{{ c.label }}</th>
              <th>复核时刻</th>
            </tr>
          </thead>
          <tbody>
            <template v-for="u in audit.unitRows" :key="u.dbnum + ':' + u.root">
              <tr class="room-audit-unit" :class="{ selected: audit.expanded === u.root }" data-tip="点一下展开这个单元的问题构件" @click="audit.toggleUnit(u.root)">
                <td class="cell-mono">{{ u.dbnum }}</td>
                <td><div>{{ u.noun }} {{ u.name || u.root }}</div><div v-if="u.name" class="cell-mono cell-muted">{{ u.root }}</div></td>
                <td class="num">{{ u.elements }}</td>
                <td :data-tip="u.note || undefined">{{ u.worstLabel }}</td>
                <td v-for="c in PROBLEM_CLASSES" :key="c.key" class="num" :class="{ 'cell-muted': !u.classes[c.key] }">{{ u.classes[c.key] }}</td>
                <td class="cell-mono cell-muted">{{ u.at }}</td>
              </tr>
              <tr v-if="audit.expanded === u.root" class="room-audit-unit-detail">
                <td :colspan="5 + PROBLEM_CLASSES.length">
                  <p v-if="u.note" class="card-note warn">{{ u.note }}</p>
                  <table class="data-table">
                    <tbody>
                      <tr v-for="(p, i) in audit.expandedRows" :key="i">
                        <td><div>{{ p.label }}</div><div class="cell-mono cell-muted">{{ p.element }}</div></td>
                        <td>{{ p.clsLabel }}<div v-if="p.sub" class="cell-muted">{{ p.sub }}</div></td>
                        <td class="cell-mono">{{ p.rooms }}</td>
                        <td>{{ p.detail }}</td>
                      </tr>
                      <tr v-if="!audit.expandedRows.length"><td colspan="4" class="empty-cell">本单元预览未列出问题构件，请核对单元计数。共享构件可能列在其他来源根下。</td></tr>
                    </tbody>
                  </table>
                </td>
              </tr>
            </template>
            <tr v-if="!audit.unitRows.length"><td :colspan="5 + PROBLEM_CLASSES.length" class="empty-cell">{{ audit.showAll ? '没有复核过的单元' : '没有有问题的单元' }}</td></tr>
          </tbody>
        </table>
      </div>

      <!-- 按面板对（计算错误明细；老后端只有这一张） -->
      <div v-else class="table-scroll">
        <table id="room-audit-problems" class="data-table">
          <thead>
            <tr><th>库</th><th>构件</th><th>房间号</th><th>面板</th><th>类别</th><th>生产判据</th><th>判定器</th><th></th></tr>
          </thead>
          <tbody>
            <tr v-for="(p, i) in audit.problems" :key="i">
              <td class="cell-mono">{{ p.dbnum }}</td>
              <td><div>{{ p.label }}</div><div class="cell-mono cell-muted">{{ p.element }}</div></td>
              <td class="cell-mono">{{ p.room }}</td>
              <td class="cell-mono cell-muted">{{ p.panel }}</td>
              <td>{{ p.clsLabel }}</td>
              <td>{{ p.production }}</td>
              <td>{{ p.oracle }}</td>
              <td>
                <button type="button" class="btn-sm ghost room-audit-open" :disabled="!p.roomRefno" :data-tip="p.roomRefno ? '在 plant-ui 房间树里打开房间 ' + p.room + '（' + p.roomRefno + '）' : '这一行没有房间编号（复核失败，或后端版本较旧）'" @click="rooms.openPlantUiRoom(p.roomRefno)">plant-ui</button>
              </td>
            </tr>
            <tr v-if="!audit.problems.length"><td colspan="8" class="empty-cell">{{ audit.previewLimited ? '当前预览未包含匹配项，请核对汇总和完整报告' : '没有问题' }}</td></tr>
          </tbody>
        </table>
      </div>
    </template>
  </div>
</template>
