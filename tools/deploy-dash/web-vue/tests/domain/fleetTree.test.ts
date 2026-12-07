// 侧栏站点树：跨服务器按工程归并，以及组网图标用的那几个值。
import { describe, expect, it } from 'vitest';
import { buildFleetTree, collabKeyOf, projectKeyOf } from '../../src/domain/fleetTree.js';

const OTHER = 'http://10.0.0.9:8600';
const A = { name: 'AvevaMarineSample', code: 'AMS', is_default: true, state: 'configured', dir: '', ports: { database: 8009, backend: 3100, rs_server: 3200, frontend: 3101 }, version: '1.4.0', services: { enabled: 4, ok: 4 } };
const B = { name: 'OtherPlant', code: 'OTH', is_default: false, state: 'configured', dir: 'OtherPlant', ports: null, version: '', services: { enabled: 4, ok: 2 } };
const REMOTE_A = { ...A, dir: 'AvevaMarineSample' };
const servers = [{ base: '', isCurrent: true, name: '' }, { base: OTHER, isCurrent: false, name: '腾讯云' }];

function tree(extra: Record<string, unknown> = {}) {
  return buildFleetTree({
    servers,
    currentBase: '',
    currentSites: [A],
    sitesByBase: { [OTHER]: [REMOTE_A] },
    curSite: '',
    siteCollab: {},
    fleetCache: {},
    activeSiteInfo: null,
    pageHost: '127.0.0.1:8600',
    ...extra
  });
}

describe('侧栏站点树：按工程归并', () => {
  it('工程键：有代号用代号，没有代号用工程名，都没有不归并', () => {
    expect([
      projectKeyOf({ code: 'AMS', name: 'AvevaMarineSample' }),
      projectKeyOf({ code: '', name: 'AvevaMarineSample' }),
      projectKeyOf({ code: '', name: '' })
    ].join('|')).toBe('code:ams|name:avevamarinesample|');
  });
  it('两台服务器上同一个工程：收成一个项目组，两个站点都在组里', () => {
    const t = tree();
    expect([t.groups.length, t.ungrouped.length, t.groups[0].title, t.groups[0].code, t.groups[0].sites.length].join('|'))
      .toBe('1|0|AvevaMarineSample|AMS|2');
    expect(t.groups[0].sites.map((s: { base: string; title: string }) => `${s.base}:${s.title}`).join(','))
      .toBe(':AvevaMarineSample,' + OTHER + ':AvevaMarineSample');
  });
  it('只有一台服务器有：不收组，保持原来的站点行', () => {
    const t = tree({ sitesByBase: {} });
    expect([t.groups.length, t.ungrouped.length, t.ungrouped[0].base, t.ungrouped[0].title].join('|')).toBe('0|2||AvevaMarineSample');
  });
  it('同一台服务器上的别的工程：留在未归并里', () => {
    const t = tree({ currentSites: [A, B] });
    expect([t.groups.length, t.ungrouped.length, t.ungrouped[0].title].join('|')).toBe('1|1|OtherPlant');
  });
  it('工程代号相同、名字不同：按代号归并，组名取第一个有名字的', () => {
    const t = tree({ sitesByBase: { [OTHER]: [{ ...REMOTE_A, name: 'AvevaMarineSample-copy' }] } });
    expect([t.groups.length, t.groups[0].title, t.groups[0].sites[1].tag].join('|')).toBe('1|AvevaMarineSample|AvevaMarineSample-copy');
  });
});

describe('侧栏站点树：组网图标', () => {
  it('都没组网：暗的未组网图标', () => {
    const g = tree().groups[0];
    expect([g.netTone, g.netTip, g.sites[0].netTone, g.sites[1].netTone].join('|')).toBe('off|未组网|off|off');
  });
  it('两个站点都组网：亮的图标，提示里带组标识', () => {
    const g = tree({
      siteCollab: {
        [collabKeyOf('', '')]: { configured: true, active: true, group_id: 'ams', project_code: 'AMS', location: 'local' },
        [collabKeyOf(OTHER, '')]: { configured: true, active: true, group_id: 'ams', project_code: 'AMS', location: 'tencent' }
      }
    }).groups[0];
    expect([g.netTone, g.netTip, g.sites[0].netTone, g.sites[1].netTone].join('|')).toBe('ok|已组网 2/2 个站点 · ams · 实时同步中|ok|ok');
  });
  it('只有一边组网：提醒色，并写清几个站点组了网', () => {
    const g = tree({
      siteCollab: {
        [collabKeyOf('', '')]: { configured: true, active: false, group_id: 'ams', project_code: 'AMS', location: 'local' }
      }
    }).groups[0];
    expect([g.netTone, g.netTip, g.sites[0].netTone, g.sites[1].netTone].join('|')).toBe('warn|已组网 1/2 个站点 · ams|warn|off');
  });
});
