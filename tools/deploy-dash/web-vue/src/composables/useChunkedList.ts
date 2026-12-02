// 大表分批画（方案 §3.5「大列表」，接替旧的 roomsPaintBody / roomsAfterPaint / roomsRowsInView）：
// 头一批 first 行立刻画，其余每批 batch 行，每补一批都等浏览器把上一批画出来之后再做，打字和滚动不被卡住。
//   · 要画的和画着的一样（同样的那些行对象、同样的次序、同样的 sig）就不动，条件变没变都一样；
//   · 补到一半又要画别的，旧的那一轮自己停下；
//   · 条件变了（换了搜索词、筛选、排序）：调 onCondChange（表滚回顶上），从头看；
//   · 条件没变、只是清单读了新的：头一批一直写到眼下看着的那一行（inView），表不会先缩短、把人顶到别处去。
// repaint 每重画一次加一（补一批不算）。表身用它做 key：重画时整个表身换掉（和旧实现写 innerHTML 一样），
// 不然上千行缩到几行时要一行一行地拆，输入筛选会比旧页面慢。
import { ref, watch, type Ref } from 'vue';

export interface ChunkedListOptions {
  first: number;
  batch: number;
  /** 行以外还影响画出来的样子的东西（比如构件数有没有），拼成一个字符串 */
  sig?: () => string;
  /** 眼下从表身顶上到窗口底边一共多少行（画着的行的平均高度估）；表里还没有行、或者没显示时是 0 */
  inView?: () => number;
  /** 条件变了时调（把表滚回顶上） */
  onCondChange?: () => void;
  /** 等浏览器画完上一批；缺省是 requestAnimationFrame 里再 setTimeout 0（和旧实现一样） */
  afterPaint?: (fn: () => void) => void;
}

const sameRows = <T>(a: readonly T[], b: readonly T[]): boolean => a.length === b.length && a.every((x, i) => x === b[i]);

/** rows：这一次要画的全部行；cond：筛选和排序条件拼成的一个字符串。返回眼下画到第几行（shown） */
export function useChunkedList<T>(rows: () => readonly T[], cond: () => string, opts: ChunkedListOptions): { shown: Ref<number>; repaint: Ref<number> } {
  const afterPaint = opts.afterPaint || ((fn: () => void) => requestAnimationFrame(() => setTimeout(fn, 0)));
  const sig = opts.sig || (() => '');
  const shown = ref(0);
  const repaint = ref(0);
  let drawn: readonly T[] | null = null;
  let drawnSig = '';
  let lastCond: string | null = null;
  let seq = 0;

  function paint(all: readonly T[], c: string, s: string): void {
    const same = c === lastCond;
    lastCond = c;
    if (drawn && sameRows(drawn, all) && s === drawnSig) return;
    drawn = all;
    drawnSig = s;
    repaint.value++;
    const mine = ++seq;
    let first = opts.first;
    if (same) first = Math.max(first, opts.inView ? opts.inView() : 0);
    else if (opts.onCondChange) opts.onCondChange();
    shown.value = Math.min(all.length, first);
    const more = (): void => {
      if (mine !== seq) return;
      shown.value = Math.min(all.length, shown.value + opts.batch);
      if (shown.value < all.length) afterPaint(more);
    };
    if (shown.value < all.length) afterPaint(more);
  }

  watch([rows, cond, sig], ([all, c, s]) => paint(all, c, s), { immediate: true });
  return { shown, repaint };
}
