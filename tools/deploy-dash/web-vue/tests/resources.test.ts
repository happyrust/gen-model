import { describe, expect, it } from 'vitest';
import { mount } from '@vue/test-utils';
import { resourceForm, onlyMemoryFailure } from '../src/domain/resources';
import ResourcePanel from '../src/views/ResourcePanel.vue';

const defaults = {
  database_memory_limit_mb: 1536, backend_memory_budget_mb: 3072, memory_enforce: true,
  model_root_inflight_max: 2, geometry_workers: 2, data_batch_workers: 1, model_read_connections: 2
};
const config = {
  resources: { ...defaults, geometry_workers: 6, memory_enforce: false },
  resource_advice: { total_mb: 8192, commit_free_mb: 3072, available_mb: 3072, cores: 4,
    simultaneous_sites: 1, registered_sites: 1, managed_database: true, core_share: 4,
    share_mb: 6144, recommended: defaults }
};
describe('资源配置', () => {
  it('新站预填，老站不自动修改。修改一个字段只发这一项', async () => {
    const f = resourceForm();
    f.reset(config, true);
    expect(f.state.values).toEqual(defaults);
    f.reset(config);
    expect(f.state.values).toEqual(config.resources);
    const body = {};
    expect(f.append(body)).toBe('');
    expect(body).toEqual({});
    const wrapper = mount(ResourcePanel, { props: {form:f.state,disabled:false} });
    expect(wrapper.text()).toContain('1536 MiB');
    await wrapper.get('[data-resource="model_root_inflight_max"]').setValue('4');
    expect(f.append(body)).toBe('');
    expect(body).toEqual({resources:{model_root_inflight_max:4}});
    await wrapper.get('[aria-label="恢复模型生成并发上限推荐值"]').trigger('click');
    expect(f.state.values.model_root_inflight_max).toBe(2);
    await wrapper.get('button[aria-expanded]').trigger('click');
    await wrapper.get('input[type="checkbox"]').setValue(true);
    expect(f.append(body)).toBe('');
    expect(body).toEqual({resources:{memory_enforce:true}});
    await wrapper.get('[data-resource="geometry_workers"]').setValue('0');
    expect(f.append({})).toContain('几何计算并发');
    wrapper.unmount();
  });
  it('重新采样保留手工输入，过期响应不能污染切换后的站点', async () => {
    const f = resourceForm();
    f.reset(config,true);
    f.state.values.geometry_workers = 5;
    await f.refresh(async () => ({resource_advice:{...config.resource_advice,recommended:{...defaults,model_root_inflight_max:1}}}));
    expect(f.state.values.geometry_workers).toBe(5);
    expect(f.state.values.model_root_inflight_max).toBe(1);
    const pending = f.refresh(async () => config);
    f.reset();
    await pending;
    expect(f.state.advice).toBeNull();
    expect(f.state.values).toEqual({});
  });
  it('手填恰好等于旧建议值时重新检测也保留，恢复推荐后重新跟随', async () => {
    const f = resourceForm();
    f.reset(config, true);
    const wrapper = mount(ResourcePanel, { props: {form:f.state, disabled:false} });
    const input = wrapper.get('[data-resource="backend_memory_budget_mb"]');
    await input.setValue('2048');
    await input.setValue('3072');
    await f.refresh(async () => ({resource_advice:{...config.resource_advice, recommended:{...defaults, backend_memory_budget_mb:4096}}}));
    expect(f.state.values.backend_memory_budget_mb).toBe(3072);
    await wrapper.get('[aria-label="恢复模型后端预算推荐值"]').trigger('click');
    expect(f.state.values.backend_memory_budget_mb).toBe(4096);
    await f.refresh(async () => config);
    expect(f.state.values.backend_memory_budget_mb).toBe(3072);
    f.state.count = 0;
    expect(f.append({})).toContain('正整数');
    wrapper.unmount();
  });
  it('远程数据库不提交本地上限，零连接保留，故障混合时不放行', () => {
    const f = resourceForm();
    f.reset({...config,resource_advice:{...config.resource_advice,managed_database:false}},true);
    f.state.values.model_read_connections = 0;
    const body = {};
    expect(f.append(body)).toBe('');
    expect(body).not.toHaveProperty('resources.database_memory_limit_mb');
    expect(body).toHaveProperty('resources.model_read_connections',0);
    const problems = [{field:'guard.min_commit_free_gb'}];
    const failed = {job:{exit_code:4,result:{doctor:{problems}}}};
    expect(onlyMemoryFailure(failed)).toBe(true);
    problems.push({field:'project.name'});
    expect(onlyMemoryFailure(failed)).toBe(false);
  });
});
