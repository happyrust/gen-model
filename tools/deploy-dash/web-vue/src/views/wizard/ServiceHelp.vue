<script setup lang="ts">
import { computed } from 'vue';
import { useStatusStore } from '../../stores/statusStore';
import { useUiStore } from '../../stores/uiStore';
import { useLogStore } from '../../stores/logStore';

const status = useStatusStore();
const ui = useUiStore();
const roles = [
  ['database', '数据库', '后端与 rs-server 都要连它。先查地址、账号、密码和端口是否匹配。'],
  ['backend', '模型后端', '提供工程、房间和模型数据。页面能打开但没有数据时，检查后端日志和 MDB。'],
  ['rs_server', 'rs-server', '提供 Plant UI 网页。未启用时，面板可使用后端提供的 Plant UI。'],
  ['frontend', '前端', '提供 plant3d-web，对应面板里的「打开网页」。']
];
const services = computed(() => roles.map(([name, label, help]) => {
  const item = status.lastStatus?.services?.find((s: {name: string}) => s.name === name);
  const port = item?.port;
  const disabled = item?.enabled === false || item?.state === 'disabled';
  return { name, label, help, port: Number.isInteger(port) && port > 0 && port <= 65535 ? port : '未提供',
    state: status.connView.wrapStale || status.ctx?.down || !item ? '待检查' : disabled ? '未启用' : item.state === 'ok' ? '正常'
      : item.reason_code === 'port_taken' ? '端口被占用' : '未就绪' };
}));
function logs(name: string) { useLogStore().focusLog(name); }
</script>

<template>
  <details class="guide-network">
    <summary>访问不了？检查数据库和服务端口</summary>
    <p>先看数据库，再检查打不开的服务。下表是面板上报的状态，浏览器能否访问还要在使用网页的电脑上确认。</p>
    <div v-for="s in services" :key="s.name" class="guide-port">
      <strong>{{ s.label }} · {{ s.port }} <small :class="{ 'guide-ok': s.state === '正常' }">{{ s.state }}</small></strong>
      <span>{{ s.help }}</span>
      <div class="guide-actions">
        <button class="btn-sm" @click="ui.openServiceConfig(s.name)">设置</button>
        <button class="btn-sm" @click="logs(s.name)">日志</button>
      </div>
    </div>
    <p>在「概览与日志」点「自检」。服务未启动时先查日志，端口被占用时在设置中改用空闲端口。保存并热更新可能重启相关服务。</p>
    <p>Windows 可在部署电脑的 PowerShell 中运行以下命令。根据设置输入主机名与上表对应的端口。本机服务通常填写 localhost。</p>
    <code>Test-NetConnection -ComputerName (Read-Host '主机名') -Port (Read-Host '端口')</code>
    <p>TcpTestSucceeded 为 False 时检查服务是否监听、访问范围和防火墙。为 True 仅表示端口可达，还要核对数据库登录和应用日志。外网还需检查防火墙、网关和端口映射。请从获授权的外部电脑实际打开页面，数据库端口无需对外开放。</p>
    <button class="btn-sm" @click="ui.switchView('overview')">去概览与日志</button>
  </details>
</template>
