import { Compartment, EditorState, StateEffect, StateField } from '@codemirror/state';
import {
  Decoration,
  type DecorationSet,
  EditorView,
  keymap,
  lineNumbers,
  placeholder,
  ViewPlugin,
  type ViewUpdate,
  WidgetType,
} from '@codemirror/view';
import { defaultKeymap, history, historyKeymap } from '@codemirror/commands';
import { getLang, type Lang, t } from './i18n';

export type FadeMode = 0 | 1 | 2;

export interface RangeSpan {
  from: number;
  to: number;
  kind: 'del' | 'ins';
  diffId: number;
}

export const setDiffRanges = StateEffect.define<RangeSpan[]>();
export const setActiveDiffId = StateEffect.define<number | null>();
export const setFadeModeEffect = StateEffect.define<FadeMode>();
export const setFoldEnabledEffect = StateEffect.define<boolean>();
export const toggleFoldKeyEffect = StateEffect.define<string>();
export const setAllFoldsCollapsedEffect = StateEffect.define<boolean>();
export const setEditorLangEffect = StateEffect.define<Lang>();

const delMark = Decoration.mark({ class: 'cm-diff-del' });
const insMark = Decoration.mark({ class: 'cm-diff-ins' });
const delHitMark = Decoration.mark({ class: 'cm-diff-del cm-diff-hit' });
const insHitMark = Decoration.mark({ class: 'cm-diff-ins cm-diff-hit' });
const fade1Mark = Decoration.mark({ class: 'cm-same-fade-1' });
const fade2Mark = Decoration.mark({ class: 'cm-same-fade-2' });

class WsReplaceWidget extends WidgetType {
  constructor(readonly glyph: string, readonly cls: string) {
    super();
  }
  eq(other: WsReplaceWidget): boolean {
    return this.glyph === other.glyph && this.cls === other.cls;
  }
  toDOM(): HTMLElement {
    const el = document.createElement('span');
    el.className = `cm-ws-replace ${this.cls}`;
    el.textContent = this.glyph;
    return el;
  }
  ignoreEvent(): boolean {
    return true;
  }
}

class EolGlyphWidget extends WidgetType {
  eq(): boolean {
    return true;
  }
  toDOM(): HTMLElement {
    const el = document.createElement('span');
    el.className = 'cm-ws-eol';
    el.textContent = '↵';
    return el;
  }
  ignoreEvent(): boolean {
    return true;
  }
}

class FoldBarWidget extends WidgetType {
  constructor(readonly key: string, readonly count: number, readonly lang: Lang) {
    super();
  }
  eq(other: FoldBarWidget): boolean {
    return this.key === other.key && this.count === other.count && this.lang === other.lang;
  }
  toDOM(view: EditorView): HTMLElement {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'cm-fold-bar';
    btn.textContent = t('foldBar', { count: this.count });
    btn.addEventListener('mousedown', (e) => {
      e.preventDefault();
      view.dispatch({ effects: toggleFoldKeyEffect.of(this.key) });
    });
    return btn;
  }
  ignoreEvent(): boolean {
    return false;
  }
}

interface DiffState {
  ranges: RangeSpan[];
  activeId: number | null;
  fadeMode: FadeMode;
  foldEnabled: boolean;
  foldOverrides: Record<string, boolean>;
  lang: Lang;
  caret: number;
}

function overlapsAny(from: number, to: number, spans: Array<{ from: number; to: number }>): boolean {
  for (const s of spans) {
    if (from < s.to && to > s.from) return true;
  }
  return false;
}

function computeFoldRanges(state: EditorState, ranges: RangeSpan[]) {
  const doc = state.doc;
  if (doc.lines < 5) return [];

  const diffLines = new Set<number>();
  for (const r of ranges) {
    const s = Math.max(0, Math.min(r.from, doc.length));
    const e = Math.max(s, Math.min(r.to, doc.length));
    for (let ln = doc.lineAt(s).number; ln <= doc.lineAt(e).number; ln++) {
      diffLines.add(ln);
    }
  }

  const protectedLines = new Set<number>();
  for (const ln of diffLines) {
    protectedLines.add(ln);
    if (ln - 1 >= 1) protectedLines.add(ln - 1);
    if (ln + 1 <= doc.lines) protectedLines.add(ln + 1);
  }

  const result: Array<{ key: string; from: number; to: number; count: number }> = [];
  let runStart: number | null = null;

  for (let ln = 1; ln <= doc.lines; ln++) {
    const foldable = !protectedLines.has(ln);
    if (foldable && runStart === null) {
      runStart = ln;
    } else if (!foldable && runStart !== null) {
      const count = ln - runStart;
      if (count >= 3) {
        const endLine = doc.line(ln - 1);
        const to = ln - 1 < doc.lines ? doc.line(ln).from : endLine.to;
        result.push({ key: `${runStart}:${ln - 1}`, from: doc.line(runStart).from, to, count });
      }
      runStart = null;
    }
  }
  if (runStart !== null) {
    const count = doc.lines - runStart + 1;
    if (count >= 3) {
      result.push({
        key: `${runStart}:${doc.lines}`,
        from: doc.line(runStart).from,
        to: doc.length,
        count,
      });
    }
  }
  return result;
}

function buildDecorations(state: EditorState, ds: DiffState): DecorationSet {
  const docLen = state.doc.length;
  const items: Array<{ from: number; to: number; deco: Decoration }> = [];

  const validRanges = ds.ranges
    .map((r) => ({
      ...r,
      from: Math.max(0, Math.min(r.from, docLen)),
      to: Math.max(0, Math.min(r.to, docLen)),
    }))
    .filter((r) => r.from < r.to)
    .sort((a, b) => a.from - b.from || a.to - b.to);

  const activeFolds: Array<{ from: number; to: number }> = [];
  if (ds.foldEnabled) {
    const folds = computeFoldRanges(state, validRanges);
    const caret = state.selection.main.head;
    for (const f of folds) {
      const cursorInside = caret >= f.from && caret <= f.to;
      const isCollapsed = cursorInside ? false : (ds.foldOverrides[f.key] ?? true);
      if (isCollapsed && f.from < f.to) {
        activeFolds.push({ from: f.from, to: f.to });
        items.push({
          from: f.from,
          to: f.to,
          deco: Decoration.replace({
            widget: new FoldBarWidget(f.key, f.count, ds.lang),
            block: true,
          }),
        });
      }
    }
  }

  for (const r of validRanges) {
    if (overlapsAny(r.from, r.to, activeFolds)) continue;
    const isHit = ds.activeId !== null && r.diffId === ds.activeId;
    const deco = r.kind === 'del' ? (isHit ? delHitMark : delMark) : isHit ? insHitMark : insMark;
    items.push({ from: r.from, to: r.to, deco });
  }

  if (ds.fadeMode !== 0 && docLen > 0) {
    const fadeMark = ds.fadeMode === 1 ? fade1Mark : fade2Mark;
    const blocked = [...activeFolds, ...validRanges].sort((a, b) => a.from - b.from || a.to - b.to);
    let cursor = 0;
    for (const b of blocked) {
      if (b.from > cursor) items.push({ from: cursor, to: b.from, deco: fadeMark });
      cursor = Math.max(cursor, b.to);
    }
    if (cursor < docLen) items.push({ from: cursor, to: docLen, deco: fadeMark });
  }

  return Decoration.set(
    items.map((x) => x.deco.range(x.from, x.to)),
    true
  );
}

const diffField = StateField.define<DiffState>({
  create: () => ({
    ranges: [],
    activeId: null,
    fadeMode: 0,
    foldEnabled: false,
    foldOverrides: {},
    lang: getLang(),
    caret: 0,
  }),
  update(value, tr) {
    let { ranges, activeId, fadeMode, foldEnabled, foldOverrides, lang, caret } = value;
    if (tr.selection) caret = tr.state.selection.main.head;
    if (tr.docChanged && ranges.length > 0) {
      ranges = ranges
        .map((r) => ({
          ...r,
          from: tr.changes.mapPos(r.from, 1),
          to: tr.changes.mapPos(r.to, -1),
        }))
        .filter((r) => r.from < r.to);
      foldOverrides = {};
    }
    for (const e of tr.effects) {
      if (e.is(setDiffRanges)) {
        ranges = e.value;
        foldOverrides = {};
      } else if (e.is(setActiveDiffId)) {
        activeId = e.value;
      } else if (e.is(setFadeModeEffect)) {
        fadeMode = e.value;
      } else if (e.is(setFoldEnabledEffect)) {
        foldEnabled = e.value;
        if (!foldEnabled) foldOverrides = {};
      } else if (e.is(toggleFoldKeyEffect)) {
        const cur = foldOverrides[e.value] ?? true;
        foldOverrides = { ...foldOverrides, [e.value]: !cur };
      } else if (e.is(setAllFoldsCollapsedEffect)) {
        const folds = computeFoldRanges(tr.state, ranges);
        const next: Record<string, boolean> = {};
        for (const f of folds) next[f.key] = e.value;
        foldOverrides = next;
      } else if (e.is(setEditorLangEffect)) {
        lang = e.value;
      }
    }
    return { ranges, activeId, fadeMode, foldEnabled, foldOverrides, lang, caret };
  },
  provide: (f) =>
    EditorView.decorations.compute([f], (state) => buildDecorations(state, state.field(f))),
});

function buildWsDecorations(view: EditorView): DecorationSet {
  const ds = view.state.field(diffField);
  const doc = view.state.doc;
  const ranges: Array<{ from: number; to: number; deco: Decoration }> = [];

  const sortedDiffs = [...ds.ranges]
    .filter((r) => r.from < r.to)
    .sort((a, b) => a.from - b.from || a.to - b.to);
  let diffIdx = 0;
  const isInsideDiff = (pos: number): boolean => {
    while (diffIdx < sortedDiffs.length && sortedDiffs[diffIdx].to <= pos) diffIdx++;
    return diffIdx < sortedDiffs.length && sortedDiffs[diffIdx].from <= pos;
  };

  const folds = ds.foldEnabled ? computeFoldRanges(view.state, ds.ranges) : [];
  const caret = view.state.selection.main.head;
  const collapsedFolds = folds.filter((f) => {
    const cursorInside = caret >= f.from && caret <= f.to;
    return !cursorInside && (ds.foldOverrides[f.key] ?? true);
  });

  for (const { from, to } of view.visibleRanges) {
    let line = doc.lineAt(from);
    while (line.from <= to) {
      const text = line.text;
      for (let i = 0; i < text.length; i++) {
        const pos = line.from + i;
        if (isInsideDiff(pos)) continue;
        const ch = text[i];
        if (ch === ' ') {
          ranges.push({
            from: pos,
            to: pos + 1,
            deco: Decoration.replace({ widget: new WsReplaceWidget('·', 'cm-ws-space') }),
          });
        } else if (ch === '\u{3000}') {
          ranges.push({
            from: pos,
            to: pos + 1,
            deco: Decoration.replace({ widget: new WsReplaceWidget('□', 'cm-ws-fullspace') }),
          });
        } else if (ch === '\t') {
          ranges.push({
            from: pos,
            to: pos + 1,
            deco: Decoration.replace({ widget: new WsReplaceWidget('→', 'cm-ws-tab') }),
          });
        }
      }
      if (line.to < doc.length) {
        ranges.push({
          from: line.to,
          to: line.to,
          deco: Decoration.widget({ side: 1, widget: new EolGlyphWidget() }),
        });
      }
      if (line.to >= doc.length) break;
      line = doc.lineAt(line.to + 1);
    }
  }

  const filtered =
    collapsedFolds.length > 0
      ? ranges.filter((r) => !collapsedFolds.some((f) => r.from >= f.from && r.to <= f.to))
      : ranges;

  return Decoration.set(
    filtered.map((x) => x.deco.range(x.from, x.to)),
    true
  );
}

const wsPlugin = ViewPlugin.fromClass(
  class {
    decorations: DecorationSet;
    constructor(view: EditorView) {
      this.decorations = buildWsDecorations(view);
    }
    update(update: ViewUpdate) {
      if (
        update.docChanged ||
        update.viewportChanged ||
        update.selectionSet ||
        update.transactions.some((tr) =>
          tr.effects.some(
            (e) =>
              e.is(setFoldEnabledEffect) ||
              e.is(toggleFoldKeyEffect) ||
              e.is(setAllFoldsCollapsedEffect) ||
              e.is(setDiffRanges)
          )
        )
      ) {
        this.decorations = buildWsDecorations(update.view);
      }
    }
  },
  { decorations: (v) => v.decorations }
);

const baseTheme = EditorView.theme({
  '&': {
    height: '100%',
    fontSize: 'var(--editor-font-size, 16px)',
    backgroundColor: '#fff',
    border: '1px solid #d0d7de',
    borderRadius: '6px',
  },
  '.cm-scroller': {
    fontFamily:
      '"Noto Sans CJK SC", "Noto Sans JP", "Microsoft YaHei", "Yu Gothic UI", "Segoe UI", ui-monospace, monospace',
    lineHeight: '1.75',
    overflow: 'auto',
  },
  '.cm-content': { padding: '10px 0' },
});

const placeholderComps = new WeakMap<EditorView, Compartment>();
const wsComps = new WeakMap<EditorView, Compartment>();

export interface CreateEditorOpts {
  parent: HTMLElement;
  placeholderText: string;
  showWs?: boolean;
  onDocChange: () => void;
}

export function createChauEditor(opts: CreateEditorOpts): EditorView {
  const phComp = new Compartment();
  const wsComp = new Compartment();

  const view = new EditorView({
    state: EditorState.create({
      doc: '',
      extensions: [
        lineNumbers(),
        history(),
        keymap.of([...defaultKeymap, ...historyKeymap]),
        EditorView.lineWrapping,
        phComp.of(placeholder(opts.placeholderText)),
        wsComp.of(opts.showWs ? wsPlugin : []),
        diffField,
        baseTheme,
        EditorView.updateListener.of((u) => {
          if (u.docChanged) opts.onDocChange();
        }),
      ],
    }),
    parent: opts.parent,
  });

  placeholderComps.set(view, phComp);
  wsComps.set(view, wsComp);
  return view;
}

export function setEditorPlaceholder(view: EditorView, text: string): void {
  const comp = placeholderComps.get(view);
  if (comp) view.dispatch({ effects: comp.reconfigure(placeholder(text)) });
}

export function setEditorShowWs(view: EditorView, show: boolean): void {
  const comp = wsComps.get(view);
  if (comp) view.dispatch({ effects: comp.reconfigure(show ? wsPlugin : []) });
}

export function focusDiffInView(view: EditorView, targetId: number, pos?: number): void {
  const effects: Parameters<EditorView['dispatch']>[0]['effects'] = [setActiveDiffId.of(targetId)];
  if (pos !== undefined) {
    const clamped = Math.max(0, Math.min(pos, view.state.doc.length));
    effects.push(EditorView.scrollIntoView(clamped, { y: 'center' }));
  }
  view.dispatch({ effects });
}

export function cutPrefix(view: EditorView, cutTo: number): number {
  const clamped = Math.max(0, Math.min(cutTo, view.state.doc.length));
  if (clamped === 0) return 0;
  view.dispatch({
    changes: { from: 0, to: clamped, insert: '' },
    selection: { anchor: 0 },
    scrollIntoView: true,
  });
  return clamped;
}
