import { describe, expect, it } from 'vitest';
import {
  buildRsForwardUrl,
  encodeUtf8Base64,
  formatRsForwardUserLabel,
  type RsForwardUser
} from '../../src/domain/rsForward';

const KANGWP: RsForwardUser = {
  code: 'KANGWP',
  name: '康文平',
  forwardKey: '87825147060BDAA6E940623D3EDFA2ED'
};

describe('rsForward domain', () => {
  it('encodes UTF-8 strings (including Chinese roles) to base64', () => {
    const raw = 'KANGWP_GY_设计_87825147060BDAA6E940623D3EDFA2ED';
    const b64 = encodeUtf8Base64(raw);
    const decoded = new TextDecoder().decode(Uint8Array.from(atob(b64), (c) => c.charCodeAt(0)));
    expect(decoded).toBe(raw);
  });

  it('returns baseUrl unchanged when user is null or invalid', () => {
    expect(buildRsForwardUrl('http://127.0.0.1:9098/', null, 'GY', '设计')).toBe('http://127.0.0.1:9098/');
    expect(buildRsForwardUrl('http://127.0.0.1:9098/', { code: 'A_B', name: 'x', forwardKey: 'K' }, 'GY', '设计')).toBe(
      'http://127.0.0.1:9098/'
    );
    expect(buildRsForwardUrl('', KANGWP, 'GY', '设计')).toBe('');
  });

  it('builds /forward?token= URL preserving existing query params and hash', () => {
    const out = buildRsForwardUrl('http://127.0.0.1:9098/?tab=room_tree&room=24381%2F100#top', KANGWP, 'DQ', '查看');
    const parsed = new URL(out);
    expect(parsed.origin).toBe('http://127.0.0.1:9098');
    expect(parsed.pathname).toBe('/forward');
    expect(parsed.searchParams.get('tab')).toBe('room_tree');
    expect(parsed.searchParams.get('room')).toBe('24381/100');
    expect(parsed.hash).toBe('#top');
    const tok = parsed.searchParams.get('token')!;
    const decoded = new TextDecoder().decode(Uint8Array.from(atob(tok), (c) => c.charCodeAt(0)));
    expect(decoded).toBe('KANGWP_DQ_查看_87825147060BDAA6E940623D3EDFA2ED');
  });

  it('formats user display label concisely', () => {
    expect(formatRsForwardUserLabel(KANGWP)).toBe('康文平 (KANGWP)');
    expect(formatRsForwardUserLabel({ code: 'LISI', name: '', forwardKey: 'ABC' })).toBe('LISI');
    expect(formatRsForwardUserLabel({ code: 'LISI', name: 'LISI', forwardKey: 'ABC' })).toBe('LISI');
  });
});
