import { describe, expect, it } from 'vitest';
import manifest from '../../scripts/domain-manifest.json';

// 按应用实际的加载方式（Vite 的 ES 模块）把 domain 全部载进来
const modules = import.meta.glob('../../src/domain/*.js', { eager: true }) as Record<string, Record<string, unknown>>;
// 新页面自己写的 domain 模块，不从旧分片照搬，所以不在 manifest 里。清单检查放行这几个名字。
const HAND_WRITTEN = new Set(['fleetTree.js']);

describe('domain 清单', () => {
  for (const [file, spec] of Object.entries(manifest.files)) {
    it(`${file} 导出了清单里的全部名字`, () => {
      const mod = modules[`../../src/domain/${file}`];
      expect(mod, `没有加载到 ${file}`).toBeTruthy();
      expect(spec.names.filter((name) => !(name in mod))).toEqual([]);
    });
  }

  it('没有清单之外的 domain 文件', () => {
    const files = Object.keys(modules).map((p) => p.split('/').pop()).sort();
    expect(files).toEqual([...Object.keys(manifest.files), ...HAND_WRITTEN].sort());
  });
});
