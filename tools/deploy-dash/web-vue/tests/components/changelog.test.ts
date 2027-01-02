import { mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { defineComponent, h, nextTick } from 'vue';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import FooterBar from '../../src/components/layout/FooterBar.vue';
import TopHeader from '../../src/components/layout/TopHeader.vue';
import ChangelogModal from '../../src/modals/ChangelogModal.vue';
import { CHANGELOG_RELEASES, extractLiveBadges, filterChangelogReleases } from '../../src/stores/changelogModel';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';

describe('全栈更新日志汇总弹窗 (ChangelogModal)', () => {
  beforeEach(() => {
    localStorage.clear();
  });
  afterEach(() => {
    document.body.replaceChildren();
  });

  it('extractLiveBadges 能从站点状态提取实时版本号并判断是否对齐最新基线', () => {
    const disconnected = extractLiveBadges(null);
    expect(disconnected.every((b) => b.current === '—' && !b.upToDate)).toBe(true);

    const live = extractLiveBadges({
      schema: 1,
      agent_version: '1.0.0',
      stack: { version: '1.0.0', root: '/opt/plant-stack' },
      services: [
        { name: 'backend', state: 'ok', version: '1.0.0+gabcdef123456' },
        { name: 'frontend', state: 'ok', version: 'plant3d-web 0.6.1（nginx）' },
        { name: 'rs_server', enabled: false, state: 'disabled', version: '' }
      ]
    });
    expect(live.every((b) => b.latest.length > 0)).toBe(true);
    const byComp = Object.fromEntries(live.map((b) => [b.comp, `${b.current}:${b.upToDate}`]));
    expect(byComp['deploy-dash']).toBe('1.0.0:true');
    expect(byComp.backend).toBe('1.0.0:true');
    expect(byComp.stack).toBe('1.0.0:true');
    expect(byComp.frontend).toBe('0.6.1:true');
    expect(byComp['plant-ui']).toBe('随包内嵌:false');
    expect(byComp['rs-server']).toBe('未启用:false');

    const older = Object.fromEntries(
      extractLiveBadges({
        schema: 1,
        agent_version: '0.1.18',
        stack: { version: '0.5.8', root: '/opt/plant-stack' },
        services: [{ name: 'backend', state: 'ok', version: '0.1.66' }]
      }).map((b) => [b.comp, `${b.current}:${b.upToDate}`])
    );
    expect(older['deploy-dash']).toBe('0.1.18:false');
    expect(older.backend).toBe('0.1.66:false');
    expect(older.stack).toBe('0.5.8:false');

    const prerelease = extractLiveBadges({
      schema: 1,
      agent_version: '1.0.0-rc1',
      services: [{ name: 'backend', state: 'ok', version: '1.0.0-rc1' }]
    });
    expect(prerelease.find((b) => b.comp === 'deploy-dash')?.upToDate).toBe(true);
    expect(prerelease.find((b) => b.comp === 'backend')?.upToDate).toBe(true);
  });

  it('1.0.0 更新本仓库的三个版本基线，保留 0.6.2 的历史记录', () => {
    const latest = CHANGELOG_RELEASES[0];
    expect(latest.tag).toBe('1.0.0');
    expect(latest.sections.map((section) => section.comp)).toEqual(['deploy-dash', 'backend', 'stack']);
    expect(latest.sections.every((section) => section.version === latest.tag)).toBe(true);
    const badges = extractLiveBadges({ agent_version: '0.6.2' });
    expect(badges.find((badge) => badge.comp === 'deploy-dash')).toMatchObject({ latest: '1.0.0', upToDate: false });
    expect(CHANGELOG_RELEASES[1].tag).toBe('0.6.2');
  });

  it('0.6.2 只更新当前仓库组件，区分迁移与导出并提示清空风险', () => {
    const latest = CHANGELOG_RELEASES.find((entry) => entry.tag === '0.6.2')!;
    expect(latest.tag).toBe('0.6.2');
    expect(latest.sections.map((entry) => entry.comp)).toEqual(['deploy-dash', 'backend', 'stack']);
    expect(latest.sections.every((entry) => entry.version === latest.tag)).toBe(true);
    const notes = latest.sections[0].items.join('');
    expect(notes).toContain('旧库导出');
    expect(notes).toContain('不会自动回滚');
    const badges = extractLiveBadges({ agent_version: '0.6.1' });
    expect(badges.find((b) => b.comp === 'deploy-dash')?.upToDate).toBe(false);
    expect(badges.filter((b) => ['frontend', 'plant-ui', 'rs-server'].includes(b.comp)).map((b) => b.latest))
      .toEqual(['0.6.1', '0.6.1', '0.6.1']);
  });

  it('HH 0.6.1 包含六组组件更新说明', () => {
    const latest = CHANGELOG_RELEASES.find((r) => r.tag === 'HH 0.6.1')!;
    expect(latest.tag).toBe('HH 0.6.1');
    expect(new Set(latest.sections.map((entry) => entry.comp)).size).toBe(6);
    expect(latest.sections.every((entry) => entry.version === '0.6.1')).toBe(true);
  });

  it('filterChangelogReleases 支持按组件与关键字组合过滤', () => {
    const onlyStack = filterChangelogReleases(CHANGELOG_RELEASES, 'stack', '');
    expect(onlyStack.length).toBeGreaterThan(0);
    expect(onlyStack.every((r) => r.sections.every((s) => s.comp === 'stack'))).toBe(true);

    const guide = filterChangelogReleases(CHANGELOG_RELEASES, 'deploy-dash', '快速部署');
    expect(guide[0].sections[0].version).toBe('0.2.6 (Web 0.3.16)');
    expect(guide[0].sections[0].items.join('')).toContain('检查数据库和服务端口');

    const migration = filterChangelogReleases(CHANGELOG_RELEASES, 'deploy-dash', '跨库迁移');
    expect(migration[0].sections[0].version).toBe('0.6.2');
    expect(migration[0].sections[0].items.join('')).toContain('校审附件');
    const previous = migration.find((r) => r.sections[0].version === '0.2.5 (Web 0.3.15)');
    expect(previous?.sections[0].items.join('')).toContain('E3D');
    expect(filterChangelogReleases(CHANGELOG_RELEASES, 'backend', '跨库迁移')).toHaveLength(0);

    const byKeyword = filterChangelogReleases(CHANGELOG_RELEASES, 'all', '0.1.58');
    expect(byKeyword.length).toBe(1);
    expect(byKeyword[0].tag).toContain('0.1.58');

    const none = filterChangelogReleases(CHANGELOG_RELEASES, 'all', '__nonexistent_keyword_xyz__');
    expect(none.length).toBe(0);
  });

  it('顶栏与页脚「更新日志」按钮可打开弹窗，支持筛选、搜索与关闭', async () => {
    const pinia = createPinia();
    setActivePinia(pinia);
    const ui = useUiStore();
    const status = useStatusStore();
    status.lastStatus = {
      schema: 1,
      agent_version: '0.2.0',
      stack: { version: '0.5.9', root: '/data/stack' },
      services: [{ name: 'backend', state: 'ok', version: '0.2.0' }]
    };

    const Shell = defineComponent({
      render: () => h('div', [h(TopHeader), h(FooterBar), h(ChangelogModal)])
    });
    const w = mount(Shell, { attachTo: document.body, global: { plugins: [pinia] } });

    expect(w.find('#changelog-modal').classes()).toContain('hidden');

    await w.find('#btn-changelog').trigger('click');
    await nextTick();
    expect(w.find('#changelog-modal').classes()).not.toContain('hidden');
    expect(w.find('#changelog-modal').text()).toContain('0.2.0');

    await w.find('[data-cl-comp="backend"]').trigger('click');
    await nextTick();
    expect(w.find('#changelog-list').text()).toContain('aios-database');

    await w.find('#changelog-search').setValue('不存在的词条999');
    await nextTick();
    expect(w.find('#changelog-empty').exists()).toBe(true);

    await w.find('#changelog-search').setValue('');
    await w.find('[data-cl-comp="all"]').trigger('click');
    await nextTick();
    expect(w.find('#changelog-list').exists()).toBe(true);

    ui.hideModal('changelog-modal');
    await nextTick();
    expect(w.find('#changelog-modal').classes()).toContain('hidden');

    await w.find('#btn-foot-changelog').trigger('click');
    await nextTick();
    expect(w.find('#changelog-modal').classes()).not.toContain('hidden');

    w.unmount();
  });
});
