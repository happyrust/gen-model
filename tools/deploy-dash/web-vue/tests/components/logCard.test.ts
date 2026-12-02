// 日志卡片的组件用例：一行日志怎么画、搜索（命中的字标出来）、滚动跟随和「回到最新」、暂停、清空、换来源和级别。
// 旧单测没有测这一块（renderLogs 直接改页面），这一组是新加的，期望值对着旧分片 c3-actions.js 的 logRowHtml / hlText / onLogScroll 定。
// 时间是假的；日志请求按排好的次序答，排完了的停在路上。测试页面不做排版，滚动高度由用例自己给。
import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useLogStore } from '../../src/stores/logStore';
import { useUiStore } from '../../src/stores/uiStore';
import LogCard from '../../src/views/overview/LogCard.vue';

const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body), json: async () => body });
const L = (text: string, level = 'INFO', t = '10:00:00') => ({ t, level, text });

let script: Array<() => unknown>;
let mounted: VueWrapper | null = null;

beforeEach(() => {
  vi.useFakeTimers();
  localStorage.clear();
  history.replaceState(null, '', '/');
  script = [];
  vi.stubGlobal('fetch', (url: string, o?: RequestInit) => {
    if (!url.includes('/logs?')) return Promise.resolve(json({}));
    const next = script.shift();
    if (next) return Promise.resolve(next());
    return new Promise((_answer, fail) => {
      const signal = o && o.signal;
      if (signal) signal.addEventListener('abort', () => fail(new DOMException('请求被中止', 'AbortError')));
    });
  });
});
afterEach(() => {
  useLogStore().stopPolling();
  if (mounted) mounted.unmount();
  mounted = null;
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

const settle = async () => { await vi.advanceTimersByTimeAsync(0); await nextTick(); };
/** 答「现在到第几行」那一问，再答第一批 */
function firstBatch(lines: unknown[], extra: Record<string, unknown> = {}): void {
  script.push(() => json({ newest: 1000 }));
  script.push(() => json({ lines, next: 700 + lines.length, newest: 1000, ...extra }));
}
function held(): { wait: () => Promise<unknown>; answer: (body: unknown) => void } {
  let release!: (v: unknown) => void;
  const p = new Promise((r) => { release = r; });
  return { wait: () => p, answer: (body) => release(json(body)) };
}
/** 画出日志卡片。日志区的高度由用例给：可见 100，内容 1000 */
function open() {
  const pinia = createPinia();
  setActivePinia(pinia);
  const w = mount(LogCard, { attachTo: document.body, global: { plugins: [pinia] } });
  mounted = w;
  const log = useLogStore();
  const view = w.find('#log-view').element as HTMLElement;
  let top = 0;
  Object.defineProperty(view, 'clientHeight', { configurable: true, get: () => 100 });
  Object.defineProperty(view, 'scrollHeight', { configurable: true, get: () => 1000 });
  Object.defineProperty(view, 'scrollTop', { configurable: true, get: () => top, set: (v: number) => { top = Math.min(v, 900); } });
  const lines = () => w.findAll('#log-view > *').map((r) => r.classes().join('.') + '=' + r.element.textContent).join(' ; ');
  return { w, log, view, lines };
}

describe('日志卡片', () => {
  it('刚打开：八个来源、三个级别，当前的那个标成选中；日志区写「正在读取…」；「回到最新」藏着、里面是空的', () => {
    const { w } = open();
    const pills = (sel: string, attr: string) => w.findAll(sel + ' .pill-btn').map((b) => b.attributes(attr) + '=' + b.text() + (b.classes().includes('active') ? '*' : '') + (b.attributes('aria-pressed') === 'true' ? '!' : '')).join(' ');
    const v = w.find('#log-view'), s = w.find('#log-search');
    expect([pills('#log-sources', 'data-src'), pills('#log-levels', 'data-lv'), v.element.textContent, v.find('.log-empty').classes().join(' '), [v.attributes('role'), v.attributes('tabindex'), v.attributes('aria-label')].join(','),
      [s.attributes('type'), s.attributes('placeholder'), s.attributes('aria-label')].join(','), w.find('#log-jump').classes().join(' '), w.find('#log-jump').element.children.length + w.find('#log-jump').text(), w.find('#log-count').text(), w.find('#btn-log-pause').text()].join(' | '))
      .toBe('all=全部 database=数据库 backend=后端*! rs_server=rs-server frontend=前端 job=任务 stack=stack agent=面板 | all=全部*! warn=警告以上 err=错误 | 正在读取后端日志… | log-empty | log,0,日志内容 | search,搜索,搜索日志 | btn-sm log-jump hidden | 0 |  | 暂停');
  });

  it('一行日志：时刻、级别词、正文；警告和错误的行带颜色类；正文开头和级别重复的那个词去掉；中间没取的用一行占位；行数写在右上角', async () => {
    const { w, log, lines } = open();
    const file = 'D:/aios/run/logs/backend.log';
    firstBatch([L('代理启动'), L('WARN: 慢了', 'warn', '10:00:01'), L('[ERROR] 挂了', 'ERROR', '10:00:02'), L('INFO 开头的词去掉，后面的 INFO 留着', 'debug', '')], { dropped: 0, file });
    script.push(() => json({ lines: [L('后来的')], next: 900, newest: 900, dropped: 7, file }));
    log.startPolling();
    await settle();
    await vi.advanceTimersByTimeAsync(250);
    await nextTick();
    const first = w.find('#log-view .log-line');
    expect([lines(), first.findAll('span').map((s) => s.classes().join('.')).join(), first.attributes('data-i'), w.find('#log-count').text(), w.find('#log-count').attributes('data-tip')!.replace(/\n/g, '↵')].join(' | '))
      .toBe('log-line=10:00:00 INFO 代理启动 ; log-line.warn=10:00:01 WARN 慢了 ; log-line.err=10:00:02 ERROR 挂了 ; log-line= INFO 开头的词去掉，后面的 INFO 留着 ; log-gap=… 中间有 7 行没取 … ; log-line=10:00:00 INFO 后来的 | t,lv,x | 1 | 5 行 | 页面里只留最近 800 行。↵完整日志在服务器上：D:/aios/run/logs/backend.log');
  });

  it('看「全部」时每行在时刻后面多一个来源名', async () => {
    const { w, log } = open();
    for (const src of ['database', 'backend', 'rs_server', 'frontend', 'job', 'stack', 'agent']) {
      const mine = src === 'rs_server' ? [L('起来了')] : [];
      script.push(() => json({ newest: mine.length }));
      script.push(() => json({ lines: mine, next: mine.length, newest: mine.length }));
    }
    await w.find('#log-sources [data-src=all]').trigger('click');
    log.startPolling();
    await settle();
    const row = w.find('#log-view .log-line');
    expect([row.findAll('span').map((s) => s.classes().join('.') + '=' + s.element.textContent).join('|'), w.find('#log-sources .active').attributes('data-src')].join(' # ')).toBe('t=10:00:00 |src=rs-server|lv=INFO |x=起来了 # all');
  });

  it('搜索：输入停 180 毫秒再筛，命中的字标出来，行数写「几 / 几」；清空搜索词马上恢复；没有符合的写明', async () => {
    const { w, log, lines } = open();
    firstBatch([L('GET /v1/Status 200'), L('代理启动'), L('status ok')]);
    log.startPolling();
    await settle();
    const input = w.find('#log-search');
    (input.element as HTMLInputElement).value = 'status';
    await input.trigger('input');
    const early = w.findAll('#log-view .log-line').length;
    await vi.advanceTimersByTimeAsync(180);
    await nextTick();
    const hit = [w.findAll('#log-view .log-line .x').map((x) => x.html({ raw: true }).replace(/<!--[\s\S]*?-->/g, '')).join(' ; '), w.find('#log-count').text()].join(' # ');
    (input.element as HTMLInputElement).value = '没有这个词';
    await input.trigger('input');
    await vi.advanceTimersByTimeAsync(180);
    await nextTick();
    const none = lines();
    (input.element as HTMLInputElement).value = '';
    await input.trigger('input');
    expect([early, hit, none, w.findAll('#log-view .log-line').length, w.find('#log-view mark').exists()].join(' | '))
      .toBe('3 | <span class="x">GET /v1/<mark>Status</mark> 200</span> ; <span class="x"><mark>status</mark> ok</span> # 2 / 3 行 | log-empty=没有符合条件的行（这里一共 3 行） | 3 | false');
  });

  it('有新行就滚到底；人往上翻以后不再滚，出现「回到最新」并写新来了几行；点它回到底部、焦点落在日志区、按钮收起', async () => {
    const { w, log, view } = open();
    const more = held();
    firstBatch([L('a'), L('b')], { more: true });
    script.push(more.wait);
    log.startPolling();
    await settle();
    const followed = view.scrollTop;
    view.scrollTop = 0;
    await w.find('#log-view').trigger('scroll');
    const jump = w.find('#log-jump');
    const up = [jump.classes().includes('hidden'), jump.text(), jump.find('use').attributes('href')].join(':');
    more.answer({ lines: [L('c'), L('d'), L('e')], next: 705, newest: 1003 });
    await settle();
    const grown = [view.scrollTop, jump.text(), w.findAll('#log-view .log-line').length].join(':');
    await jump.trigger('click');
    await nextTick();
    expect([followed, up, grown, view.scrollTop, jump.classes().includes('hidden'), document.activeElement === view, log.logFollow].join(' | ')).toBe('900 | false:回到最新:#i-down | 0:回到最新 · 新 3 行:5 | 900 | true | true | true');
  });

  it('日志接连追加时输入框不丢焦点：光标在搜索框里，接连来两批新行、跟着滚到底，焦点和框里的字都还在（SC-7）', async () => {
    const { w, log, view } = open();
    const second = held(), third = held();
    firstBatch([L('行 a'), L('行 b')], { more: true });
    script.push(second.wait, third.wait);
    log.startPolling();
    await settle();
    // 打到一半，还没派发 input。重画时用的是框里此刻的字（契约 C10，和旧页面一样），所以打的字要能命中新来的行
    const input = w.find('#log-search').element as HTMLInputElement;
    input.focus();
    input.value = '行';
    second.answer({ lines: [L('行 c'), L('行 d'), L('行 e')], next: 705, newest: 1003, more: true });
    await settle();
    third.answer({ lines: [L('行 f')], next: 706, newest: 1004 });
    await settle();
    expect([document.activeElement === input, input.value, w.findAll('#log-view .log-line').length, view.scrollTop].join(' | ')).toBe('true | 行 | 6 | 900');
  });

  it('日志区高度是 0（正看着别的页）时的滚动事件不算数；切回概览页时还在跟随就滚到底', async () => {
    const { w, log, view } = open();
    firstBatch([L('a')]);
    log.startPolling();
    await settle();
    Object.defineProperty(view, 'clientHeight', { configurable: true, get: () => 0 });
    view.scrollTop = 0;
    await w.find('#log-view').trigger('scroll');
    const ignored = log.logFollow;
    log.onEnterOverview();
    await nextTick();
    expect([ignored, view.scrollTop].join()).toBe('true,900');
  });

  it('暂停：按钮变「继续」、标成按下、提示写明；清空：日志区写「已清空」、行数收起；再点变回「暂停」', async () => {
    const { w, log, lines } = open();
    firstBatch([L('a')]);
    log.startPolling();
    await settle();
    const pause = w.find('#btn-log-pause');
    await pause.trigger('click');
    const paused = [pause.text(), pause.attributes('aria-pressed'), pause.attributes('data-tip')].join(':');
    await w.find('.log-right .btn-sm.ghost').trigger('click');
    const cleared = lines() + ':' + w.find('#log-count').text();
    await pause.trigger('click');
    expect([paused, cleared, pause.text(), pause.attributes('aria-pressed'), pause.attributes('data-tip')].join(' | ')).toBe('继续:true:已暂停：新日志先不取。点一下接着取。 | log-empty=已清空。有新日志会接着出现。: | 暂停 | false | ');
  });

  it('点来源、点级别：选中的那个跟着换；读不到日志时日志区用红字写原因', async () => {
    const { w, log, lines } = open();
    script.push(() => json({}, 500));
    log.startPolling();
    await settle();
    const failed = lines();
    await w.find('#log-sources [data-src=frontend]').trigger('click');
    await w.find('#log-levels [data-lv=err]').trigger('click');
    const on = (sel: string) => w.findAll(sel + ' .pill-btn').filter((b) => b.classes().includes('active') && b.attributes('aria-pressed') === 'true').map((b) => b.text()).join();
    expect([failed, on('#log-sources'), on('#log-levels'), log.logSource, log.logLevel, lines()].join(' | ')).toBe('log-empty.bad=读不到后端日志：服务器返回 HTTP 500 | 前端 | 错误 | frontend | err | log-empty=正在读取前端日志…');
  });

  it('别处点了「看日志」：日志卡片滚进视野（不挡着就不动；系统设了减少动画时不用平滑滚动）', async () => {
    const { w, log } = open();
    const calls: unknown[] = [];
    (w.find('#log-card').element as HTMLElement).scrollIntoView = (o?: unknown) => { calls.push(o); };
    vi.stubGlobal('matchMedia', (q: string) => ({ matches: q.includes('reduce') }));
    log.focusLog('database');
    await nextTick();
    expect(JSON.stringify(calls) + ' | ' + log.logSource).toBe('[{"block":"nearest","behavior":"auto"}] | database');
  });

  it('复制：没日志时置灰；点「复制」只复制当前筛选后的可见行并弹出成功提示', async () => {
    const clip: string[] = [];
    vi.stubGlobal('navigator', { clipboard: { writeText: async (t: string) => { clip.push(t); } } });
    const { w, log } = open();
    const copyBtn = w.find('#btn-log-copy');
    expect(copyBtn.attributes('disabled')).toBeDefined();

    firstBatch([L('GET /api/ok 200', 'INFO', '10:00:00'), L('WARN: 连接慢了', 'warn', '10:00:01')]);
    log.startPolling();
    await settle();
    expect(copyBtn.attributes('disabled')).toBeUndefined();

    const input = w.find('#log-search');
    (input.element as HTMLInputElement).value = '连接慢';
    await input.trigger('input');
    await vi.advanceTimersByTimeAsync(180);
    await nextTick();

    await copyBtn.trigger('click');
    await Promise.resolve();
    const ui = useUiStore();
    expect(clip).toEqual(['10:00:01 WARN 连接慢了']);
    expect(ui.toasts.map((t) => `${t.kind}:${t.text}`)).toContain('ok:已复制 1 行日志');
  });
});
