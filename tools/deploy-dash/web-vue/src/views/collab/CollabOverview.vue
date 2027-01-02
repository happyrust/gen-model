<script setup lang="ts">
// 总览沿用最近一次站点探测结果，查看组状态后才启动高频轮询。
import { computed } from 'vue';
import { collabBrokerChoices, collabCodeKey, collabDefaultGroupId, collabEntryVisible, collabHost, collabLinkUp, collabMemberBlock, collabSameMember } from '../../domain/collabPlan.js';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabBtn from './CollabBtn.vue';
import CollabGuideCard from './CollabGuideCard.vue';
import CollabKpi from './CollabKpi.vue';
import CollabPill from './CollabPill.vue';

type Loose = CollabData;
const collab = useCollabStore();
const v = computed(() => {
  void collab.paint;
  const { fleet, projects } = collab.s;
  if (!fleet) return null;
  const skipped = fleet.filter(s => !collabEntryVisible([s])).map(s =>
    (s.name || collabHost(s.origin) || '当前面板') + (s.error ? ' 连接失败' : ' 不支持异地协同'));
  const groups: Loose[] = [];
  const rows = projects.map(p => {
    const sites = p.sites as Loose[];
    const names = sites.map(x => x.serverName + ' / ' + (x.site || '默认站点')).join('、');
    const project = { key: p.key, code: p.code, n: sites.length, names };
    const buckets = p.group?.buckets;
    if (!buckets?.length) {
      const ready = sites.filter(x => !collabMemberBlock(x, collabDefaultGroupId(p.code))).length;
      const group = sites.length < 2 ? '只有 ' + sites.length + ' 个站点，至少要 2 个'
        : ready < 2 ? '仅 ' + ready + ' 个站点可用，至少要 2 个' : '可以组网（' + ready + ' 个站点可用）';
      return { ...project, group, ready: ready >= 2, grouped: false };
    }

    const latest = buckets[0].latest;
    const broker = collabCodeKey(latest.broker?.server);
    const members = latest.members || [];
    const issue = collab.groupIssue(p);
    let up = 0, known = 0, dead = 0;
    const chips = members.map((m: Loose) => {
      const site = sites.find(x => collabSameMember(x, m));
      if (site?.status?.configured != null) known++;
      if (collabLinkUp(site)) up++;
      dead += Number(site?.status?.inbox?.dead) || 0;
      return {
        name: m.location || m.site, dbs: m.location_dbs?.length ? '库 ' + m.location_dbs.join(', ') : '只收不发',
        broker: broker && collabCodeKey(m.server) === broker
      };
    });
    const n = members.length;
    const pill = p.inconsistent ? { tone: 'warn', text: '组定义不一致' }
      : dead ? { tone: 'bad', text: dead + ' 条死信' }
      : known < n || !n ? { tone: 'warn', text: '状态不完整' }
      : { tone: up === n ? 'ok' : 'warn', text: up + ' / ' + n + ' 连通' };
    const gid = buckets[0].group_id;
    groups.push({ key: p.key, code: p.code, gid, chips, pill, issue });
    return { ...project, group: buckets.length > 1 ? buckets.length + ' 个组标识，请核对' : gid + ' · ' + n + ' 个成员', grouped: true, ready: false };
  });
  const brokers = collabBrokerChoices(fleet);
  const kpis = [
    { label: '协同组', value: projects.reduce((sum, p) => sum + (p.group?.buckets.length || 0), 0), unit: '个', foot: '查看成员与拓扑实况' },
    { label: '可组网工程', value: rows.filter(x => x.ready).length, unit: '个', foot: '至少 2 个同工程站点可用' },
    { label: 'broker 主机', value: brokers.filter(b => b.server.broker?.running).length, unit: '台在跑', foot: brokers.length + ' 台支持中继服务' },
    { label: '工程总数', value: projects.length, unit: '个', foot: '按工程代号归并' }
  ];
  return { rows, groups, brokers, skipped, kpis, fw: collab.firewallText() };
});
</script>

<template>
  <p v-if="!v" class="empty-cell" role="status">正在读取各台服务器上的同工程站点…</p>
  <div v-else class="ct-page">
    <p v-if="v.skipped.length" class="collab-banner collab-banner-warn" role="status">{{ v.skipped.join('、') }}。请检查连接和服务版本后刷新。</p>
    <div v-if="v.rows.length" class="ct-kpis">
      <CollabKpi v-for="k in v.kpis" :key="k.label" v-bind="k" />
    </div>
    <CollabGuideCard />
    <p v-if="!v.rows.length" class="empty-cell">没有读到带工程代号的站点。请连接站点并检查工程代号。</p>
    <div v-else class="ct-main">
      <div class="collab-stack">
        <section v-if="v.groups.length" class="ct-card">
          <div class="ct-card-head"><h3 class="ct-card-title">协同组</h3><span class="card-note">每分钟刷新</span></div>
          <div v-for="g in v.groups" :key="g.key" class="ct-group-card" :data-collab-project="g.key">
            <div class="ct-group-head">
              <h4 class="ct-gid">{{ g.gid }}</h4><span class="card-note">工程 {{ g.code }}</span>
              <CollabPill v-bind="g.pill" />
              <div class="collab-acts">
                <CollabBtn act="open-status" label="查看" kind="primary btn-sm" />
                <CollabBtn act="open-edit" label="改分库 / 地址" kind="btn-sm" :off="!!g.issue" />
                <CollabBtn act="open-add" label="加成员" kind="btn-sm" :off="!!g.issue" />
              </div>
            </div>
            <p v-if="g.issue" class="field-msg err">{{ g.issue }}</p>
            <div v-for="c in g.chips" :key="c.name" class="ct-member-chip">
              <b>{{ c.name }}</b><span>{{ c.dbs }}</span><span v-if="c.broker" class="tag-pill">中继主机</span>
            </div>
          </div>
        </section>
        <section class="ct-card">
          <div class="ct-card-head"><h3 class="ct-card-title">工程与站点</h3><CollabBtn act="guide-import" label="连接 / 导入站点…" kind="btn-sm" /></div>
          <div class="table-scroll ct-project-table">
            <table class="data-table">
              <thead><tr><th>工程代号</th><th>站点</th><th>组网状态</th><th>操作</th></tr></thead>
              <tbody>
                <tr v-for="r in v.rows" :key="r.key" :data-collab-project="r.key">
                  <td class="cell-mono">{{ r.code }}</td><td>{{ r.n }}<div class="card-note">{{ r.names }}</div></td>
                  <td>{{ r.group }}</td>
                  <td>
                    <CollabBtn v-if="r.grouped" act="open-status" label="查看" kind="btn-sm" />
                    <CollabBtn v-else act="open-wizard" label="组网" :kind="r.ready ? 'primary btn-sm' : 'btn-sm'" :off="!r.ready" :tip="r.group" />
                  </td>
                </tr>
              </tbody>
            </table>
          </div>
        </section>
      </div>
      <div class="ct-side">
        <section class="ct-card">
          <div class="ct-card-head"><h3 class="ct-card-title">broker 主机</h3></div>
          <div v-for="b in v.brokers" :key="b.server.origin" class="ct-define-row">
            <span>{{ b.name }}</span><CollabPill v-bind="b.pill" />
          </div>
          <p v-if="!v.brokers.length" class="card-note ct-foot-note">未读到支持中继服务的服务器。</p>
          <div v-if="v.fw" class="ct-pad"><label class="collab-fw">放行入站端口命令<textarea readonly rows="2" v-text="v.fw"></textarea></label><CollabBtn act="copy-fw" label="复制命令" kind="btn-sm" /></div>
        </section>
        <section class="ct-card">
          <div class="ct-card-head"><h3 class="ct-card-title">怎么同步</h3></div>
          <p class="card-note ct-pad">每个自有库只由一个站点写入。中继通知其他成员拉取增量包，外库副本默认只读。</p>
        </section>
      </div>
    </div>
  </div>
</template>
