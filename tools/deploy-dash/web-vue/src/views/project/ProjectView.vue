<script setup lang="ts">
// 「项目管理」页（ADR-108，旧页面的 #view-project）：必备数据库的状态表、说明、摘要、「重新初始化全部必备数据…」、重新读取；
// 点一行在下面看这个库在库里的数据（ProjectBrowse）。读和算都在 projectStore；视图常驻页面，切页只切换 .hidden，
// 进页时读一次（boot.ts 登记）。元素 id 沿用旧页面的。
import AppIcon from '../../components/icons/AppIcon.vue';
import { projLibState, projTime, type ProjLib } from '../../stores/projectModel';
import { useProjectStore } from '../../stores/projectStore';
import { useUiStore } from '../../stores/uiStore';
import ProjectBrowse from './ProjectBrowse.vue';

const ui = useUiStore();
const project = useProjectStore();

const state = (l: ProjLib) => projLibState(l, project.paused);
const written = (l: ProjLib): string => (l.write_state ? projTime(l.write_state.finished_at || l.write_state.started_at) : '');
/** 文件属于别的工程（外部引用的库）时，文件名后面注一句 */
const otherProject = (l: ProjLib): string => (l.project && project.meta && l.project !== project.meta.project ? l.project : '');

function reinitAll(): void {
  if (project.reinitAllOff) return;
  void project.confirmReinit(null);
}
</script>

<template>
  <section id="view-project" class="panel-card" :class="{ hidden: ui.curView !== 'project' }" aria-label="项目管理">
    <div class="card-head">
      <div class="card-head-left">
        <h2 class="card-title">项目管理</h2>
        <span id="project-summary" class="card-note">{{ project.summary }}</span>
      </div>
      <div class="card-tools">
        <button id="project-reinit-all" class="btn-sm" :aria-disabled="project.reinitAllOff ? 'true' : undefined" :data-tip="project.reinitAllOff || undefined" @click="reinitAll">重新初始化全部必备数据…</button>
        <button id="project-refresh" class="btn-sm ghost icon-only" aria-label="重新读取必备数据状态" data-tip="重新读取" @click="project.loadProject()"><AppIcon name="restart" cls="sm" /></button>
      </div>
    </div>
    <p class="card-note">必备数据就是系统库与字典库（SYST / COMM / MISC / GLB / GLOB / DICT）：站点每次启动都会把没入过库的放进库里。点一行看这个库在库里的数据。</p>
    <div id="project-notes" class="rooms-notes" :class="{ hidden: !project.notes.length }">
      <div v-for="(n, i) in project.notes" :key="i" class="rooms-note" :class="n.tone || undefined">
        <div>{{ n.text + (n.action ? ' ' : '') }}<button v-if="n.action === 'retry'" type="button" class="link-btn" @click="project.loadProject()">重试</button></div>
      </div>
    </div>
    <div class="table-scroll">
      <table class="data-table">
        <thead><tr><th>库号</th><th>类型</th><th>文件</th><th class="num">文件最新会话</th><th class="num">库里水位</th><th>状态</th><th class="num">元素</th><th>最后写入</th><th></th></tr></thead>
        <tbody id="project-libs-body">
          <tr v-for="l in project.libs" :key="l.dbnum" class="pick" :class="{ selected: l.dbnum === project.sel }" :data-db="l.dbnum" @click="project.selectLib(l.dbnum)">
            <td class="cell-mono">{{ l.dbnum }}</td>
            <td>{{ l.db_type || '—' }}</td>
            <td class="cell-mono" :data-tip="l.file_path || undefined">{{ l.file_name || '—' }}<span v-if="otherProject(l)" class="cell-muted">（{{ otherProject(l) }}）</span></td>
            <td class="num">{{ l.file_latest_sesno }}</td>
            <td class="num">{{ l.applied_sesno }}</td>
            <td><span class="chip" :class="state(l).tone || undefined">{{ state(l).text }}</span></td>
            <td class="num"><span v-if="l.elements == null" class="cell-muted">—</span><template v-else>{{ l.elements }}</template></td>
            <td><span v-if="!written(l)" class="cell-muted">—</span><template v-else>{{ written(l) }}</template></td>
            <td class="col-act"><button v-if="!l.excluded" type="button" class="btn-sm ghost" :data-db="l.dbnum" @click.stop="project.confirmReinit([l.dbnum])">重新初始化…</button></td>
          </tr>
          <tr v-if="!project.libs.length"><td colspan="9" class="empty-cell">{{ project.libsEmptyText }}</td></tr>
        </tbody>
      </table>
    </div>
    <ProjectBrowse />
  </section>
</template>
