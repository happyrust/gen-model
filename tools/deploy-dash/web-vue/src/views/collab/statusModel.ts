// 组状态里读状态的几个「改签名」函数：旧实现直接读顶层的 collabDoctor、collabSnap、collabLiveState、collabFleet，
// 这里改成从参数传进来，函数体照旧。组状态页（CollabStatus.vue）重画时调。
import { collabDeadCount, collabHost, collabLinkUp, collabRelayWord, collabServerNameOf } from '../../domain/collabPlan.js';
import { fmtDur, parseTs } from '../../domain/core.js';
import type { CollabData } from '../../stores/collabStore';

type Loose = CollabData;

// 未预检、检查中和没有检查项都不能作为通过的证据。
export function collabPreviewWord(doc: Loose, entry: Loose): { cls: string; text: string } {
  if (doc?.key !== entry.key) return { cls: 'off', text: '未预检' };
  if (doc.loading) return { cls: 'off', text: '预检中' };
  if (doc.error) return { cls: 'bad', text: '预检失败' };
  const checks = doc.checks || [];
  if (!checks.length) return { cls: 'off', text: '无检查项' };
  const fail = checks.filter((c: Loose) => c.status === 'fail').length;
  const warn = checks.filter((c: Loose) => c.status !== 'ok' && c.status !== 'fail').length;
  if (!fail && !warn) return { cls: 'ok', text: checks.length + ' 项通过' };
  const bits = [fail && fail + ' 项失败', warn && warn + ' 项提醒'];
  return { cls: fail ? 'bad' : 'warn', text: bits.filter(Boolean).join(' · ') };
}

export function brokerPresentation(group: Loose, st: Loose, links: number) {
  const b = group?.broker;
  const account = st?.accounts?.find((x: Loose) => x.group_id === group?.group_id && x.username === b?.username);
  const managed = !!account && b?.port === st.port && !st.port_owner;
  if (!managed) {
    const reason = st?.port_owner ? '端口由其他进程占用' : st && !account ? '未找到托管账号' :
      st?.port && st.port !== b?.port ? '托管中继端口不同' : '未读到托管状态';
    return { managed, tone: '', text: links ? '独立连接' : '待确认', detail: reason + (links ? '，成员已连接' : '') };
  }
  if (st.running) return { managed, tone: 'ok', text: '在跑', detail: st.version || '已确认托管进程' };
  if (st.desired === 'running' || st.last_error) return { managed, tone: 'bad', text: '启动异常', detail: '请检查中继服务' };
  return { managed, tone: 'off', text: '已停止', detail: '托管中继已停止' };
}

// 旧的 collabBrokerFace(open, entries)：拓扑里 broker 卡片上的两行字和颜色
export function collabBrokerFace({ collabSnap, collabFleet }: { collabSnap: Loose; collabFleet: Loose }, open: Loose, entries: Loose[]): { a: string; b: string; state: string } {
  const latest = open.bucket.latest || {};
  const b = latest.broker || {};
  const st = collabSnap && collabSnap.broker;
  const port = b.port || (st && st.port) || 1883;
  const host = b.host || collabHost(b.server) || '';

  let links = 0;
  for (let i = 0; i < entries.length; i++) if (collabLinkUp(entries[i].snap)) links += 1;
  const face = brokerPresentation(latest, st, links);
  const bits = [face.text, face.detail];
  if (entries.every(e => e.snap.status)) bits.push(links + ' 个连接');
  let up = '';
  if (face.managed && st?.started_at && st.running) {
    const t = parseTs(st.started_at);
    if (!isNaN(t)) up = '已运行 ' + fmtDur(Date.now() - t);
  }
  return {
    a: bits.join(' · '),
    b: [collabServerNameOf(collabFleet, b.server), host ? (host + ':' + port) : '', up].filter(Boolean).join(' · '),
    state: face.managed ? st.running ? 'ok' : 'bad' : 'idle'
  };
}

// 旧的 collabTopoFaces(entries)：拓扑里每个成员卡片上的字、颜色和实况
export function collabTopoFaces({ collabLiveState, collabFleet }: { collabLiveState: Loose; collabFleet: Loose }, entries: Loose[]): Record<string, Loose> {
  const faces: Record<string, Loose> = Object.create(null);
  const nodeLive = (collabLiveState && collabLiveState.nodeLive) || {};
  for (let i = 0; i < entries.length; i++) {
    const entry = entries[i];
    const m = entry.member;
    const where = (entry.site && entry.site.serverName) || collabServerNameOf(collabFleet, m.server) || '';
    const relay = entry.site ? collabRelayWord(entry.snap.status) : { cls: 'warn', text: '未找到站点' };
    const deadN = collabDeadCount(entry);
    const dbs = (m.location_dbs || []).join(' ');
    const live = nodeLive[m.location] || {};
    let state = 'idle';
    if (deadN || relay.cls === 'bad' || live.state === 'failed') state = 'bad';
    else if (relay.cls === 'ok') state = collabLinkUp(entry.snap) ? 'ok' : 'warn';
    else if (relay.cls === 'warn' || relay.cls === 'off') state = 'warn';
    faces[m.location] = {
      name: (where && where !== m.site ? where + ' · ' : '') + (m.site || ''),
      loc: m.location || '',
      dbs: dbs || '只收不发',
      meta: relay.text + (deadN ? (' · 死信 ' + deadN) : ''),
      state: state,
      liveText: live.text || '',
      liveState: live.state || 'idle',
      percent: live.percent != null ? live.percent : null,
      flash: !!live.flash,
      taskId: live.taskId || ''
    };
  }
  return faces;
}
