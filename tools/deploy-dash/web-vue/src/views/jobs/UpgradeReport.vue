<script setup lang="ts">
// 升级任务的结果（旧的 upgradeReportHtml）：一句结论（成功、无需变更、已自动换回旧版、失败），下面是各项明细，没有值的那一项不列。
import { computed } from 'vue';
import { fmtSpan } from '../../domain/core.js';
import AppIcon from '../../components/icons/AppIcon.vue';

// 代理答复里的一项：字段按接口约定取，这一层不逐个定类型
type Data = any;

const props = defineProps<{ upgrade: Data }>();

const v = computed(() => {
  const u = props.upgrade;
  const out: string = u.outcome || 'unknown';
  const meta = out === 'ok' ? { cls: 'ok', icon: 'check', label: '升级成功' }
    : out === 'nothing_to_do' ? { cls: 'ok', icon: 'check', label: '无需变更' }
    : out === 'rolled_back' ? { cls: 'warn', icon: 'alert', label: '已自动换回旧版' }
    : { cls: 'bad', icon: 'x', label: '升级失败' };
  const files = u.files || {};
  const fromStr = u.from ? `${u.from.version || u.from.name || '—'} (${u.from.channel || '—'})` : '—';
  const toStr = u.to ? `${u.to.version || u.to.name || '—'} (${u.to.channel || '—'})` : '—';
  const kv = ([
    ['应用编号', u.id],
    ['会话', u.session],
    ['密钥指纹', u.key_id],
    ['原版本', fromStr],
    ['目标版本', toStr],
    ['文件变更', `新增 ${files.added || 0} · 替换 ${files.replaced || 0} · 删除 ${files.deleted || 0}`],
    ['停服耗时', u.stopped_services ? (u.downtime_ms != null ? fmtSpan(u.downtime_ms) : '已停服') : '未停服'],
    ['失败步骤', u.failed_step],
    ['回滚结果', u.rollback ? `${u.rollback.ok ? '成功' : '失败'} · ${u.rollback.message || ''}` : ''],
    ['保留本地修改', (u.kept_modified || []).length ? u.kept_modified.join(', ') : ''],
    ['冲突文件', (u.conflicts || []).length ? u.conflicts.join(', ') : '']
  ] as Array<[string, unknown]>).filter((x) => x[1]);
  return { meta, head: meta.label + (u.message ? '：' + u.message : ''), kv };
});
</script>

<template>
  <div class="doc"><div class="doc-head" :class="v.meta.cls"><AppIcon :name="v.meta.icon" />{{ v.head }}</div><div v-if="v.kv.length" class="doc-item"><div class="doc-kv"><template v-for="(x, k) in v.kv" :key="k"><span class="k">{{ x[0] }}</span><span>{{ x[1] }}</span></template></div></div></div>
</template>
