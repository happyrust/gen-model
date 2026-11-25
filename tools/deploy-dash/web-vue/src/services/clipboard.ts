// 复制到剪贴板，接替旧分片 c0-servers.js 的 copyTextWithFallback。
// 先用 navigator.clipboard（要安全上下文，内网 http 页面常常没有），不行再退回 execCommand('copy')。
// 每次现取 navigator.clipboard：走查场景会换掉它来记下复制的内容。

/** 复制成了返回 true。空字符串不复制，返回 false */
export async function copyText(text: unknown): Promise<boolean> {
  const val = String(text || '');
  if (!val) return false;
  if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
    try {
      await navigator.clipboard.writeText(val);
      return true;
    } catch (_) {
      // 浏览器不让写（没有权限、页面没有焦点）：走下面的旧办法
    }
  }
  try {
    const ta = document.createElement('textarea');
    ta.value = val;
    ta.setAttribute('readonly', 'readonly');
    ta.style.position = 'fixed';
    ta.style.opacity = '0';
    ta.style.left = '-9999px';
    document.body.appendChild(ta);
    ta.select();
    const ok = document.execCommand('copy');
    document.body.removeChild(ta);
    return !!ok;
  } catch (_) {
    return false;
  }
}
