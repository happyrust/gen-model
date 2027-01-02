<script setup lang="ts">
// 增量任务页的「按名称」一档（ADR-098 名称口径）：左边是最近做完的增量批次和手工入口，右边是点中的那一次对比——
// 各类行数、按类别筛、每个有名构件一行（点一行看它的全部变化）、交付单元汇总、折叠着的重名与告警。
// 读和算都在 nameDiffStore / nameDiffModel；只读，不触发入库或生成。外面那层 #view-queue 和两档切换由 QueueView 写。
import { fmtShortTime } from '../../domain/status.js';
import AppIcon from '../../components/icons/AppIcon.vue';
import {
  nameCategoryTone, nameCategoryWord, nameChangeBrief, nameChangeLines, nameRefText, nameUnitBaseline, nameUnitRows, nameUnitText,
  type NameBatch
} from '../../stores/nameDiffModel';
import { nameRowKey, useNameDiffStore } from '../../stores/nameDiffStore';

const names = useNameDiffStore();

const batchMeta = (b: NameBatch): string => [b.ok ? '' : b.applied ? '数据已入库，任务部分完成' : '失败', fmtShortTime(b.at)].filter(Boolean).join('　');
</script>

<template>
  <div id="q-names" class="qn-cols" :class="{ hidden: !names.on }">
    <div class="q-side">
      <section class="panel-card" aria-label="最近的增量批次">
        <div class="card-head"><h3 class="card-title">最近的增量批次</h3><span class="q-note">点一批看按名称的结果</span></div>
        <div id="qn-batches" class="q-recent">
          <button v-for="b in names.batches" :key="b.key" type="button" class="qn-batch" :class="{ selected: b.key === names.picked }" :data-batch="b.key" :aria-pressed="b.key === names.picked ? 'true' : 'false'" @click="names.pickBatch(b)"><AppIcon :name="b.ok ? 'check' : 'x'" cls="sm" /><span class="q-recent-main"><b>{{ b.dbnum }}</b>　{{ b.from }} → {{ b.to }}</span><span class="q-recent-meta">{{ batchMeta(b) }}</span></button>
          <div v-if="!names.batches.length" class="q-empty">最近没有做完的增量批次；可以在下面填库号和会话直接比</div>
        </div>
      </section>
      <section class="panel-card" aria-label="直接对比">
        <div class="card-head"><h3 class="card-title">直接对比</h3></div>
        <form id="qn-form" class="qn-form" @submit.prevent="names.runManual()">
          <input id="qn-db" v-model="names.formDb" type="text" inputmode="numeric" placeholder="库号" aria-label="库号">
          <input id="qn-a" v-model="names.formA" type="text" inputmode="numeric" placeholder="基准会话" aria-label="基准会话">
          <input id="qn-b" v-model="names.formB" type="text" inputmode="numeric" placeholder="目标会话" aria-label="目标会话">
          <button id="qn-go" type="submit" class="btn-sm">对比</button>
          <span id="qn-form-err" class="q-sub-text warn" :class="{ hidden: !names.formErr }" role="alert">{{ names.formErr }}</span>
          <span class="q-note">两个会话都不填：以上一次提资为基准，比到这个库现在入库到的会话</span>
        </form>
      </section>
      <section class="panel-card" aria-label="怎么读">
        <div class="card-head"><h3 class="card-title">怎么读</h3></div>
        <dl class="q-dl">
          <dt>按名称</dt><dd>同库同名且类型一致时配对，重名不强行合并</dd>
          <dt>换号</dt><dd>名称没变、参考号变了（删掉以后同名重建）；内容一样仍算未修改</dd>
          <dt>未修改</dt><dd>「变化及换号」仅列换号的未修改构件，点「未修改」查看全部</dd>
          <dt>纯元数据</dt><dd>启用提资读取清单后，只改非几何、非提资的元数据属性（例如 FUNC）判为未修改</dd>
          <dt>不出行的</dt><dd>没有名字或自动命名的元素只计数，它们的变化算在所属的有名构件上</dd>
          <dt>只读</dt><dd>这一档只是按需对比库文件，不入库、不生成模型、不写任何表</dd>
        </dl>
      </section>
    </div>
    <div class="q-main">
      <section id="qn-result" class="panel-card" aria-label="按名称对比的结果">
        <div class="card-head">
          <div class="card-head-left"><h3 id="qn-title" class="card-title">{{ names.title }}</h3><span id="qn-summary" class="card-note">{{ names.summary }}</span></div>
          <div class="card-tools"><button id="qn-refresh" type="button" class="btn-sm ghost icon-only" aria-label="重新对比" data-tip="重新对比" :aria-disabled="names.query ? undefined : 'true'" @click="names.load()"><AppIcon name="restart" cls="sm" /></button></div>
        </div>
        <p id="qn-baseline" class="card-note qn-line" :class="{ hidden: !names.baselineText }">{{ names.baselineText }}</p>
        <p id="qn-rules" class="card-note qn-line" :class="{ hidden: !names.rulesText }">{{ names.rulesText }}</p>
        <div id="qn-notes" class="rooms-notes" :class="{ hidden: !names.note }">
          <div v-if="names.note" class="rooms-note" :class="names.note.tone || undefined">
            <div>{{ names.note.text + (names.note.retry ? ' ' : '') }}<button v-if="names.note.retry" type="button" class="link-btn" @click="names.load()">重试</button></div>
          </div>
        </div>
        <div class="qn-filter-row" :class="{ hidden: !names.report }">
          <div id="qn-chips" class="qn-chips" :class="{ hidden: !names.report }" aria-label="按类别筛选">
            <button v-for="c in names.chips" :key="c.filter" type="button" class="chip" :class="{ accent: names.filter === c.filter }" :data-filter="c.filter || 'all'" @click="names.setFilter(c.filter)">{{ c.label + (c.rows != null ? ' ' : '') }}<span v-if="c.rows != null" class="cell-muted">{{ c.rows }}</span></button>
            <span v-if="names.loading" class="q-note">正在读取…</span>
          </div>
          <div id="qn-local-filter" class="qn-local" :class="{ hidden: !names.report }" aria-label="本页筛选">
            <button id="qn-renumbered" type="button" class="chip" :class="{ accent: names.renumberedOnly }" :aria-pressed="names.renumberedOnly ? 'true' : 'false'" @click="names.toggleRenumbered()">本页仅换号</button>
            <input id="qn-search" v-model="names.search" type="search" class="qn-search" placeholder="本页搜名称 / 类型 / 参考号 / 单元…" aria-label="按关键字筛选当前页">
            <span id="qn-match-count" class="q-note" :class="{ hidden: !names.report || !names.localFiltered }">当前页匹配 {{ names.rows.length }} / {{ names.rawRows.length }} 行{{ names.report && names.report.truncated ? '（仅筛当前页）' : '' }}</span>
          </div>
        </div>
        <div class="table-scroll tall">
          <table class="data-table">
            <thead><tr><th>名称</th><th>类型</th><th>类别</th><th>参考号</th><th>所属单元</th><th>变化</th></tr></thead>
            <tbody id="qn-body">
              <tr v-for="r in names.rows" :key="nameRowKey(r)" class="pick" :class="{ selected: names.detail === nameRowKey(r) }" :data-name="r.name" @click="names.showRow(nameRowKey(r))">
                <td>{{ r.name }}</td>
                <td>{{ r.noun || '—' }}</td>
                <td><span class="chip" :class="nameCategoryTone(r.category) || undefined">{{ nameCategoryWord(r.category) }}</span><span v-if="r.renumbered" class="chip accent qn-tag">换号</span></td>
                <td class="cell-mono">{{ nameRefText(r) }}</td>
                <td><span v-if="nameUnitText(r).own" class="cell-muted">单元本身</span><template v-else>{{ nameUnitText(r).text }}</template></td>
                <td class="qn-changes"><template v-if="nameChangeBrief(r)">{{ nameChangeBrief(r) }}</template><span v-else class="cell-muted">—</span></td>
              </tr>
              <tr v-if="!names.rows.length"><td colspan="6" class="empty-cell">{{ names.emptyText }}</td></tr>
            </tbody>
          </table>
        </div>
        <div id="qn-pager" class="qn-pager" :class="{ hidden: !names.pager }">
          <template v-if="names.pager">
            <span class="card-note">{{ names.pager.text }}</span>
            <button type="button" class="btn-sm ghost" data-page="prev" :disabled="names.pager.prevOff" @click="names.goPage(-1)">上一页</button>
            <button type="button" class="btn-sm ghost" data-page="next" :disabled="names.pager.nextOff" @click="names.goPage(1)">下一页</button>
          </template>
        </div>
        <div id="qn-detail" class="cfg-section-box qn-box" :class="{ hidden: !names.detailRow }">
          <template v-if="names.detailRow">
            <div class="cfg-section-title qn-detail-head">
              <span>{{ names.detailRow.name }} · {{ names.detailRow.noun }} · {{ nameCategoryWord(names.detailRow.category) }} · <span class="cell-mono">{{ nameRefText(names.detailRow) }}</span></span>
              <button type="button" class="btn-sm ghost" @click="names.showRow('')">收起</button>
            </div>
            <ul class="qn-list">
              <li v-for="(t, i) in nameChangeLines(names.detailRow)" :key="i">{{ t }}</li>
              <li v-if="!nameChangeLines(names.detailRow).length" class="cell-muted">这一行没有变化摘要</li>
              <li v-if="names.detailRow.changes_truncated" class="cell-muted">后端只给前 20 条摘要，还有没列出来的</li>
            </ul>
          </template>
        </div>
        <details id="qn-units" class="qn-more" :class="{ hidden: !names.report }">
          <summary>交付单元 {{ names.units.total }} 个，其中有变化、换了号或基准有问题的 {{ names.units.notable }} 个{{ names.units.total > names.units.shown.length ? `（已显示 ${names.units.shown.length} 个）` : '' }}</summary>
          <div class="table-scroll short">
            <table class="data-table">
              <thead><tr><th>单元</th><th>类型</th><th>类别</th><th>参考号</th><th>基准</th><th>属于它的行</th></tr></thead>
              <tbody id="qn-units-body">
                <tr v-for="u in names.units.shown" :key="u.name + '|' + u.refno + '|' + u.category" :data-unit="u.name">
                  <td>{{ u.name }}<div v-for="(reason, i) in u.changes" :key="i" class="q-note">{{ reason }}</div></td>
                  <td>{{ u.noun || '—' }}</td>
                  <td><span class="chip" :class="nameCategoryTone(u.category) || undefined">{{ nameCategoryWord(u.category) }}</span><span v-if="u.renumbered" class="chip accent qn-tag">换号</span></td>
                  <td class="cell-mono">{{ nameRefText(u) }}</td>
                  <td><template v-if="nameUnitBaseline(u)">{{ nameUnitBaseline(u) }}</template><span v-else class="cell-muted">—</span></td>
                  <td><template v-if="nameUnitRows(u)">{{ nameUnitRows(u) }}</template><span v-else class="cell-muted">—</span></td>
                </tr>
                <tr v-if="!names.units.shown.length"><td colspan="6" class="empty-cell">范围里没有有真实名字的交付单元</td></tr>
              </tbody>
            </table>
          </div>
          <button v-if="names.units.total > names.units.shown.length" type="button" class="btn-sm" data-more-units @click="names.moreUnits()">继续显示交付单元</button>
        </details>
        <p v-if="names.report?.stale_predecessors?.length" class="q-note">已排除的同名旧记录 · {{ names.report.stale_predecessors.join('、') }}</p>
        <details id="qn-extras" class="qn-more" :class="{ hidden: !names.report }">
          <summary>{{ names.extras.summary }}</summary>
          <ul class="qn-list">
            <li v-for="(w, i) in names.extras.warnings" :key="'w' + i" data-extra="warning">告警：{{ w }}</li>
            <li v-for="(d, i) in names.extras.duplicates" :key="'d' + i" data-extra="duplicate">重名（不配对、不出行）：{{ d }}</li>
            <li v-for="(e, i) in names.extras.elsewhere" :key="'e' + i" data-extra="elsewhere">别的库里也有这个名称（只提示，不算同一个构件）：{{ e }}</li>
            <li data-extra="skipped">只计数、不出行的：{{ names.extras.skipped }}</li>
          </ul>
        </details>
      </section>
    </div>
  </div>
</template>
