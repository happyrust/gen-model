<script setup lang="ts">
// 服务表的「版本」一格（旧的 renderServiceVersionCell）：在跑的版本、磁盘上装着的版本，和一个候选版本的对比结论。
// 候选按这个次序取第一个有的：对比本地包的结果、按路径对比的结果、已经暂存待推的包、另一台服务器上装着的版本。
// 格子里的标签都是「版本与升级」弹窗的入口（弹窗在 M4 做）。看着默认站点以外的站点时只写状态里报的运行版本，不画标签。
import { computed } from 'vue';
import { upgradeOffWhy } from '../../domain/servers.js';
import { describeCandidateComparison, normalizeServiceVersionCell } from '../../domain/status.js';
import AppIcon from '../../components/icons/AppIcon.vue';
import { useFleetStore } from '../../stores/fleetStore';
import { useStatusStore } from '../../stores/statusStore';
import { useUiStore } from '../../stores/uiStore';
import { useUpgradeStore } from '../../stores/upgradeStore';

// 代理答复里的一项：字段按接口约定取，这一层不逐个定类型
type Data = any;

const props = defineProps<{ s: Data }>();

const ui = useUiStore();
const fleet = useFleetStore();
const status = useStatusStore();
const upgrade = useUpgradeStore();

const v = computed(() => {
  const s = props.s, c = status.ctx;
  const name: string = s.name;
  const title: string = s.title || s.name;
  // 默认站点以外的站点（规范 042）：版本对比和升级不对它开放
  const plain = !!upgradeOffWhy(fleet.curSite);
  const vEntry: Data = plain ? null : upgrade.svcVersions[name];
  const localCmp: Data = plain ? null : upgrade.localComparisons[name];
  const pathCmp: Data = plain ? null : upgrade.svcCompareMap[name];
  const peerCtx = plain ? null : upgrade.peerCompare;

  const vm = normalizeServiceVersionCell(s, vEntry);
  const curInst: Data = vEntry && vEntry.installed ? vEntry.installed : null;
  const stagedArt: Data = vEntry && vEntry.staged ? vEntry.staged : null;
  const stagedDiff: Data = stagedArt ? vEntry.diff : null;
  const upOff = !!(c && c.down);
  const upOffTip = c && c.cs === 'token' ? '需要访问令牌' : '现在拿不到状态';

  let cmpMeta: Data = null;
  if (localCmp) {
    cmpMeta = describeCandidateComparison(name, vm, curInst, localCmp.artifact || null, null, localCmp.diff, { badgePrefix: '本地包', detailPrefix: '候选' });
  } else if (pathCmp) {
    cmpMeta = describeCandidateComparison(name, vm, curInst, pathCmp.artifact || null, null, pathCmp.diff, { badgePrefix: '路径', detailPrefix: '路径候选' });
  } else if (stagedArt || stagedDiff) {
    cmpMeta = describeCandidateComparison(name, vm, curInst, stagedArt, null, stagedDiff, { badgePrefix: '待推', detailPrefix: '已暂存' });
  } else if (peerCtx && peerCtx.base !== null && !peerCtx.loading && !peerCtx.err) {
    const peerEntry = peerCtx.services && peerCtx.services[name];
    const peerRun = peerCtx.runServices && peerCtx.runServices[name];
    if (peerEntry && peerEntry.installed) {
      const isTarget = peerCtx.role === 'target';
      const roleShort = isTarget ? '待升级服' : (peerCtx.role === 'ref' ? '本机' : '对比服');
      cmpMeta = describeCandidateComparison(name, vm, curInst, peerEntry.installed, peerRun, null, {
        badgePrefix: roleShort,
        detailPrefix: `${roleShort} ${peerCtx.host || ''}`.trim(),
        reverseDirection: isTarget,
        isPeer: true
      });
    }
  }

  // 格子里的标签。kind：upgrade 带升级图标的对比标签，badge 只有字的标签，first 首次部署的图标按钮
  const acts: Array<{ kind: 'upgrade' | 'badge' | 'first'; cls: string; text: string; label?: string; tip: string }> = [];
  if (cmpMeta) {
    const diffTip: string = upOff ? upOffTip : cmpMeta.summary;
    if (cmpMeta.needsUpgrade) acts.push({ kind: 'upgrade', cls: cmpMeta.cssCls, text: cmpMeta.badgeText, label: '版本与升级（' + title + '）：' + cmpMeta.transitionText, tip: diffTip });
    else acts.push({ kind: 'badge', cls: cmpMeta.cssCls, text: cmpMeta.badgeText, tip: diffTip });
  } else {
    if (vm.restartNeeded) acts.push({ kind: 'badge', cls: 'changed', text: '待重启', tip: upOff ? upOffTip : vm.restartTip });
    else if (vEntry && vEntry.backup && vEntry.backup.exists) acts.push({ kind: 'badge', cls: '', text: '可回滚', tip: upOff ? upOffTip : '有一份升级前的备份，可以回滚' });
    if (curInst && curInst.exists === false && !s.version) {
      const firstDeployTip = `首次部署推送（${title}）`;
      acts.push({ kind: 'first', cls: '', text: '', label: firstDeployTip, tip: upOff ? upOffTip : firstDeployTip });
    }
  }

  const fullTip = [vm.tip, cmpMeta && cmpMeta.extraTip ? cmpMeta.extraTip : ''].filter(Boolean).join('\n');
  let sub: { brief: string; seg: string; tone: string; text: string } | null = null;
  if (cmpMeta && cmpMeta.cmpLine) {
    sub = { brief: curInst && curInst.exists !== false && curInst.short_sha ? '#' + curInst.short_sha + ' · ' : '', seg: cmpMeta.cmpLine, tone: cmpMeta.cmpTone || '', text: '' };
  } else if (vm.sub) {
    sub = { brief: '', seg: '', tone: '', text: vm.sub };
  }
  return { name, main: vm.main as string, fullTip, acts, sub, upOff };
});

// 点标签：打开「版本与升级」弹窗（M4）。置灰的（拿不到状态时）点了不动
function openUpgrade(): void {
  if (v.value.upOff) return;
  ui.notYet('M4', '版本与升级');
}
</script>

<template>
  <div class="ver"><div class="ver-line"><span class="ver-main" :tabindex="v.fullTip ? '0' : undefined" :data-tip="v.fullTip || undefined">{{ v.main }}</span><template v-for="(a, i) in v.acts" :key="i"><button v-if="a.kind === 'upgrade'" type="button" class="ver-badge" :class="a.cls" :data-up="v.name" :aria-disabled="v.upOff ? 'true' : undefined" :aria-label="a.label" :data-tip="a.tip" @click="openUpgrade"><AppIcon name="upgrade" cls="sm" /><span>{{ a.text }}</span></button><button v-else-if="a.kind === 'badge'" type="button" class="ver-badge" :class="a.cls" :data-up="v.name" :aria-disabled="v.upOff ? 'true' : undefined" :data-tip="a.tip" @click="openUpgrade">{{ a.text }}</button><button v-else type="button" class="icon-btn sm ver-up-btn" :data-up="v.name" :aria-disabled="v.upOff ? 'true' : undefined" :aria-label="a.label" :data-tip="a.tip" @click="openUpgrade"><AppIcon name="upgrade" cls="sm" /></button></template></div><div v-if="v.sub && v.sub.seg" class="ver-sub">{{ v.sub.brief }}<span class="cmp-seg" :class="v.sub.tone">{{ v.sub.seg }}</span></div><div v-else-if="v.sub" class="ver-sub">{{ v.sub.text }}</div></div>
</template>
