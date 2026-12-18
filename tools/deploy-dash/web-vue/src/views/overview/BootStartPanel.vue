<script setup lang="ts">
import { useBootStart } from '../../stores/bootStart';
const { capable, snapshot, error, busy, details, guide, taskLabels, phases, titles, rows, failed, summary, stamp, load } = useBootStart();
</script>

<template>
  <section v-if="capable" class="boot-panel" aria-label="服务器开机自启动">
    <div class="boot-line">
      <strong>开机自启动</strong>
      <span v-if="snapshot" :class="snapshot.task.state === 'configured' ? 'boot-ok' : 'boot-warning'">
        {{ snapshot.task.kind === 'shortcut' ? '仅登录快捷方式' : taskLabels[snapshot.task.state] || '状态未知' }}
      </span>
      <span role="status" :class="failed || error || snapshot?.issue ? 'boot-warning' : ''">{{ error || summary || '正在检查…' }}</span>
      <button class="btn-sm ghost" :disabled="busy" @click="load(true)">重新检查</button>
      <button v-if="snapshot" class="btn-sm ghost" :aria-expanded="details" @click="details = !details">{{ details ? '收起记录' : '恢复记录' }}</button>
      <button class="btn-sm ghost" :aria-expanded="guide" @click="guide = !guide">安装与修复</button>
    </div>
    <template v-if="snapshot">
      <p v-if="snapshot.watchdog_save_error" class="boot-warning" role="alert">守护设置或记录未能保存，请检查代理日志和磁盘权限。</p>
      <p v-if="snapshot.task.shortcut_conflict || snapshot.task.state === 'conflict'" class="boot-warning">其他安装目录占用了自启动项。请核对原任务归属，勿直接覆盖。</p>
      <p v-if="snapshot.policy === 'all-enabled' && snapshot.task.state === 'configured'">全部已配置站点随整机启动。手动停止在本次开机内有效，日常“自动重启”单独控制。</p>
      <div v-if="details">
        <p>运行方式　{{ snapshot.task.login || '未确认' }}　·　{{ snapshot.task.repeat ? '每 5 分钟检查代理' : '未确认重复触发' }}　·　{{ snapshot.task.running ? '任务运行中' : '任务未运行' }}　{{ snapshot.task.result }}</p>
        <p>任务归属　{{ snapshot.task.matches ? '当前安装根' : '未确认属于当前根' }}　·　策略　{{ snapshot.policy === 'all-enabled' ? '全启' : '沿用原策略' }}</p>
        <p v-if="snapshot.task.boot">系统启动　{{ stamp(snapshot.task.boot) }}<span v-if="snapshot.deadline">　·　本轮截止　{{ stamp(snapshot.deadline) }}</span></p>
        <p v-if="!rows.length">尚无本轮恢复记录。任务已配置不代表业务已经恢复。</p>
        <div v-for="row in rows" :key="row.site + ':' + row.service" class="boot-line boot-item">
          <strong>{{ row.site }} · {{ titles[row.service] }}</strong>
          <span :class="{ 'boot-warning': ['failed', 'timeout'].includes(row.phase) }">{{ phases[row.phase] }}</span>
          <span>{{ row.reason }}</span><span v-if="row.attempts">已尝试 {{ row.attempts }} 次</span>
          <span v-if="row.phase === 'waiting' && row.retry_at > 0">最早重试 {{ stamp(row.retry_at) }}</span>
          <span v-if="row.job">任务 #{{ row.job }}</span>
        </div>
      </div>
    </template>
    <div v-if="guide">
      <p>用日常启停账户在目标服务器的安装根运行，先核对程序、账户、目录和站点名单。只在归属一致且确认全部启用项可随开机启动后，将最后一条的 --dry-run 换为 --apply 并确认管理员提示。</p>
      <pre>.\deploy-dash-agent.exe boot-status --root .
.\deploy-dash-agent.exe install-boot-start --root . --boot-policy all-enabled --dry-run</pre>
      <p>安装根和程序使用本机盘。网络共享使用 UNC 路径和 --store-password，密码只在系统窗口输入。打开登录自启无法保证无人登录时恢复。回退策略使用 --boot-policy previous。</p>
    </div>
  </section>
</template>
