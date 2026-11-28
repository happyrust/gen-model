<script setup lang="ts">
// 工程列表（旧的 collabListHtml）：顶部四张指标卡、组网教学向导、协同组卡片、可组网的工程表、右栏 broker 主机卡。
// 还没读到各台服务器时只有一句「正在读取」，一个带工程代号的站点都没有时只有教程和原因。
import { computed } from 'vue';
import { collabBrokerChoices, collabCodeKey, collabDefaultGroupId, collabEntryVisible, collabHost, collabMemberBlock } from '../../domain/collabPlan.js';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabBtn from './CollabBtn.vue';
import CollabGuideCard from './CollabGuideCard.vue';
import CollabKpi from './CollabKpi.vue';
import CollabPill from './CollabPill.vue';

type Loose = CollabData;
interface Btn { act: string; label: string; kind: string; off?: boolean; tip?: string }

const collab = useCollabStore();

const v = computed(() => {
  void collab.paint;
  const s = collab.s;
  if (s.fleet == null) return { mode: 'loading' as const };
  const projects = s.projects;
  if (!projects.length) {
    const skipped = (s.fleet || []).filter((x: Loose) => !collabEntryVisible([x])).length;
    const why = skipped ? '连着的服务器里，有 ' + skipped + ' 台面板服务没有异地协同能力（版本较旧），其余也没有读到带工程代号的站点。' : '没有读到带工程代号的站点。';
    return { mode: 'empty' as const, why };
  }
  // 协同组卡片，顺便数组和可组网的工程
  const groupCards: Loose[] = [];
  let groupCount = 0;
  let readyProjects = 0;
  projects.forEach((p: Loose) => {
    if (p.group && p.group.buckets.length) {
      groupCount += p.group.buckets.length;
      const b = p.group.buckets[0];
      const latest = b.latest || {};
      const members = latest.members || [];
      const bSrv = collabCodeKey(latest.broker && latest.broker.server);
      const chips = members.map((m: Loose) => ({
        name: m.location || m.site || '',
        dbs: (m.location_dbs || []).length ? ('库 ' + m.location_dbs.join(', ')) : '只收不发',
        onBroker: !!(bSrv && collabCodeKey(m.server) === bSrv)
      }));
      groupCards.push({
        key: p.key, gid: b.group_id, code: p.code, n: members.length, chips,
        pill: p.inconsistent ? { tone: 'warn', text: '组定义不一致' } : { tone: 'ok', text: '已建组' }
      });
    } else {
      const avail = (p.sites || []).filter((x: Loose) => !collabMemberBlock(x, collabDefaultGroupId(p.code))).length;
      if (avail >= 2) readyProjects += 1;
    }
  });
  // 右栏 broker 主机
  const choices = collabBrokerChoices(s.fleet || []);
  let runningBrokers = 0;
  let anyFw = '';
  const brokerRows = choices.map((c: Loose) => {
    const sv = c.server;
    const b = sv.broker || {};
    if (b.running) runningBrokers += 1;
    if (!anyFw && b.firewall && b.firewall.command) anyFw = String(b.firewall.command);
    const label = sv.name || collabHost(sv.origin) || '当前面板';
    const pill = b.running ? { tone: 'ok', text: '在跑 :' + (b.port || 1883) } : (c.selectable ? { tone: 'off', text: '已装 · 未启动' } : { tone: 'dis', text: c.reason || '不可用' });
    return { label, pill };
  });
  // 可组网的工程表
  const rows = projects.map((p: Loose) => {
    const names = p.sites.map((x: Loose) => x.serverName + ' / ' + (x.site || '默认站点')).join('、');
    let group = '还没有组';
    let acts: Btn[] = [{ act: 'open-wizard', label: '组网', kind: 'btn-sm' }];
    if (p.group && p.group.buckets.length) {
      const b = p.group.buckets[0];
      group = b.group_id + ' · ' + ((b.latest.members || []).length) + ' 个成员';
      if (p.inconsistent) group += ' · 组定义不一致';
      acts = [
        { act: 'open-status', label: '查看', kind: 'btn-sm' },
        { act: 'open-edit', label: '改分库', kind: 'btn-sm' },
        { act: 'open-add', label: '加成员', kind: 'btn-sm' }
      ];
    } else if (p.sites.length < 2) {
      group = '只有 ' + p.sites.length + ' 个站点，至少要 2 个';
      acts = [{ act: 'open-wizard', label: '组网', kind: 'btn-sm', off: true, tip: group }];
    } else {
      const readyN = p.sites.filter((x: Loose) => !collabMemberBlock(x, collabDefaultGroupId(p.code))).length;
      group = readyN >= 2 ? ('可以组网（' + readyN + ' 个站点可用）') : ('仅 ' + readyN + ' 个站点可勾');
      if (readyN < 2) acts = [{ act: 'open-wizard', label: '组网', kind: 'btn-sm', off: true, tip: group }];
    }
    return { key: p.key, code: p.code, n: String(p.sites.length), names, group, acts };
  });
  const kpis = [
    { tone: groupCount ? 'ok' : '', label: '协同组', value: String(groupCount), unit: '个', foot: groupCount ? '点击查看进入组状态与拓扑实况' : '还没有建立协同组' },
    { tone: '', label: '可组网工程', value: String(readyProjects), unit: '个', foot: '同代号至少 2 个站点可用' },
    { tone: runningBrokers ? 'ok' : '', label: 'broker 主机', value: String(runningBrokers), unit: '台在跑', foot: choices.length + ' 台服务器支持 broker.v1' },
    { tone: '', label: '工程总数', value: String(projects.length), unit: '个', foot: '按工程代号自动归并' }
  ];
  return { mode: 'list' as const, kpis, groupCards, brokerRows, fw: anyFw, rows };
});
</script>

<template>
  <p v-if="v.mode === 'loading'" class="empty-cell">正在读取各台服务器上的同工程站点…</p>
  <div v-else-if="v.mode === 'empty'" class="ct-page">
    <CollabGuideCard />
    <p class="empty-cell">{{ v.why }}</p>
  </div>
  <div v-else class="ct-page">
    <div class="ct-kpis">
      <CollabKpi v-for="k in v.kpis" :key="k.label" :tone="k.tone" :label="k.label" :value="k.value" :unit="k.unit" :foot="k.foot" />
    </div>
    <CollabGuideCard />
    <div class="ct-main">
      <div class="collab-stack">
        <section v-if="v.groupCards.length" class="ct-card">
          <div class="ct-card-head"><h3 class="ct-card-title">协同组</h3></div>
          <div class="ct-group-list">
            <div v-for="g in v.groupCards" :key="g.key" class="ct-group-card" :data-collab-project="g.key">
              <div class="ct-group-head"><span class="ct-gid">{{ g.gid }}</span><span class="tag-pill">工程 {{ g.code }}</span><span class="tag-pill">{{ g.n }} 个成员</span><CollabPill :tone="g.pill.tone" :text="g.pill.text" /><div class="collab-acts"><CollabBtn act="open-status" label="查看" kind="primary btn-sm" /><CollabBtn act="open-edit" label="改分库 / 地址" kind="btn-sm" tip="修改已有成员的自有分库号或连接地址" /><CollabBtn act="open-add" label="加成员" kind="btn-sm" /></div></div>
              <div class="ct-chip-row"><span v-for="(c, i) in g.chips" :key="i" class="ct-member-chip"><b>{{ c.name }}</b> · {{ c.dbs }}{{ c.onBroker ? ' · broker 在这台' : '' }}</span></div>
            </div>
          </div>
        </section>
        <section class="ct-card">
          <div class="ct-card-head"><h3 class="ct-card-title">可组网的工程</h3></div>
          <div class="table-scroll">
            <table class="data-table">
              <thead><tr><th>工程代号</th><th>站点</th><th>组</th><th>操作</th></tr></thead>
              <tbody>
                <tr v-for="r in v.rows" :key="r.key" :data-collab-project="r.key"><td class="cell-mono">{{ r.code }}</td><td>{{ r.n }}<div class="card-note">{{ r.names }}</div></td><td>{{ r.group }}</td><td class="collab-acts"><CollabBtn v-for="b in r.acts" :key="b.act" :act="b.act" :label="b.label" :kind="b.kind" :off="b.off" :tip="b.tip" /></td></tr>
              </tbody>
            </table>
          </div>
        </section>
      </div>
      <div class="ct-side">
        <section class="ct-card">
          <div class="ct-card-head"><h3 class="ct-card-title">broker 主机</h3></div>
          <template v-if="v.brokerRows.length">
            <div v-for="(b, i) in v.brokerRows" :key="i" class="ct-define-row"><span>{{ b.label }}</span><span><CollabPill :tone="b.pill.tone" :text="b.pill.text" /></span></div>
          </template>
          <p v-else class="card-note ct-foot-note">还没有读到支持 broker.v1 的服务器。</p>
          <div v-if="v.fw" class="ct-pad"><label class="collab-fw">放行入站端口命令<textarea readonly rows="2" v-text="v.fw"></textarea></label><CollabBtn act="copy-fw" label="复制命令" kind="btn-sm" /></div>
        </section>
        <section class="ct-card">
          <div class="ct-card-head"><h3 class="ct-card-title">怎么同步</h3></div>
          <p class="card-note ct-foot-note">每个成员勾选自己的自有库（可写），其余成员自动订阅并在收到通知后直接拉取 CBA 增量包落盘。</p>
        </section>
      </div>
    </div>
  </div>
</template>
