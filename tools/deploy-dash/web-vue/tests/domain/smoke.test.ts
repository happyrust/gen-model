import { createHmac } from 'node:crypto';
import { describe, expect, it } from 'vitest';
import { hmacSha256 } from '../../src/domain/sha256.js';
import { siteCreateGate } from '../../src/domain/siteGate.js';
import { svcPushUse } from '../../src/domain/upgrade.js';

// domain 的函数体由同步检查保证和旧分片逐字节一致，完整的行为由 tests/web-unit.js 的 1265 条断言看着。
// 这里只抽几条旧单测的期望值，确认它们按 ES 模块（严格模式）导入后结果不变。
describe('domain 按 ES 模块导入', () => {
  it('svcPushUse 没有查询串', () => {
    expect(svcPushUse('post', '/v1/services/upgrade/')).toBe('svc_push:POST /v1/services/upgrade');
  });

  it('svcPushUse 排序并重新编码', () => {
    const url = '/v1/services/upload?service=backend&rel_path=' + encodeURIComponent('bin/a b.exe') + '&offset=0';
    expect(svcPushUse('PUT', url)).toBe('svc_push:PUT /v1/services/upload?offset=0&rel_path=bin%2Fa%20b.exe&service=backend');
  });

  it('hmacSha256 和 Node 自带的一致', () => {
    const key = new Uint8Array(32).map((_, i) => (i * 7 + 3) & 0xff);
    const msg = 'aios-upgrade-v1\nsvc_push:POST /v1/services/upgrade\nabc\ndef';
    expect(hmacSha256(key, msg)).toBe(createHmac('sha256', Buffer.from(key)).update(msg, 'utf8').digest('hex'));
  });

  it('siteCreateGate 读不到状态时不放行', () => {
    expect(siteCreateGate(null, null)).toEqual({ ok: false, reason: 'unknown' });
    expect(siteCreateGate({ stack: { first_run: true } }, null)).toEqual({ ok: true, mode: 'first' });
  });
});
