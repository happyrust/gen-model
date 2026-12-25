export type Receipt = { state: 'idle' | 'loading' | 'ready' | 'failed' | 'blocked' | 'timeout' | 'closed'; loaded: number; total: number };

export const idleReceipt = (): Receipt => ({ state: 'idle', loaded: 0, total: 0 });

// 先打开同源空页，断开 opener 后再跳转。保留窗口句柄用于检测拦截和定向发送消息。
// 每轮只接受目标源收到的专用端口上的回信，旧窗口、旧请求不能更新新的预览。
export function requestPreview(link: string, update: (value: Receipt) => void) {
  const target = new URL(link);
  const id = Array.from(crypto.getRandomValues(new Uint8Array(16)), n => n.toString(16).padStart(2, '0')).join('');
  target.searchParams.set('guide_id', id);
  let tab: Window | null;
  let timer: ReturnType<typeof setTimeout>;
  let port: MessagePort | undefined;
  let stopped = false;
  let progress = idleReceipt();
  const stop = () => {
    stopped = true;
    clearTimeout(timer);
    port?.close();
  };
  const end = (state: Receipt['state']) => {
    stop();
    update({ ...progress, state });
  };
  const deadline = Date.now() + 120_000;
  function check() {
    if (stopped) return;
    if (!tab || tab.closed) return end('closed');
    if (Date.now() >= deadline) return end('timeout');
    port?.close();
    const channel = new MessageChannel();
    port = channel.port1;
    port.onmessage = ({ data }) => {
      if (stopped || channel.port1 !== port || data?.id !== id || data.type !== 'plant-preview-status') return;
      const { state, loaded, total } = data;
      if (!Number.isSafeInteger(loaded) || !Number.isSafeInteger(total) || loaded < 0 || total < loaded) return;
      if (state !== 'ready' && state !== 'failed' && state !== 'loading') return;
      progress = { state, loaded, total };
      if (state === 'ready' && loaded === 0) return end('failed');
      if (state !== 'loading') return end(state);
      update(progress);
    };
    try {
      tab.postMessage({ type: 'plant-preview-check', id }, target.origin, [channel.port2]);
      timer = setTimeout(check, 1500);
    } catch { end('failed'); }
  }
  try {
    tab = window.open('', '_blank');
    if (!tab) end('blocked');
    else {
      tab.opener = null;
      const meta = tab.document.createElement('meta');
      meta.name = 'referrer';
      meta.content = 'no-referrer';
      tab.document.head.append(meta);
      tab.location.replace(target.href);
      update({ ...progress, state: 'loading' });
      timer = setTimeout(check, 1200);
    }
  } catch { end('failed'); }
  return stop;
}
