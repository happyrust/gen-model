<script setup lang="ts">
import ResourcePanel from '../ResourcePanel.vue';
// 「设置」页（旧页面的 #view-config）：按服务分组（通用、数据库、后端、rs-server、前端），顶上一条吸顶的分组按钮。
// 读、存、对照别的站点在 configStore；这里管要量页面的几样（旧的 syncCfgOffsets、spyConfigGroups、scrollToConfigGroup），
// 登记给 configStore 用。表单的值不进状态（契约 C10）：读到设置时写进输入框，保存时从输入框读。
import { nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import AppIcon from '../../components/icons/AppIcon.vue';
import SvcIcon from '../../components/icons/SvcIcon.vue';
import { CFG_GROUPS, useConfigStore, type ConfigForm } from '../../stores/configStore';
import { useFleetStore } from '../../stores/fleetStore';
import { useRoomsStore } from '../../stores/roomsStore';
import { useUiStore } from '../../stores/uiStore';
import RoomRulePanel from '../rooms/RoomRulePanel.vue';

const ui = useUiStore();
const cfg = useConfigStore();
const fleet = useFleetStore();
const rooms = useRoomsStore();

const NAV: [string, string][] = [['general', '通用'], ['database', '数据库'], ['backend', '后端'], ['rs_server', 'rs-server'], ['frontend', '前端']];
// 旧页面两个下拉框里各项之间的换行和缩进是文本节点，走查录的页面结构里原样记着；模板会把它们压掉，这里照写
const WS_OPT = '\n              ';
const WS_END = '\n            ';
const viewEl = ref<HTMLElement | null>(null);
const navBar = ref<HTMLElement | null>(null);
/** 分组按钮亮在哪一组 */
const active = ref('general');
/** 刚跳到的那一组闪一下 */
const flashing = ref('');
let spyLockUntil = 0;
let flashTimer = 0;

const field = <T extends HTMLElement = HTMLInputElement>(id: string): T | null => (viewEl.value ? viewEl.value.querySelector<T>('#' + id) : null);
const groupEl = (g: string): HTMLElement | null => field<HTMLElement>('cfg-grp-' + g);

// 保存那一刻从页面上读各栏（下拉框是选中的 value）
const IDS: Record<keyof ConfigForm, string> = {
  e3d_root: 'cfg-e3d-root', name: 'cfg-name', dir: 'cfg-dir', code: 'cfg-code', version: 'cfg-version', mdb: 'cfg-mdb',
  db_host: 'cfg-db-host', db_user: 'cfg-db-user', db_pass: 'cfg-db-pass', port_db: 'cfg-port-db', port_be: 'cfg-port-be',
  port_rs: 'cfg-port-rs',
  rs_plat_url: 'cfg-rs-plat-url', rs_plat_ukey: 'cfg-rs-plat-ukey', rs_puhua_ip: 'cfg-rs-puhua-ip',
  rs_puhua_port: 'cfg-rs-puhua-port',
  rs_puhua_user: 'cfg-rs-puhua-user', rs_puhua_pass: 'cfg-rs-puhua-pass',
  rs_mysql_ip: 'cfg-rs-mysql-ip', rs_mysql_port: 'cfg-rs-mysql-port', rs_mysql_user: 'cfg-rs-mysql-user', rs_mysql_pass: 'cfg-rs-mysql-pass',
  port_fe: 'cfg-port-fe', loopback: 'cfg-loopback'
};
function read(): ConfigForm {
  const out = {} as ConfigForm;
  for (const k of Object.keys(IDS) as (keyof ConfigForm)[]) {
    const el = field<HTMLInputElement | HTMLSelectElement>(IDS[k]);
    out[k] = el ? el.value : '';
  }
  return out;
}
// 读到设置：把各栏写进输入框（版本下拉框里缺的项在这之前已经补上）
function apply(): void {
  const f = cfg.fill;
  if (!f.seq) return;
  for (const k of Object.keys(IDS) as (keyof ConfigForm)[]) {
    const el = field<HTMLInputElement | HTMLSelectElement>(IDS[k]);
    if (el) el.value = f[k];
  }
}

// 分组按钮条吸在哪、跳转落在哪，样式里靠两个值算：--cfg-top 窄屏时要让开吸顶的顶栏，宽屏时写 0；
// --cfg-bar 是按钮条自己的高度（很窄时会折行），设置页没显示时量不到，保留上一次的值
function syncOffsets(): void {
  const view = viewEl.value;
  if (!view) return;
  const topbar = document.querySelector<HTMLElement>('.topbar');
  const stuck = !!topbar && getComputedStyle(topbar).position === 'sticky';
  view.style.setProperty('--cfg-top', (stuck && topbar ? topbar.getBoundingClientRect().height : 0) + 'px');
  const h = navBar.value ? navBar.value.getBoundingClientRect().height : 0;
  if (h > 0) view.style.setProperty('--cfg-bar', h + 'px');
}
// 滚动时分组按钮跟着亮：亮的是顶边已经到了按钮条下沿的最后一组（跳转的落点在按钮条下沿往下 8px，判断线放在 12px）
function spy(): void {
  if (ui.curView !== 'config' || Date.now() < spyLockUntil) return;
  const bar = navBar.value;
  if (!bar) return;
  const line = bar.getBoundingClientRect().bottom + 12;
  let cur = CFG_GROUPS[0];
  for (const g of CFG_GROUPS) {
    const el = groupEl(g);
    if (el && el.getBoundingClientRect().top <= line) cur = g;
  }
  active.value = cur;
}
// 滚到某一组，高亮一下并把焦点放到组里第一个输入框；不认识的组落到通用
function scrollTo(grp: string): void {
  const g = CFG_GROUPS.includes(grp) ? grp : 'general';
  const el = groupEl(g);
  if (!el) return;
  active.value = g;
  spyLockUntil = Date.now() + 900;
  const reduce = !!window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  el.scrollIntoView({ behavior: reduce ? 'auto' : 'smooth', block: 'start' });
  flashing.value = g;
  clearTimeout(flashTimer);
  flashTimer = window.setTimeout(() => { flashing.value = ''; }, 1600);
  const first = el.querySelector<HTMLElement>('input:not([type=hidden]), select');
  if (first) first.focus({ preventScroll: true });
}

// 切到设置页时 configStore.loadConfig 立刻要量，这时页面还没把这一页显示出来（各组量出来都是 0）：等画完这一轮再量
function whenShown(fn: () => void): void {
  const view = viewEl.value;
  if (view && view.classList.contains('hidden') && ui.curView === 'config') void nextTick(fn);
  else fn();
}

let queued = false;
function onScroll(): void {
  if (queued || ui.curView !== 'config') return;
  queued = true;
  requestAnimationFrame(() => { queued = false; spy(); });
}
function onResize(): void {
  syncOffsets();
  onScroll();
}

watch(() => cfg.fill.seq, apply, { flush: 'post' });
onMounted(() => {
  cfg.registerForm(read);
  cfg.registerLayout({ syncOffsets: () => whenShown(syncOffsets), spy: () => whenShown(spy), scrollTo });
  apply();
  syncOffsets();
  // 宽屏时滚的是主栏，窄屏时滚的是整页
  const main = document.getElementById('main-col');
  if (main) main.addEventListener('scroll', onScroll, { passive: true });
  window.addEventListener('scroll', onScroll, { passive: true });
  window.addEventListener('resize', onResize);
});
onBeforeUnmount(() => {
  cfg.registerLayout(null);
  const main = document.getElementById('main-col');
  if (main) main.removeEventListener('scroll', onScroll);
  window.removeEventListener('scroll', onScroll);
  window.removeEventListener('resize', onResize);
  clearTimeout(flashTimer);
});
</script>

<template>
  <section id="view-config" ref="viewEl" class="panel-card" :class="{ hidden: ui.curView !== 'config' }" aria-label="设置">
    <div class="card-head">
      <div class="card-head-left">
        <h2 class="card-title">设置</h2>
        <span id="cfg-target-banner" class="card-note">目标服务器 <b id="cfg-target-label">{{ cfg.targetText }}</b></span>
      </div>
      <div class="card-tools">
        <button type="button" class="btn-sm ghost" @click="fleet.promptAddServer()">换一台服务器…</button>
      </div>
    </div>
    <div class="box-pad">
      <div id="cfg-lock-banner" class="cfg-alert" :class="{ hidden: !cfg.lockBanner.shown }" role="status">
        <AppIcon name="alert" cls="sm" />
        <span id="cfg-lock-text">{{ cfg.lockBanner.text }}</span>
      </div>
      <div id="cfg-nav-bar" ref="navBar" class="cfg-nav-bar">
        <nav id="cfg-nav" class="pill-group cfg-nav" aria-label="设置分组">
          <button v-for="[g, label] in NAV" :key="g" type="button" class="pill-btn" :class="{ active: active === g }" :data-cfg-goto="g" :aria-pressed="active === g ? 'true' : 'false'" @click="cfg.gotoConfigGroup(g)">{{ label }}</button>
        </nav>
      </div>
      <div class="cfg-groups">
        <section id="cfg-grp-general" class="cfg-group" :class="{ flash: flashing === 'general' }" data-cfg-grp="general" aria-labelledby="cfg-grp-general-t">
          <header class="cfg-group-head">
            <span class="svc-ico" aria-hidden="true"><svg class="ico"><use href="#i-gear" /></svg></span>
            <div class="cfg-group-ttl"><h3 id="cfg-grp-general-t">通用</h3><span class="cfg-group-sub">对整套服务都生效的网络与资源护栏</span></div>
            <button v-if="cfg.canHotApply" id="btn-cfg-apply-general" type="button" class="btn-sm ghost cfg-group-apply" data-cfg-apply="general" :disabled="cfg.saving" @click="cfg.applyConfig('general')">应用本组</button>
          </header>
          <div class="form-grid">
            <label for="cfg-loopback">访问范围</label>
            <div class="select-wrap"><select id="cfg-loopback">{{ WS_OPT }}<option value="false">局域网和公网都能访问</option>{{ WS_OPT }}<option value="true">只有本机（127.0.0.1）</option>{{ WS_END }}</select></div>
          </div>
          <div id="cfg-guard-box" class="cfg-section-box" :class="{ hidden: !cfg.guardItems }">
            <div class="cfg-section-title">护栏线与端口保护（guard）</div>
            <div id="cfg-guard-grid" class="cfg-guard-grid">
              <div v-for="[k, val] in cfg.guardItems || []" :key="k" class="cfg-guard-item"><span class="k">{{ k }}</span><span class="v">{{ val }}</span></div>
            </div>
          </div>
        </section>

        <ResourcePanel :form="cfg.resourceState" :disabled="cfg.saving" @refresh="cfg.refreshResources()">
          <button v-if="cfg.canHotApply" type="button" class="btn-sm ghost" :disabled="cfg.saving" @click="cfg.applyConfig('resources')">应用资源配置</button>
        </ResourcePanel>
        <p v-if="cfg.fill.seq && !cfg.resourceState.advice" class="form-note">当前代理或启动脚本未提供 Windows 资源配置。</p>
        <section id="cfg-grp-database" class="cfg-group" :class="{ flash: flashing === 'database' }" data-cfg-grp="database" aria-labelledby="cfg-grp-database-t">
          <header class="cfg-group-head">
            <span class="svc-ico" data-cfg-ico="database" aria-hidden="true"><SvcIcon name="database" /></span>
            <div class="cfg-group-ttl"><h3 id="cfg-grp-database-t">数据库</h3><span class="cfg-group-sub">SurrealDB 的地址、端口与登录账号；后端和 rs-server 都连它</span></div>
            <span id="cfg-state-database" class="cfg-group-state"><span v-if="cfg.groupStates.database" class="st-pill" :class="cfg.groupStates.database.cls"><AppIcon v-if="cfg.groupStates.database.icon" :name="cfg.groupStates.database.icon" />{{ cfg.groupStates.database.text }}</span></span>
            <button v-if="cfg.canHotApply" id="btn-cfg-apply-database" type="button" class="btn-sm ghost cfg-group-apply" data-cfg-apply="database" :disabled="cfg.saving" @click="cfg.applyConfig('database')">应用本组</button>
          </header>
          <div class="form-grid">
            <label for="cfg-db-host">数据库 IP</label><input id="cfg-db-host" @change="cfg.refreshResources()" type="text" placeholder="默认本机 IP">
            <label for="cfg-port-db">数据库端口</label><input id="cfg-port-db" type="number" min="1" max="65535" placeholder="如 8009">
            <label for="cfg-db-user">数据库用户名</label><input id="cfg-db-user" type="text" placeholder="如 root">
            <label for="cfg-db-pass">数据库密码</label><input id="cfg-db-pass" type="password" autocomplete="new-password" :placeholder="cfg.passPlaceholder">
          </div>
        </section>

        <section id="cfg-grp-backend" class="cfg-group" :class="{ flash: flashing === 'backend' }" data-cfg-grp="backend" aria-labelledby="cfg-grp-backend-t">
          <header class="cfg-group-head">
            <span class="svc-ico" data-cfg-ico="backend" aria-hidden="true"><SvcIcon name="backend" /></span>
            <div class="cfg-group-ttl"><h3 id="cfg-grp-backend-t">后端</h3><span class="cfg-group-sub">gen-model 的端口与工程参数，会写进 work/backend/DbOption.toml</span></div>
            <span id="cfg-state-backend" class="cfg-group-state"><span v-if="cfg.groupStates.backend" class="st-pill" :class="cfg.groupStates.backend.cls"><AppIcon v-if="cfg.groupStates.backend.icon" :name="cfg.groupStates.backend.icon" />{{ cfg.groupStates.backend.text }}</span></span>
            <button v-if="cfg.canHotApply" id="btn-cfg-apply-backend" type="button" class="btn-sm ghost cfg-group-apply" data-cfg-apply="backend" :disabled="cfg.saving" @click="cfg.applyConfig('backend')">应用本组</button>
          </header>
          <div class="form-grid">
            <label for="cfg-port-be">后端端口</label><input id="cfg-port-be" type="number" min="1" max="65535" placeholder="如 8022">
          </div>
          <div v-if="cfg.canHotApply && cfg.historyEnabled !== undefined" class="cfg-section-box">
            <button type="button" class="btn-sm ghost" :disabled="cfg.saving" @click="cfg.applyConfig('history')">{{ cfg.historyEnabled ? '停用历史归档' : '启用历史归档' }}</button>
            <span class="form-note">仅对本站点生效。不自动订阅新库，停用保留历史和订阅。只应用此项。</span>
          </div>
          <div class="cfg-sub-title">工程参数</div>
          <div class="form-grid">
            <label for="cfg-e3d-root">E3D 根目录</label><input id="cfg-e3d-root" type="text" placeholder="如 D:\AVEVA\Projects\E3D3.1 或 \\服务器\共享\E3D">
            <label for="cfg-name">工程名称</label><input id="cfg-name" type="text" placeholder="如 AvevaPlantSample" :readonly="cfg.nameLocked">
            <div id="cfg-name-msg" class="field-msg">{{ cfg.nameNote }}</div>
            <label for="cfg-dir">工程子目录（可选）</label><input id="cfg-dir" type="text" placeholder="留空表示直接使用 E3D 根目录">
            <label for="cfg-code">工程代号</label><input id="cfg-code" type="text" placeholder="如 9002">
            <label for="cfg-version">E3D 版本</label>
            <div class="select-wrap"><select id="cfg-version">{{ WS_OPT }}<option value="e3d31">e3d31</option>{{ WS_OPT }}<option value="e3d210">e3d210</option>{{ WS_END }}<option v-for="v in cfg.versions.slice(2)" :key="v" :value="v">{{ v }}</option></select></div>
            <label for="cfg-mdb">MDB 名称</label><input id="cfg-mdb" type="text" placeholder="如 ALL">
          </div>
          <div id="cfg-rooms" :class="{ hidden: !rooms.configRooms }">
            <RoomRulePanel prefix="cfg" />
          </div>
          <div id="cfg-drift-box" class="cfg-section-box" :class="{ hidden: !cfg.drift.length }">
            <div class="cfg-section-title">两边配置差异（stack.toml 与后端 DbOption.toml）</div>
            <table class="cfg-drift-table">
              <thead><tr><th>配置项</th><th>应当是 (stack.toml)</th><th>现在是 (后端)</th></tr></thead>
              <tbody id="cfg-drift-body">
                <tr v-for="(d, i) in cfg.drift" :key="i"><td class="cell-mono">{{ d.key }}</td><td class="cell-mono">{{ d.want }}</td><td class="cell-mono">{{ d.have }}</td></tr>
              </tbody>
            </table>
          </div>
        </section>

        <section id="cfg-grp-rs_server" class="cfg-group" :class="{ flash: flashing === 'rs_server' }" data-cfg-grp="rs_server" aria-labelledby="cfg-grp-rs_server-t">
          <header class="cfg-group-head">
            <span class="svc-ico" data-cfg-ico="rs_server" aria-hidden="true"><SvcIcon name="rs_server" /></span>
            <div class="cfg-group-ttl"><h3 id="cfg-grp-rs_server-t">rs-server</h3><span class="cfg-group-sub">rs-plant 服务（含 plant-ui 网页）端口及布置平台 / MySQL 接口，会写进 work/rs-server/DbOption.toml</span></div>
            <span id="cfg-state-rs_server" class="cfg-group-state"><span v-if="cfg.groupStates.rs_server" class="st-pill" :class="cfg.groupStates.rs_server.cls"><AppIcon v-if="cfg.groupStates.rs_server.icon" :name="cfg.groupStates.rs_server.icon" />{{ cfg.groupStates.rs_server.text }}</span></span>
            <button v-if="cfg.canHotApply" id="btn-cfg-apply-rs_server" type="button" class="btn-sm ghost cfg-group-apply" data-cfg-apply="rs_server" :disabled="cfg.saving" @click="cfg.applyConfig('rs_server')">应用本组</button>
          </header>
          <div class="form-grid">
            <label for="cfg-port-rs">rs-server 端口</label><input id="cfg-port-rs" type="number" min="1" max="65535" placeholder="如 9098">
          </div>
          <div class="cfg-sub-title">布置平台接口与材料库</div>
          <div class="form-grid">
            <label for="cfg-rs-plat-url">布置平台地址</label><input id="cfg-rs-plat-url" type="text" placeholder="如 http://10.0.0.10:8080">
            <label for="cfg-rs-plat-ukey">平台令牌 (plat_ukey)</label><input id="cfg-rs-plat-ukey" type="password" autocomplete="new-password" :placeholder="cfg.platUkeyPlaceholder">
            <label for="cfg-rs-puhua-ip">布置平台材料库地址</label><input id="cfg-rs-puhua-ip" type="text" placeholder="不带端口，如 10.0.0.10">
            <label for="cfg-rs-puhua-port">布置平台材料库端口</label><input id="cfg-rs-puhua-port" type="number" min="1" max="65535" placeholder="如 3306">
            <label for="cfg-rs-puhua-user">布置平台材料库用户名</label><input id="cfg-rs-puhua-user" type="text" placeholder="如 root">
            <label for="cfg-rs-puhua-pass">布置平台材料库密码</label><input id="cfg-rs-puhua-pass" type="password" autocomplete="new-password" :placeholder="cfg.puhuaPassPlaceholder">
          </div>
          <div class="cfg-sub-title">MySQL 业务库（可选）</div>
          <div class="form-grid">
            <label for="cfg-rs-mysql-ip">MySQL 地址</label><input id="cfg-rs-mysql-ip" type="text" placeholder="不带端口，如 10.0.0.11">
            <label for="cfg-rs-mysql-port">MySQL 端口</label><input id="cfg-rs-mysql-port" type="number" min="1" max="65535" placeholder="如 3306">
            <label for="cfg-rs-mysql-user">MySQL 用户名</label><input id="cfg-rs-mysql-user" type="text" placeholder="如 root">
            <label for="cfg-rs-mysql-pass">MySQL 密码</label><input id="cfg-rs-mysql-pass" type="password" autocomplete="new-password" :placeholder="cfg.rsMysqlPassPlaceholder">
          </div>
        </section>

        <section id="cfg-grp-frontend" class="cfg-group" :class="{ flash: flashing === 'frontend' }" data-cfg-grp="frontend" aria-labelledby="cfg-grp-frontend-t">
          <header class="cfg-group-head">
            <span class="svc-ico" data-cfg-ico="frontend" aria-hidden="true"><SvcIcon name="frontend" /></span>
            <div class="cfg-group-ttl"><h3 id="cfg-grp-frontend-t">前端</h3><span class="cfg-group-sub">plant3d-web 网页的监听端口</span></div>
            <span id="cfg-state-frontend" class="cfg-group-state"><span v-if="cfg.groupStates.frontend" class="st-pill" :class="cfg.groupStates.frontend.cls"><AppIcon v-if="cfg.groupStates.frontend.icon" :name="cfg.groupStates.frontend.icon" />{{ cfg.groupStates.frontend.text }}</span></span>
            <button v-if="cfg.canHotApply" id="btn-cfg-apply-frontend" type="button" class="btn-sm ghost cfg-group-apply" data-cfg-apply="frontend" :disabled="cfg.saving" @click="cfg.applyConfig('frontend')">应用本组</button>
          </header>
          <div class="form-grid">
            <label for="cfg-port-fe">前端端口</label><input id="cfg-port-fe" type="number" min="1" max="65535" placeholder="如 3100">
          </div>
        </section>
      </div>
      <div class="form-actions">
        <button v-if="cfg.canHotApply" id="btn-save-apply" class="primary" :disabled="cfg.saving" @click="cfg.applyConfig('all')">保存并热更新</button>
        <button id="btn-save-redeploy" :class="{ primary: !cfg.canHotApply }" :disabled="cfg.saving" @click="cfg.saveAndRedeploy()">保存并重新部署</button>
        <button @click="cfg.saveConfigOnly()">只保存</button>
        <button class="ghost" @click="cfg.loadConfig()">重新读取</button>
        <span id="cfg-msg" :class="cfg.msgCls" role="status">{{ cfg.msgText }}</span>
      </div>
      <p class="form-note">「保存并热更新」或各组「应用本组」仅保存变更项并重启受影响且正在运行的服务，未受影响的服务保持运行不中断。「只保存」要求所有服务已经停止。「保存并重新部署」会全停后写入并重启全套；改了端口要确认防火墙和云安全组已经放行。</p>
    </div>
  </section>
</template>
