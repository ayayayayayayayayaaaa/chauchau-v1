import { Compartment, EditorState, StateEffect, StateField } from '@codemirror/state';
import {
  Decoration,
  type DecorationSet,
  EditorView,
  highlightWhitespace,
  keymap,
  lineNumbers,
  placeholder,
} from '@codemirror/view';
import { defaultKeymap, history, historyKeymap } from '@codemirror/commands';

export interface RangeSpan {
  from: number;
  to: number;
  kind: 'del' | 'ins';
  diffId: number;
}

export const setDiffRanges = StateEffect.define<RangeSpan[]>();
export const setActiveDiffId = StateEffect.define<number | null>();

const delMark = Decoration.mark({ class: 'cm-diff-del' });
const insMark = Decoration.mark({ class: 'cm-diff-ins' });
const delHitMark = Decoration.mark({ class: 'cm-diff-del cm-diff-hit' });
const insHitMark = Decoration.mark({ class: 'cm-diff-ins cm-diff-hit' });

interface DiffState {
  ranges: RangeSpan[];
  activeId: number | null;
}

function buildDecorations(docLen: number, state: DiffState): DecorationSet {
  const marks = [];
  for (const r of state.ranges) {
    const from = Math.max(0, Math.min(r.from, docLen));
    const to = Math.max(0, Math.min(r.to, docLen));
    if (from >= to) continue;

    const isHit = state.activeId !== null && r.diffId === state.activeId;
    const deco =
      r.kind === 'del'
        ? isHit ? delHitMark : delMark
        : isHit ? insHitMark : insMark;
    marks.push(deco.range(from, to));
  }
  return Decoration.set(marks, true);
}

const diffField = StateField.define<DiffState>({
  create: () => ({ ranges: [], activeId: null }),
  update(value, tr) {
    let { ranges, activeId } = value;
    if (tr.docChanged && ranges.length > 0) {
      ranges = ranges
        .map((r) => ({
          ...r,
          from: tr.changes.mapPos(r.from, 1),
          to: tr.changes.mapPos(r.to, -1),
        }))
        .filter((r) => r.from < r.to);
    }
    for (const e of tr.effects) {
      if (e.is(setDiffRanges)) {
        ranges = e.value;
      } else if (e.is(setActiveDiffId)) {
        activeId = e.value;
      }
    }
    return { ranges, activeId };
  },
  provide: (f) =>
    EditorView.decorations.compute([f], (state) =>
      buildDecorations(state.doc.length, state.field(f))
    ),
});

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
  '.cm-content': {
    padding: '10px 0',
  },
  '.cm-diff-del': {
    backgroundColor: '#ffebe9',
    color: '#82071e',
    textDecoration: 'line-through',
    borderRadius: '2px',
  },
  '.cm-diff-ins': {
    backgroundColor: '#dafbe1',
    color: '#116329',
    borderRadius: '2px',
  },
  '.cm-diff-hit': {
    outline: '2px solid #0969da',
    borderRadius: '2px',
  },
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
        wsComp.of(opts.showWs ? highlightWhitespace() : []),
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
  if (!comp) return;
  view.dispatch({
    effects: comp.reconfigure(placeholder(text)),
  });
}

export function setEditorShowWs(view: EditorView, show: boolean): void {
  const comp = wsComps.get(view);
  if (!comp) return;
  view.dispatch({
    effects: comp.reconfigure(show ? highlightWhitespace() : []),
  });
}

export function focusDiffInView(view: EditorView, targetId: number, pos?: number): void {
  if (pos !== undefined) {
    const clamped = Math.max(0, Math.min(pos, view.state.doc.length));
    view.dispatch({
      effects: [
        setActiveDiffId.of(targetId),
        EditorView.scrollIntoView(clamped, { y: 'center' }),
      ],
    });
  } else {
    view.dispatch({
      effects: setActiveDiffId.of(targetId),
    });
  }
}

/** 从头部切掉指定原文 UTF-16 偏移之前的内容，完整支持 Ctrl+Z 撤销 */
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