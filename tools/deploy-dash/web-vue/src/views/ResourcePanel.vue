<script setup lang="ts">
import { computed, ref } from 'vue';
import { fields, display, gib, type Key, type ResourceForm } from '../domain/resources';

const props = defineProps<{ form: ResourceForm; disabled: boolean }>();
defineEmits<{ refresh: [] }>();
const form = computed(() => props.form);
const advice = computed(() => props.form.advice);
const advanced = ref(false);
const rows = computed(() => fields.filter((f, i) => (advanced.value || i < 3) &&
  (f.key !== 'database_memory_limit_mb' || advice.value?.managed_database)));
function setValue(key: Key, value: number | boolean | undefined) {
  form.value.manual.add(key);
  form.value.values[key] = value;
}
function adopt(key?: Key) {
  for (const f of fields) {
    const value = advice.value?.recommended[f.key];
    if ((!key || key === f.key) && value != null) {
      form.value.manual.delete(f.key);
      form.value.values[f.key] = value;
    }
  }
}
function numberInput(e: Event) {
  return (e.target as HTMLInputElement).valueAsNumber;
}
const notice = computed(() => {
  const a = advice.value;
  if (!a) return '';
  const values = form.value.values;
  const total = Number(values.backend_memory_budget_mb) + (a.managed_database ? Number(values.database_memory_limit_mb) : 0);
  const remaining = Math.min(a.available_mb ?? Infinity, a.share_mb ?? Infinity);
  const messages: string[] = [];
  if (a.total_mb == null) messages.push('采样不可用，显示保守建议。');
  if (a.reduced) messages.push('可提交内存偏低，已调低建议档位。');
  if (a.managed_database && a.cache_overrides) messages.push('将保留手工设置的 RocksDB 缓存，请核对是否能装入上限。');
  if (a.managed_database && Number(values.database_memory_limit_mb) > 0 && Number(values.database_memory_limit_mb) < 1024)
    messages.push('数据库上限低于最低建议档 1024 MiB，初始化时可能退出。');
  if (a.managed_database && values.database_memory_limit_mb === 0) messages.push('数据库未封顶，可能耗尽主机内存。');
  if (total > remaining) messages.push('预算超出可分配内存 ' + (total - remaining) + ' MiB，建议减少并发或错峰部署。');
  if (fields.some(f => f.key !== 'memory_enforce' && Number(values[f.key]) > Number(a.recommended[f.key]))) messages.push('部分设置高于推荐值。');
  return messages.join(' ');
});
</script>

<template>
  <section v-if="advice" class="resource-panel" aria-label="资源配置">
    <header><strong>资源配置</strong><span>{{ advice.cores ?? '未知' }} 个逻辑核心 · 物理内存 {{ gib(advice.total_mb) }} · 可提交 {{ gib(advice.commit_free_mb) }}</span><slot /></header>
    <fieldset :disabled="disabled || form.loading">
      <div class="resource-actions">
        <label>预计同时运行 <input type="number" min="1" step="1" :value="form.count" @change="form.count = numberInput($event); $emit('refresh')"> 站</label>
        <span>已登记 {{ advice.registered_sites }} 站</span>
        <button type="button" class="btn-sm ghost" @click="$emit('refresh')">重新检测主机</button>
        <button type="button" class="btn-sm" @click="adopt()">全部采用推荐</button>
      </div>
      <p>系统预留 25%（最低 2 GiB），按 {{ advice.simultaneous_sites }} 站分配。本站约 {{ gib(advice.share_mb) }}，{{ advice.core_share }} 个核心。</p>
      <p v-if="advice.total_mb != null">按可提交余量及本站已用内存，当前可用约 {{ gib(advice.available_mb) }}。新建议不会改动手填值。</p>
      <p v-if="!advice.managed_database">数据库由外部管理，只调整本机模型后端。</p>
      <p v-if="advice.legacy_model">旧版串行模式下模型生成并发固定为 1。</p>
      <div v-for="f of rows" :key="f.key" class="resource-row">
        <label><span>{{ f.title }}</span>
          <input v-if="f.key === 'memory_enforce'" type="checkbox" :checked="!!form.values[f.key]" @change="setValue(f.key, ($event.target as HTMLInputElement).checked)">
          <input v-else type="number" step="1" :min="f.min" :max="f.max" :value="form.values[f.key]" :data-resource="f.key"
            :disabled="advice.legacy_model && f.key === 'model_root_inflight_max'" placeholder="自动"
            @input="setValue(f.key, numberInput($event))">
          <span>{{ f.unit }}</span>
        </label>
        <span v-if="!form.fresh">当前 {{ display(form.current[f.key]) }}</span>
        <button type="button" class="btn-sm ghost" :aria-label="'恢复' + f.title + '推荐值'" @click="adopt(f.key)">采用推荐 {{ display(advice.recommended[f.key]) }}</button>
        <small>{{ f.hint }}</small>
      </div>
      <button type="button" class="btn-sm ghost" :aria-expanded="advanced" @click="advanced = !advanced">{{ advanced ? '收起高级设置' : '高级设置 · 自动降载与并发' }}</button>
      <p v-if="notice" class="field-msg warn" role="status">{{ notice }} 仍可继续。</p>
      <p v-if="form.error || form.loading" class="field-msg" role="status">{{ form.loading ? '正在检测…' : form.error }}</p>
    </fieldset>
  </section>
</template>
