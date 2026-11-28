<script setup lang="ts">
// 项目管理页下半块（旧页面的 #project-browse）：选中那个库在库里的数据——按类型筛的片、名称搜索（回车或改完才生效）、
// 一页 50 行的元素表、翻页，点一行展开它的全部属性。元素明细免令牌模式也要登录：读到 401 只在页内说一句、给「登录」。
import { computed } from 'vue';
import AppIcon from '../../components/icons/AppIcon.vue';
import { useProjectStore } from '../../stores/projectStore';
import { useUiStore } from '../../stores/uiStore';

const ui = useUiStore();
const project = useProjectStore();
const lib = computed(() => project.selLib);
const title = computed(() => (lib.value ? `${lib.value.db_type} ${lib.value.dbnum} 库里的数据` : '库里的数据'));
const item = computed(() => project.detailItem);

function onSearch(e: Event): void {
  project.setQuery((e.target as HTMLInputElement).value);
}
function onNoteAction(action: string): void {
  if (action === 'login') ui.openTokenModal();
  else void project.loadElements();
}
</script>

<template>
  <div id="project-browse" class="proj-browse" :class="{ hidden: !lib }">
    <div class="card-head">
      <div class="card-head-left"><h3 id="project-browse-title" class="card-title">{{ title }}</h3></div>
      <div class="card-tools">
        <div class="search-wrap"><AppIcon name="search" /><input id="project-filter" v-model="project.filterText" type="search" placeholder="按名称搜索，回车生效" aria-label="按名称搜索" @change="onSearch" @keydown.enter="onSearch"></div>
      </div>
    </div>
    <div id="project-nouns" class="proj-nouns" aria-label="按类型筛选">
      <button v-for="c in project.nounChips" :key="c.noun" type="button" class="chip" :class="{ accent: project.noun === c.noun }" :data-noun="c.noun" @click="project.setNoun(c.noun)">{{ c.label + (c.rows != null ? ' ' : '') }}<span v-if="c.rows != null" class="cell-muted">{{ c.rows }}</span></button>
    </div>
    <div id="project-elem-notes" class="rooms-notes" :class="{ hidden: !project.elemNotes.length }">
      <div v-for="(n, i) in project.elemNotes" :key="i" class="rooms-note" :class="n.tone || undefined">
        <div>{{ n.text + (n.action ? ' ' : '') }}<button v-if="n.action" type="button" class="link-btn" @click="onNoteAction(n.action)">{{ n.action === 'login' ? '登录' : '重试' }}</button></div>
      </div>
    </div>
    <div class="table-scroll tall">
      <table class="data-table">
        <thead><tr><th>名称</th><th>类型</th><th>编号</th><th>父</th><th class="num">会话</th></tr></thead>
        <tbody id="project-elems-body">
          <tr v-for="r in project.items" :key="r.refno" class="pick" :class="{ selected: project.detail === r.refno }" :data-refno="r.refno" @click="project.showElement(r.refno)">
            <td><template v-if="r.name">{{ r.name }}</template><span v-else class="cell-muted">—</span></td>
            <td>{{ r.noun || '—' }}</td>
            <td class="cell-mono">{{ r.refno }}</td>
            <td class="cell-mono"><template v-if="r.owner">{{ r.owner }}</template><span v-else class="cell-muted">—</span></td>
            <td class="num"><span v-if="r.sesno == null" class="cell-muted">—</span><template v-else>{{ r.sesno }}</template></td>
          </tr>
          <tr v-if="!project.items.length"><td colspan="5" class="empty-cell">{{ project.elemsEmptyText }}</td></tr>
        </tbody>
      </table>
    </div>
    <div id="project-pager" class="proj-pager">
      <template v-if="project.pager">
        <span class="card-note">{{ project.pager.text }}</span>
        <button type="button" class="btn-sm ghost" :disabled="project.pager.prevOff" @click="project.goPage(-1)">上一页</button>
        <button type="button" class="btn-sm ghost" :disabled="project.pager.nextOff" @click="project.goPage(1)">下一页</button>
      </template>
    </div>
    <div id="project-detail" class="cfg-section-box" :class="{ hidden: !item }">
      <template v-if="item">
        <div class="cfg-section-title proj-detail-head">
          <span>{{ item.name || item.refno }} · {{ item.noun }} · <span class="cell-mono">{{ item.refno }}</span></span>
          <button type="button" class="btn-sm ghost" @click="project.showElement('')">收起</button>
        </div>
        <div class="table-scroll short">
          <table class="data-table proj-attrs">
            <tbody>
              <tr v-for="[k, v] in project.detailRows" :key="k"><td class="cell-mono">{{ k }}</td><td>{{ v }}</td></tr>
              <tr v-if="!project.detailRows.length"><td colspan="2" class="empty-cell">这个元素在库里没有属性行</td></tr>
            </tbody>
          </table>
        </div>
      </template>
    </div>
  </div>
</template>
