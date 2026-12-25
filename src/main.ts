import { invoke } from '@tauri-apps/api/core';
import type { EditorView } from '@codemirror/view';
import {
  createChauEditor,
  cutPrefix,
  type FadeMode,
  focusDiffInView,
  type RangeSpan,
  setActiveDiffId,
  setAllFoldsCollapsedEffect,
  setDiffRanges,
  setEditorLangEffect,
  setEditorPlaceholder,
  setEditorShowWs,
  setFadeModeEffect,
  setFoldEnabledEffect,
} from './editor';
import { getLang, type Lang, onLangChange, setLang, t } from './i18n';

interface DiffResult {
  reqId: number;
  rangesA: RangeSpan[];
  rangesB: RangeSpan[];
  diffCount: number;
  ms: number;
  cutPosA: number | null;
}

const LARGE_TEXT_LIMIT = 200_000;
const DEBOUNCE_MS = 450;

let latestReqId = 0;
let editTimer: number | undefined;
let suppressNextAutoDiff = false;

let diffIds: number[] = [];
let diffMapA = new Map<number, number>();
let diffMapB = new Map<number, number>();
let lastCutPosA: number | null = null;
let curIdx = -1;
let lastMs: number | null = null;
let lastErrorKey: 'errUnknown' | 'errIpc' | null = null;
let lastCutCount: number | null = null;

let fadeMode: FadeMode = 0;
let foldEnabled = false;
let lockingScroll = false;

const runBtn = document.getElementById('runBtn') as HTMLButtonElement;
const prevBtn = document.getElementById('prevBtn') as HTMLButtonElement;
const nextBtn = document.getElementById('nextBtn') as HTMLButtonElement;
const cutMatchedBtn = document.getElementById('cutMatchedBtn') as HTMLButtonElement;
const fadeBtn = document.getElementById('fadeBtn') as HTMLButtonElement;
const foldBtn = document.getElementById('foldBtn') as HTMLButtonElement;
const expandAllBtn = document.getElementById('expandAllBtn') as HTMLButtonElement;
const collapseAllBtn = document.getElementById('collapseAllBtn') as HTMLButtonElement;

const settingsToggleBtn = document.getElementById('settingsToggleBtn') as HTMLButtonElement | null;
const settingsDrawer = document.getElementById('settingsDrawer') as HTMLElement | null;
const statusDot = document.getElementById('statusDot') as HTMLElement | null;

const ignAllSpace = document.getElementById('ignAllSpace') as HTMLInputElement;
const ignBlank = document.getElementById('ignBlank') as HTMLInputElement;
const fwMode = document.getElementById('fwMode') as HTMLSelectElement;
const showWs = document.getElementById('showWs') as HTMLInputElement;
const syncScroll = document.getElementById('syncScroll') as HTMLInputElement | null;
const fontSizeSel = document.getElementById('outFontSize') as HTMLSelectElement;
const langSel = document.getElementById('langSel') as HTMLSelectElement;
const statusEl = document.getElementById('status') as HTMLElement;

const viewA = createChauEditor({
  parent: document.getElementById('editorA')!,
  placeholderText: t('placeholderA'),
  showWs: showWs.checked,
  onDocChange: scheduleDiff,
});
const viewB = createChauEditor({
  parent: document.getElementById('editorB')!,
  placeholderText: t('placeholderB'),
  showWs: showWs.checked,
  onDocChange: scheduleDiff,
});

function setBtnLabel(btn: HTMLButtonElement | null, text: string): void {
  if (!btn) return;
  const span = btn.querySelector('span');
  if (span) {
    span.textContent = text;
  } else {
    btn.textContent = text;
  }
}

function setStatusState(state: 'ready' | 'running' | 'error'): void {
  if (!statusDot) return;
  statusDot.classList.remove('is-ready', 'is-running', 'is-error');
  statusDot.classList.add(`is-${state}`);
}

function bindScrollSync(a: EditorView, b: EditorView): void {
  const sync = (src: HTMLElement, dst: HTMLElement) => {
    src.addEventListener('scroll', () => {
      if (!syncScroll?.checked || lockingScroll) return;
      lockingScroll = true;
      const srcMax = Math.max(1, src.scrollHeight - src.clientHeight);
      const dstMax = Math.max(1, dst.scrollHeight - dst.clientHeight);
      const ratio = src.scrollTop / srcMax;
      dst.scrollTop = ratio * dstMax;
      requestAnimationFrame(() => {
        lockingScroll = false;
      });
    });
  };
  sync(a.scrollDOM, b.scrollDOM);
  sync(b.scrollDOM, a.scrollDOM);
}

bindScrollSync(viewA, viewB);

function scheduleDiff(): void {
  window.clearTimeout(editTimer);
  if (suppressNextAutoDiff) {
    suppressNextAutoDiff = false;
    return;
  }
  latestReqId++;

  const totalLen = viewA.state.doc.length + viewB.state.doc.length;
  if (totalLen > LARGE_TEXT_LIMIT) {
    setStatusState('ready');
    statusEl.textContent = t('statusLargeText', { limit: LARGE_TEXT_LIMIT });
    return;
  }

  editTimer = window.setTimeout(() => void runDiff(), DEBOUNCE_MS);
}

function indexDiffs(res: DiffResult): void {
  diffMapA = new Map();
  diffMapB = new Map();
  const idSet = new Set<number>();

  for (const r of res.rangesA) {
    idSet.add(r.diffId);
    if (!diffMapA.has(r.diffId)) diffMapA.set(r.diffId, r.from);
  }
  for (const r of res.rangesB) {
    idSet.add(r.diffId);
    if (!diffMapB.has(r.diffId)) diffMapB.set(r.diffId, r.from);
  }
  diffIds = [...idSet].sort((a, b) => a - b);
  curIdx = -1;
}

function updateStatusText(): void {
  if (lastErrorKey) {
    setStatusState('error');
    statusEl.textContent = t(lastErrorKey);
    return;
  }
  setStatusState('ready');
  if (lastCutCount !== null) {
    statusEl.textContent =
      lastCutCount > 0
        ? t('statusCutDone', { chars: lastCutCount })
        : t('statusCutNone');
    return;
  }
  if (curIdx >= 0 && diffIds.length > 0) {
    statusEl.textContent = t('statusDiffIndex', {
      cur: curIdx + 1,
      total: diffIds.length,
    });
    return;
  }
  if (lastMs !== null) {
    statusEl.textContent =
      diffIds.length === 0
        ? t('statusNoDiff', { ms: lastMs })
        : t('statusDone', { ms: lastMs, count: diffIds.length });
    return;
  }
  statusEl.textContent = t('statusReady');
}

function focusDiff(idx: number): void {
  if (diffIds.length === 0) return;
  lastCutCount = null;
  curIdx = (idx + diffIds.length) % diffIds.length;
  const targetId = diffIds[curIdx];

  lockingScroll = true;
  focusDiffInView(viewA, targetId, diffMapA.get(targetId));
  focusDiffInView(viewB, targetId, diffMapB.get(targetId));
  requestAnimationFrame(() => {
    lockingScroll = false;
  });

  updateStatusText();
}

function handleCutMatched(): void {
  if (lastCutPosA === null || lastCutPosA <= 0) {
    lastCutCount = 0;
    updateStatusText();
    return;
  }

  latestReqId++;
  window.clearTimeout(editTimer);
  suppressNextAutoDiff = true;

  lastCutCount = cutPrefix(viewA, lastCutPosA);

  lastCutPosA = null;
  diffIds = [];
  diffMapA.clear();
  diffMapB.clear();
  curIdx = -1;

  viewA.dispatch({ effects: [setDiffRanges.of([]), setActiveDiffId.of(null)] });
  updateStatusText();
}

async function runDiff(): Promise<void> {
  const reqId = ++latestReqId;
  lastErrorKey = null;
  lastCutCount = null;
  runBtn.disabled = true;
  setStatusState('running');
  statusEl.textContent = t('statusRunning');

  try {
    const a = viewA.state.doc.toString();
    const b = viewB.state.doc.toString();

    const res = await invoke<DiffResult>('run_diff', {
      reqId,
      a,
      b,
      opts: {
        ignAllSpace: ignAllSpace.checked,
        ignBlank: ignBlank.checked,
        fwMode: fwMode.value,
      },
    });

    if (res.reqId !== latestReqId) return;

    lastMs = res.ms;
    lastCutPosA = res.cutPosA ?? null;
    indexDiffs(res);

    viewA.dispatch({ effects: [setDiffRanges.of(res.rangesA), setActiveDiffId.of(null)] });
    viewB.dispatch({ effects: [setDiffRanges.of(res.rangesB), setActiveDiffId.of(null)] });

    if (diffIds.length > 0) {
      focusDiff(0);
    } else {
      updateStatusText();
    }
  } catch {
    if (reqId !== latestReqId) return;
    lastErrorKey = 'errIpc';
    updateStatusText();
  } finally {
    if (reqId === latestReqId) runBtn.disabled = false;
  }
}

function applyI18n(): void {
  document.title = t('appTitle');
  setBtnLabel(runBtn, t('runBtn'));
  setBtnLabel(prevBtn, t('prevBtn'));
  setBtnLabel(nextBtn, t('nextBtn'));
  setBtnLabel(cutMatchedBtn, t('cutMatchedBtn'));
  cutMatchedBtn.title = t('cutMatchedTip');

  setBtnLabel(
    fadeBtn,
    fadeMode === 0 ? t('fadeBtn0') : fadeMode === 1 ? t('fadeBtn1') : t('fadeBtn2')
  );
  fadeBtn.title = t('fadeTip');

  setBtnLabel(foldBtn, t('foldBtn'));
  foldBtn.setAttribute('aria-pressed', String(foldEnabled));
  setBtnLabel(expandAllBtn, t('expandAllBtn'));
  setBtnLabel(collapseAllBtn, t('collapseAllBtn'));

  document.querySelectorAll<HTMLElement>('[data-i18n]').forEach((el) => {
    const key = el.dataset.i18n as Parameters<typeof t>[0];
    el.textContent = t(key);
  });

  setEditorPlaceholder(viewA, t('placeholderA'));
  setEditorPlaceholder(viewB, t('placeholderB'));
  updateStatusText();
}

if (settingsToggleBtn && settingsDrawer) {
  settingsToggleBtn.addEventListener('click', () => {
    const open = settingsDrawer.classList.toggle('is-open');
    settingsToggleBtn.setAttribute('aria-expanded', String(open));
  });
}

runBtn.addEventListener('click', () => void runDiff());
prevBtn.addEventListener('click', () => focusDiff(curIdx - 1));
nextBtn.addEventListener('click', () => focusDiff(curIdx + 1));
cutMatchedBtn.addEventListener('click', handleCutMatched);

fadeBtn.addEventListener('click', () => {
  fadeMode = ((fadeMode + 1) % 3) as FadeMode;
  viewA.dispatch({ effects: setFadeModeEffect.of(fadeMode) });
  viewB.dispatch({ effects: setFadeModeEffect.of(fadeMode) });
  applyI18n();
});

foldBtn.addEventListener('click', () => {
  foldEnabled = !foldEnabled;
  foldBtn.setAttribute('aria-pressed', String(foldEnabled));
  setBtnLabel(foldBtn, t('foldBtn'));
  viewA.dispatch({ effects: setFoldEnabledEffect.of(foldEnabled) });
  viewB.dispatch({ effects: setFoldEnabledEffect.of(foldEnabled) });
});

expandAllBtn.addEventListener('click', () => {
  foldEnabled = true;
  foldBtn.setAttribute('aria-pressed', 'true');
  setBtnLabel(foldBtn, t('foldBtn'));
  viewA.dispatch({ effects: [setFoldEnabledEffect.of(true), setAllFoldsCollapsedEffect.of(false)] });
  viewB.dispatch({ effects: [setFoldEnabledEffect.of(true), setAllFoldsCollapsedEffect.of(false)] });
});

collapseAllBtn.addEventListener('click', () => {
  foldEnabled = true;
  foldBtn.setAttribute('aria-pressed', 'true');
  setBtnLabel(foldBtn, t('foldBtn'));
  viewA.dispatch({ effects: [setFoldEnabledEffect.of(true), setAllFoldsCollapsedEffect.of(true)] });
  viewB.dispatch({ effects: [setFoldEnabledEffect.of(true), setAllFoldsCollapsedEffect.of(true)] });
});

ignAllSpace.addEventListener('change', () => void runDiff());
ignBlank.addEventListener('change', () => void runDiff());
fwMode.addEventListener('change', () => void runDiff());

showWs.addEventListener('change', () => {
  setEditorShowWs(viewA, showWs.checked);
  setEditorShowWs(viewB, showWs.checked);
});

fontSizeSel.addEventListener('change', () => {
  document.documentElement.style.setProperty('--editor-font-size', `${fontSizeSel.value}px`);
});

langSel.value = getLang();
langSel.addEventListener('change', () => {
  setLang(langSel.value as Lang);
});
onLangChange((lang) => {
  viewA.dispatch({ effects: setEditorLangEffect.of(lang) });
  viewB.dispatch({ effects: setEditorLangEffect.of(lang) });
  applyI18n();
});
applyI18n();
