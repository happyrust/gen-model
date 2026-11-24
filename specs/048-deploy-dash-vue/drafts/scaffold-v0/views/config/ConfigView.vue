<script setup lang="ts">
// 设置视图组件（通用 / 数据库 / 后端 / rs-server / 前端 5 分组设置与两边配置差异表）
const w = () => (typeof window !== 'undefined' ? (window as any) : {});

function onPromptAddServer() {
  if (typeof w().promptAddServer === 'function') w().promptAddServer();
}
function onApplyRoomPreset(preset: string) {
  if (typeof w().applyRoomRulePreset === 'function') w().applyRoomRulePreset(preset, 'cfg');
}
function onSyncRoomsConfig() {
  if (typeof w().syncRoomsConfig === 'function') w().syncRoomsConfig();
}
function onPreviewRoomRules() {
  if (typeof w().previewRoomRules === 'function') w().previewRoomRules();
}
function onSaveRoomRulesOnly() {
  if (typeof w().saveRoomRulesOnly === 'function') w().saveRoomRulesOnly();
}
function onSaveAndReinitRooms() {
  if (typeof w().saveAndReinitRooms === 'function') w().saveAndReinitRooms();
}
function onHideRoomPreview() {
  if (typeof w().setHidden === 'function') w().setHidden('cfg-room-preview', true);
}
function onSaveAndRedeploy() {
  if (typeof w().saveAndRedeploy === 'function') w().saveAndRedeploy();
}
function onSaveConfigOnly() {
  if (typeof w().saveConfigOnly === 'function') w().saveConfigOnly();
}
function onLoadConfig() {
  if (typeof w().loadConfig === 'function') w().loadConfig();
}
</script>

<template>
  <section id="view-config" class="panel-card hidden" aria-label="设置">
    <div class="card-head">
      <div class="card-head-left">
        <h2 class="card-title">设置</h2>
        <span class="card-note" id="cfg-target-banner">目标服务器 <b id="cfg-target-label">当前面板</b></span>
      </div>
      <div class="card-tools">
        <button type="button" class="btn-sm ghost" @click="onPromptAddServer">换一台服务器…</button>
      </div>
    </div>
    <div class="box-pad">
      <div id="cfg-lock-banner" class="cfg-alert hidden" role="status">
        <svg class="ico sm" aria-hidden="true"><use href="#i-alert"/></svg>
        <span id="cfg-lock-text"></span>
      </div>
      <div class="cfg-nav-bar" id="cfg-nav-bar">
        <nav class="pill-group cfg-nav" id="cfg-nav" aria-label="设置分组">
          <button type="button" class="pill-btn active" data-cfg-goto="general" aria-pressed="true">通用</button>
          <button type="button" class="pill-btn" data-cfg-goto="database" aria-pressed="false">数据库</button>
          <button type="button" class="pill-btn" data-cfg-goto="backend" aria-pressed="false">后端</button>
          <button type="button" class="pill-btn" data-cfg-goto="rs_server" aria-pressed="false">rs-server</button>
          <button type="button" class="pill-btn" data-cfg-goto="frontend" aria-pressed="false">前端</button>
        </nav>
      </div>
      <div class="cfg-groups">
        <section class="cfg-group" id="cfg-grp-general" data-cfg-grp="general" aria-labelledby="cfg-grp-general-t">
          <header class="cfg-group-head">
            <span class="svc-ico" aria-hidden="true"><svg class="ico"><use href="#i-gear"/></svg></span>
            <div class="cfg-group-ttl"><h3 id="cfg-grp-general-t">通用</h3><span class="cfg-group-sub">对整套服务都生效的网络与资源护栏</span></div>
          </header>
          <div class="form-grid">
            <label for="cfg-loopback">访问范围</label>
            <div class="select-wrap"><select id="cfg-loopback">
              <option value="false">局域网和公网都能访问</option>
              <option value="true">只有本机（127.0.0.1）</option>
            </select></div>
          </div>
          <div id="cfg-guard-box" class="cfg-section-box hidden">
            <div class="cfg-section-title">护栏线与端口保护（guard）</div>
            <div id="cfg-guard-grid" class="cfg-guard-grid"></div>
          </div>
        </section>

        <section class="cfg-group" id="cfg-grp-database" data-cfg-grp="database" aria-labelledby="cfg-grp-database-t">
          <header class="cfg-group-head">
            <span class="svc-ico" data-cfg-ico="database" aria-hidden="true"></span>
            <div class="cfg-group-ttl"><h3 id="cfg-grp-database-t">数据库</h3><span class="cfg-group-sub">SurrealDB 的地址、端口与登录账号；后端和 rs-server 都连它</span></div>
            <span class="cfg-group-state" id="cfg-state-database"></span>
          </header>
          <div class="form-grid">
            <label for="cfg-db-host">数据库 IP</label><input type="text" id="cfg-db-host" placeholder="默认本机 IP">
            <label for="cfg-port-db">数据库端口</label><input type="number" id="cfg-port-db" min="1" max="65535" placeholder="如 8009">
            <label for="cfg-db-user">数据库用户名</label><input type="text" id="cfg-db-user" placeholder="如 root">
            <label for="cfg-db-pass">数据库密码</label><input type="password" id="cfg-db-pass" autocomplete="new-password" placeholder="留空不修改（或按模板默认）">
          </div>
        </section>

        <section class="cfg-group" id="cfg-grp-backend" data-cfg-grp="backend" aria-labelledby="cfg-grp-backend-t">
          <header class="cfg-group-head">
            <span class="svc-ico" data-cfg-ico="backend" aria-hidden="true"></span>
            <div class="cfg-group-ttl"><h3 id="cfg-grp-backend-t">后端</h3><span class="cfg-group-sub">gen-model 的端口与工程参数，会写进 work/backend/DbOption.toml</span></div>
            <span class="cfg-group-state" id="cfg-state-backend"></span>
          </header>
          <div class="form-grid">
            <label for="cfg-port-be">后端端口</label><input type="number" id="cfg-port-be" min="1" max="65535" placeholder="如 8022">
          </div>
          <div class="cfg-sub-title">工程参数</div>
          <div class="form-grid">
            <label for="cfg-e3d-root">E3D 根目录</label><input type="text" id="cfg-e3d-root" placeholder="如 D:\AVEVA\Projects\E3D3.1 或 \\服务器\共享\E3D">
            <label for="cfg-name">工程名称</label><input type="text" id="cfg-name" placeholder="如 AvevaPlantSample">
            <div id="cfg-name-msg" class="field-msg"></div>
            <label for="cfg-dir">工程子目录（可选）</label><input type="text" id="cfg-dir" placeholder="留空表示直接使用 E3D 根目录">
            <label for="cfg-code">工程代号</label><input type="text" id="cfg-code" placeholder="如 9002">
            <label for="cfg-version">E3D 版本</label>
            <div class="select-wrap"><select id="cfg-version">
              <option value="e3d31">e3d31</option>
              <option value="e3d210">e3d210</option>
            </select></div>
            <label for="cfg-mdb">MDB 名称</label><input type="text" id="cfg-mdb" placeholder="如 ALL">
          </div>
          <div id="cfg-rooms" class="hidden">
            <div class="cfg-sub-title">房间</div>
            <div class="preset-row" style="margin:6px 0 8px">
              <span class="card-note" style="align-self:center">快捷预设：</span>
              <button type="button" class="btn-sm" id="cfg-preset-rm" @click="onApplyRoomPreset('std_rm')">标准 -RM 模式（FRMW · 如 R972）</button>
              <button type="button" class="btn-sm" id="cfg-preset-r-code" @click="onApplyRoomPreset('dash_r_code')">-R- 编码模式（FRMW · 如 UJA10·30001）</button>
            </div>
            <div class="form-grid">
              <label for="cfg-room-enabled">房间开关</label>
              <label class="check"><input type="checkbox" id="cfg-room-enabled" checked @change="onSyncRoomsConfig"><span>本站点有房间（没有房间的站点关掉）</span></label>
              <label for="cfg-room-keywords">房间名称关键字</label><input type="text" id="cfg-room-keywords" placeholder="名称里带这些字的节点算房间，多个用逗号隔开，如 -RM">
              <label for="cfg-room-noun">房间节点类型</label>
              <input type="text" id="cfg-room-noun" list="cfg-room-noun-list" placeholder="如 FRMW、SBFR（留空按后端默认）">
              <datalist id="cfg-room-noun-list">
                <option value="FRMW"></option>
                <option value="SBFR"></option>
              </datalist>
              <label for="cfg-room-panel-depth">面板搜索层数</label>
              <input type="number" id="cfg-room-panel-depth" min="1" max="8" placeholder="面板在房间节点下最多搜几层，如 2（留空按后端默认）">
              <label for="cfg-room-extract-rule">房间号提取正则</label>
              <input type="text" id="cfg-room-extract-rule" placeholder="留空按 - 分割取最后一段；填正则如 -R-([^-]+) 或 ([A-Z0-9]+·\d+)（有捕获组取第 1 组）">
              <label for="cfg-room-name-rule">房间号命名正则</label>
              <input type="text" id="cfg-room-name-rule" placeholder="如 ^[A-Z]\d{3}$ 或 ^[A-Z0-9]+·\d+$；留空表示不校验房间号">
              <div id="cfg-room-note" class="field-msg"></div>
            </div>
            <div class="form-actions" style="margin-top:8px">
              <button type="button" id="btn-room-preview" @click="onPreviewRoomRules">预览房间号</button>
              <button type="button" id="btn-room-save" @click="onSaveRoomRulesOnly">保存房间规则</button>
              <button type="button" class="primary" id="btn-room-save-reinit" @click="onSaveAndReinitRooms">保存并重新初始化房间模型</button>
              <span id="cfg-room-save-msg" class="form-msg" role="status"></span>
            </div>
            <div id="cfg-room-preview" class="cfg-section-box hidden" style="margin-top:10px">
              <div class="cfg-section-title" style="display:flex;justify-content:space-between;align-items:center;gap:8px">
                <span id="cfg-room-preview-summary">房间号提取预览</span>
                <button type="button" class="btn-sm ghost" @click="onHideRoomPreview">收起</button>
              </div>
              <div class="table-scroll short" style="max-height:260px">
                <table class="cfg-drift-table">
                  <thead><tr><th>节点名称</th><th>提取的房间号</th><th class="num">面板数</th><th>状态</th></tr></thead>
                  <tbody id="cfg-room-preview-body"></tbody>
                </table>
              </div>
            </div>
          </div>
          <div id="cfg-drift-box" class="cfg-section-box hidden">
            <div class="cfg-section-title">两边配置差异（stack.toml 与后端 DbOption.toml）</div>
            <table class="cfg-drift-table">
              <thead><tr><th>配置项</th><th>应当是 (stack.toml)</th><th>现在是 (后端)</th></tr></thead>
              <tbody id="cfg-drift-body"></tbody>
            </table>
          </div>
        </section>

        <section class="cfg-group" id="cfg-grp-rs_server" data-cfg-grp="rs_server" aria-labelledby="cfg-grp-rs_server-t">
          <header class="cfg-group-head">
            <span class="svc-ico" data-cfg-ico="rs_server" aria-hidden="true"></span>
            <div class="cfg-group-ttl"><h3 id="cfg-grp-rs_server-t">rs-server</h3><span class="cfg-group-sub">rs-plant 服务（含 plant-ui 网页）的监听端口</span></div>
            <span class="cfg-group-state" id="cfg-state-rs_server"></span>
          </header>
          <div class="form-grid">
            <label for="cfg-port-rs">rs-server 端口</label><input type="number" id="cfg-port-rs" min="1" max="65535" placeholder="如 9098">
          </div>
        </section>

        <section class="cfg-group" id="cfg-grp-frontend" data-cfg-grp="frontend" aria-labelledby="cfg-grp-frontend-t">
          <header class="cfg-group-head">
            <span class="svc-ico" data-cfg-ico="frontend" aria-hidden="true"></span>
            <div class="cfg-group-ttl"><h3 id="cfg-grp-frontend-t">前端</h3><span class="cfg-group-sub">plant3d-web 网页的监听端口</span></div>
            <span class="cfg-group-state" id="cfg-state-frontend"></span>
          </header>
          <div class="form-grid">
            <label for="cfg-port-fe">前端端口</label><input type="number" id="cfg-port-fe" min="1" max="65535" placeholder="如 3100">
          </div>
        </section>
      </div>
      <div class="form-actions">
        <button class="primary" id="btn-save-redeploy" @click="onSaveAndRedeploy">保存并重新部署</button>
        <button @click="onSaveConfigOnly">只保存</button>
        <button class="ghost" @click="onLoadConfig">重新读取</button>
        <span id="cfg-msg" class="form-msg" role="status"></span>
      </div>
      <p class="form-note">各组设置一起保存。「只保存」要求所有服务已经停止。「保存并重新部署」会先停掉在跑的服务，写入全部设置，再把全套重新启动；改了端口要确认防火墙和云安全组已经放行。</p>
    </div>
  </section>
</template>
