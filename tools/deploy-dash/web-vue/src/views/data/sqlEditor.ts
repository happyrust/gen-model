// 数据管理页（ADR-109）的 SurrealQL 编辑器：整个页面只有这个文件引 CodeMirror（ESLint 盯着）。
// 组件只用下面这个小接口；组件单测里把这个模块换成假的（happy-dom 里 CodeMirror 量不了布局）。
// 颜色取 styles/data.css 里的 --db-* 变量，深浅色跟着面板的主题变。
import { autocompletion, closeBrackets, closeBracketsKeymap, completionKeymap, type CompletionContext, type CompletionResult } from '@codemirror/autocomplete';
import { defaultKeymap, history, historyKeymap, indentWithTab } from '@codemirror/commands';
import { HighlightStyle, LRLanguage, LanguageSupport, bracketMatching, indentOnInput, syntaxHighlighting } from '@codemirror/language';
import { highlightSelectionMatches, searchKeymap } from '@codemirror/search';
import { Compartment, EditorState, StateEffect, StateField } from '@codemirror/state';
import { Decoration, type DecorationSet, EditorView, drawSelection, highlightActiveLine, highlightActiveLineGutter, keymap, lineNumbers, placeholder } from '@codemirror/view';
import { tags as t } from '@lezer/highlight';
import { parser } from '@surrealdb/lezer';

export interface SqlEditorOptions {
  doc: string;
  readOnly?: boolean;
  placeholder?: string;
  /** 内容变了 */
  onChange?: (doc: string) => void;
  /** Ctrl+Enter：有选中就给选中的那一段 */
  onRun?: (text: string, selectionOnly: boolean) => void;
  /** 补全时除了关键字还给哪些名字（本库的表名） */
  words?: () => string[];
}

export interface SqlEditor {
  getDoc(): string;
  setDoc(doc: string): void;
  /** 选中的文字；没选中是 '' */
  getSelection(): string;
  focus(): void;
  /** 标出出错的位置（从 from 开始到这个词末尾）；null 清掉 */
  markError(from: number | null): void;
  setReadOnly(readOnly: boolean): void;
  destroy(): void;
}

const KEYWORDS = [
  'SELECT', 'FROM', 'ONLY', 'WHERE', 'ORDER BY', 'GROUP BY', 'GROUP ALL', 'LIMIT', 'START', 'FETCH', 'SPLIT', 'VALUE', 'AS', 'AND', 'OR', 'NOT',
  'IN', 'CONTAINS', 'CONTAINSANY', 'CONTAINSALL', 'INSIDE', 'IS', 'ASC', 'DESC', 'NONE', 'NULL', 'true', 'false', 'INFO FOR DB', 'INFO FOR TABLE',
  'RETURN', 'LET', 'IF', 'ELSE', 'THEN', 'END', 'FOR', 'CREATE', 'UPDATE', 'UPSERT', 'DELETE', 'INSERT INTO', 'RELATE', 'CONTENT', 'MERGE', 'SET',
  'UNSET', 'DEFINE', 'REMOVE', 'BEGIN TRANSACTION', 'COMMIT TRANSACTION', 'CANCEL TRANSACTION', 'count()', 'type::table()', 'type::thing()',
  'record::id()', 'record::tb()', 'time::now()', 'array::len()', 'string::lowercase()', 'string::contains()'
];

const language = LRLanguage.define({
  name: 'surrealql',
  parser,
  languageData: {
    commentTokens: { line: '--', block: { open: '/*', close: '*/' } },
    closeBrackets: { brackets: ['(', '[', '{', '"', "'"] }
  }
});

const highlight = HighlightStyle.define([
  { tag: t.keyword, color: 'var(--db-kw)', fontWeight: '600' },
  { tag: [t.string, t.special(t.string), t.regexp], color: 'var(--db-str)' },
  { tag: [t.number, t.bool, t.null, t.literal], color: 'var(--db-num)' },
  { tag: [t.lineComment, t.blockComment], color: 'var(--db-com)', fontStyle: 'italic' },
  { tag: t.className, color: 'var(--db-rec)' },
  { tag: t.function(t.name), color: 'var(--db-fn)' },
  { tag: t.variableName, color: 'var(--db-var)' },
  { tag: t.typeName, color: 'var(--db-kw)' },
  { tag: t.propertyName, color: 'var(--ink)' },
  { tag: [t.operator, t.separator, t.brace, t.squareBracket, t.angleBracket, t.bracket], color: 'var(--ink2)' }
]);

const theme = EditorView.theme({
  '&': { color: 'var(--ink)', backgroundColor: 'var(--page)', fontSize: '13px', height: '100%' },
  '.cm-scroller': { fontFamily: 'var(--mono)', lineHeight: '1.55' },
  '.cm-content': { caretColor: 'var(--ink)' },
  '.cm-cursor, .cm-dropCursor': { borderLeftColor: 'var(--ink)' },
  '&.cm-focused .cm-selectionBackground, .cm-selectionBackground, ::selection': { backgroundColor: 'var(--accent-line)' },
  '.cm-activeLine': { backgroundColor: 'var(--accent-bg)' },
  '.cm-gutters': { backgroundColor: 'var(--side)', color: 'var(--muted)', borderRight: '1px solid var(--line)' },
  '.cm-activeLineGutter': { backgroundColor: 'var(--accent-bg)', color: 'var(--ink2)' },
  '.cm-matchingBracket': { backgroundColor: 'var(--accent-bg)', outline: '1px solid var(--accent-line)' },
  '.cm-tooltip': { backgroundColor: 'var(--raised)', color: 'var(--ink)', border: '1px solid var(--line-strong)' },
  '.cm-tooltip-autocomplete > ul > li[aria-selected]': { backgroundColor: 'var(--accent-bg)', color: 'var(--ink)' },
  '.cm-panels': { backgroundColor: 'var(--side)', color: 'var(--ink)' },
  '.cm-placeholder': { color: 'var(--muted)' }
});

const setError = StateEffect.define<{ from: number; to: number } | null>();
const errorMark = Decoration.mark({ class: 'cm-db-error' });
const errorField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(marks, tr) {
    let next = marks.map(tr.changes);
    for (const e of tr.effects) {
      if (e.is(setError)) next = e.value && e.value.to > e.value.from ? Decoration.set([errorMark.range(e.value.from, e.value.to)]) : Decoration.none;
    }
    // 改了内容就不再标：位置是上一次执行时的
    return tr.docChanged ? Decoration.none : next;
  },
  provide: (f) => EditorView.decorations.from(f)
});

function completions(words: () => string[]) {
  return (ctx: CompletionContext): CompletionResult | null => {
    const word = ctx.matchBefore(/[\w:]+/);
    if (!word || (word.from === word.to && !ctx.explicit)) return null;
    const options = KEYWORDS.map((label) => ({ label, type: 'keyword' })).concat(words().map((label) => ({ label, type: 'type' })));
    return { from: word.from, options, validFor: /^[\w:]*$/ };
  };
}

export function createSqlEditor(parent: HTMLElement, opts: SqlEditorOptions): SqlEditor {
  const readOnly = new Compartment();
  const selectionText = (view: EditorView): string => view.state.selection.ranges.map((r) => view.state.sliceDoc(r.from, r.to)).join('\n');
  const run = (view: EditorView): boolean => {
    if (!opts.onRun) return false;
    const sel = selectionText(view);
    opts.onRun(sel.trim() ? sel : view.state.doc.toString(), !!sel.trim());
    return true;
  };
  const view = new EditorView({
    parent,
    state: EditorState.create({
      doc: opts.doc,
      extensions: [
        lineNumbers(), highlightActiveLineGutter(), history(), drawSelection(), highlightActiveLine(), bracketMatching(), closeBrackets(), indentOnInput(),
        highlightSelectionMatches(), placeholder(opts.placeholder || ''), autocompletion({ override: [completions(opts.words || (() => []))] }),
        new LanguageSupport(language), syntaxHighlighting(highlight), theme, errorField, EditorView.lineWrapping,
        readOnly.of(EditorState.readOnly.of(!!opts.readOnly)),
        keymap.of([{ key: 'Mod-Enter', run }, indentWithTab, ...closeBracketsKeymap, ...completionKeymap, ...searchKeymap, ...historyKeymap, ...defaultKeymap]),
        EditorView.updateListener.of((u) => { if (u.docChanged && opts.onChange) opts.onChange(u.state.doc.toString()); })
      ]
    })
  });
  return {
    getDoc: () => view.state.doc.toString(),
    setDoc(doc) {
      if (doc === view.state.doc.toString()) return;
      view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: doc } });
    },
    getSelection: () => selectionText(view),
    focus: () => view.focus(),
    markError(from) {
      if (from === null) {
        view.dispatch({ effects: setError.of(null) });
        return;
      }
      const doc = view.state.doc;
      const at = Math.max(0, Math.min(from, doc.length));
      const rest = doc.sliceString(at, Math.min(doc.length, at + 200));
      const len = Math.max(1, (/^[^\s;,()[\]{}]+/.exec(rest) || [''])[0].length);
      const to = Math.min(doc.length, at + len);
      view.dispatch({ effects: [setError.of({ from: at, to: Math.max(to, Math.min(doc.length, at + 1)) }), EditorView.scrollIntoView(at, { y: 'center' })] });
    },
    setReadOnly(ro) {
      view.dispatch({ effects: readOnly.reconfigure(EditorState.readOnly.of(ro)) });
    },
    destroy: () => view.destroy()
  };
}
