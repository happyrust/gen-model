// rs-server `/forward` 测试人员选择、专业/角色选项与带参跳转 URL 构造（纯函数）。

export interface RsForwardUser {
  code: string;
  name: string;
  forwardKey: string;
}

export interface RsForwardUsersReply {
  schema?: number;
  source: string;
  users: RsForwardUser[];
  fallbackReason?: string | null;
}

export interface RsForwardOption {
  value: string;
  label: string;
}

export const RS_FORWARD_MAJORS: readonly RsForwardOption[] = [
  { value: 'GY', label: '工艺' },
  { value: 'DQ', label: '电气' },
  { value: 'YK', label: '仪控' },
  { value: 'TF', label: '通风' }
];

/**
 * 角色传参契约：rs-server 的 `login_from_puhua` 通过
 * `role.to_uppercase().contains("VIEW") || role.contains("设计")`
 * 判断 `b_designer`，因此非设计人员必须传 `"查看"`，不能传 `"VIEW"`。
 */
export const RS_FORWARD_ROLES: readonly RsForwardOption[] = [
  { value: '设计', label: '设计' },
  { value: '查看', label: '查看' }
];

export const DEFAULT_RS_FORWARD_MAJOR = 'GY';
export const DEFAULT_RS_FORWARD_ROLE = '设计';

/** 将 UTF-8 字符串按标准 RFC 4648 Base64 编码（避免 `btoa` 遇到中文抛异常）。 */
export function encodeUtf8Base64(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let bin = '';
  for (let i = 0; i < bytes.length; i++) {
    bin += String.fromCharCode(bytes[i]);
  }
  return btoa(bin);
}

/**
 * 将 `rs-server` 根地址（或带 `tab=room_tree` 等查询串的地址）改写为 `/forward?token=...`。
 * 未选人员或人员字段非法（含 `_` 或空串）时原样返回 `baseUrl`。
 */
export function buildRsForwardUrl(
  baseUrl: string,
  user: RsForwardUser | null | undefined,
  major: string,
  role: string
): string {
  const trimmed = String(baseUrl || '').trim();
  if (!trimmed || !user) return trimmed;
  const code = String(user.code || '').trim();
  const key = String(user.forwardKey || '').trim();
  if (!code || code.includes('_') || !key || key.includes('_')) return trimmed;

  const cleanMajor = String(major || '').trim();
  const useMajor = !cleanMajor || cleanMajor.includes('_') ? DEFAULT_RS_FORWARD_MAJOR : cleanMajor;
  const cleanRole = String(role || '').trim();
  const useRole = !cleanRole || cleanRole.includes('_') ? DEFAULT_RS_FORWARD_ROLE : cleanRole;

  const token = encodeUtf8Base64(`${code}_${useMajor}_${useRole}_${key}`);
  try {
    const u = new URL(trimmed, 'http://127.0.0.1');
    u.pathname = '/forward';
    u.searchParams.set('token', token);
    if (/^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//.test(trimmed)) return u.toString();
    return `${u.pathname}${u.search}${u.hash}`;
  } catch (_) {
    return trimmed;
  }
}

export function formatRsForwardUserLabel(u: RsForwardUser): string {
  const name = String(u.name || '').trim();
  return name && name !== u.code ? `${name} (${u.code})` : u.code;
}
