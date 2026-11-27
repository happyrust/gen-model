// 组状态里读状态的几个「改签名」函数：旧实现直接读顶层的 collabDoctor、collabSnap、collabLiveState、collabFleet，
// 这里改成从参数传进来，函数体照旧。组状态页（CollabStatus.vue）重画时调。
import { collabDeadCount, collabHost, collabLinkUp, collabRelayWord, collabServerNameOf } from '../../domain/collabPlan.js';
import { fmtDur, parseTs } from '../../domain/core.js';
import type { CollabData } from '../../stores/collabStore';

type Loose = CollabData;

// 旧的 collabPreviewWord(entry)：成员行最右边「预检」一栏。刚问过这一台的预检就报预检结果，否则看死信和中继
export function collabPreviewWord(collabDoctor: Loose, entry: Loose): { cls: string; text: string } {
  if (collabDoctor && collabDoctor.key === entry.key && !collabDoctor.loading) {
    if (collabDoctor.error) return { cls: 'bad', text: '预检失败' };
    const checks = collabDoctor.checks || [];
    const fail = checks.filter((c: Loose) => c.status === 'fail').length;
    const warn = checks.filter((c: Loose) => c.status === 'warn').length;
    if (!fail && !warn) return { cls: 'ok', text: checks.length + ' 项通过' };
    const bits = [];
    if (fail) bits.push(fail + ' 项失败');
    if (warn) bits.push(warn + ' 项提醒');
    return { cls: fail ? 'bad' : 'warn', text: bits.join(' · ') };
  }
  const deadN = collabDeadCount(entry);
  if (deadN) return { cls: 'bad', text: '死信 ' + deadN };
  const relay = collabRelayWord(entry.snap && entry.snap.status);
  if (relay.cls === 'ok') return { cls: 'ok', text: '在跑' };
  return { cls: relay.cls, text: relay.text };
}

// 旧的 collabBrokerFace(open, entries)：拓扑里 broker 卡片上的两行字和颜色
export function collabBrokerFace({ collabSnap, collabFleet }: { collabSnap: Loose; collabFleet: Loose }, open: Loose, entries: Loose[]): { a: string; b: string; state: string } {
  const latest = open.bucket.latest || {};
  const b = latest.broker || {};
  const st = collabSnap && collabSnap.broker;
  const port = b.port || (st && st.port) || 1883;
  const host = b.host || collabHost(b.server) || '';
  const running = !!(st && st.running);
  let links = 0;
  for (let i = 0; i < entries.length; i++) if (collabLinkUp(entries[i].snap)) links += 1;
  const bits = [];
  if (st && st.version) bits.push(String(st.version));
  bits.push(st ? (running ? '在跑' : '没在跑') : '状态未知');
  bits.push(links + ' 个连接');
  let up = '';
  if (st && st.started_at && running) {
    const t = parseTs(st.started_at);
    if (!isNaN(t)) up = '已运行 ' + fmtDur(Date.now() - t);
  }
  return {
    a: bits.join(' · '),
    b: [collabServerNameOf(collabFleet, b.server), host ? (host + ':' + port) : '', up].filter(Boolean).join(' · '),
    state: st ? (running ? 'ok' : 'bad') : 'idle'
  };
}

// 旧的 collabTopoFaces(entries)：拓扑里每个成员卡片上的字、颜色和实况
export function collabTopoFaces({ collabLiveState, collabFleet }: { collabLiveState: Loose; collabFleet: Loose }, entries: Loose[]): Record<string, Loose> {
  const faces: Record<string, Loose> = {};
  const nodeLive = (collabLiveState && collabLiveState.nodeLive) || {};
  for (let i = 0; i < entries.length; i++) {
    const entry = entries[i];
    const m = entry.member;
    const where = (entry.site && entry.site.serverName) || collabServerNameOf(collabFleet, m.server) || '';
    const relay = collabRelayWord(entry.snap && entry.snap.status);
    const deadN = collabDeadCount(entry);
    const dbs = (m.location_dbs || []).join(' ');
    const live = nodeLive[m.location] || {};
    let state = 'idle';
    if (deadN || relay.cls === 'bad' || live.state === 'failed') state = 'bad';
    else if (relay.cls === 'ok') state = 'ok';
    else if (relay.cls === 'warn' || relay.cls === 'off') state = 'warn';
    faces[m.location] = {
      name: (where ? where + ' · ' : '') + (m.site || ''),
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
