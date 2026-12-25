import { invoke } from '@tauri-apps/api/core';
import {
  createChauEditor,
  cutPrefix,
  focusDiffInView,
  type RangeSpan,
  setActiveDiffId,
  setDiffRanges,
  setEditorPlaceholder,
  setEditorShowWs,
} from './editor';
import { getLang, type Lang, onLangChange, setLang, t } from './i18n';

interface DiffResult {
  reqId: number;
  rangesA: RangeSpan[];
  rangesB: RangeSpan[];
  diffCount: number;
  ms: number;
}

const LARGE_TEXT_LIMIT = 200_000;
const DEBOUNCE_MS = 450;

let latestReqId = 0;
let editTimer: number | undefined;
let diffIds: number[] = [];
let diffMapA = new Map<number, number>();
let diffMapB = new Map<number, number>();
let lastRangesA: RangeSpan[] = [];
let curIdx = -1;
let lastMs: number | null = null;
let lastErrorKey: 'errUnknown' | 'errIpc' | null = null;
let lastCutCount: number | null = null;

const runBtn = document.getElementById('runBtn') as HTMLButtonElement;
const prevBtn = document.getElementById('prevBtn') as HTMLButtonElement;
const nextBtn = document.getElementById('nextBtn') as HTMLButtonElement;
const cutMatchedBtn = document.getElementById('cutMatchedBtn') as HTMLButtonElement;
const ignAllSpace = document.getElementById('ignAllSpace') as HTMLInputElement;
const ignBlank = document.getElementById('ignBlank') as HTMLInputElement;
const fwMode = document.getElementById('fwMode') as HTMLSelectElement;
const showWs = document.getElementById('showWs') as HTMLInputElement;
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

function scheduleDiff(): void {
  latestReqId++;
  window.clearTimeout(editTimer);

  const totalLen = viewA.state.doc.length + viewB.state.doc.length;
  if (totalLen > LARGE_TEXT_LIMIT) {
    statusEl.textContent = t('statusLargeText', { limit: LARGE_TEXT_LIMIT });
    return;
  }

  editTimer = window.setTimeout(() => {
    void runDiff();
  }, DEBOUNCE_MS);
}

function indexDiffs(res: DiffResult): void {
  diffMapA = new Map();
  diffMapB = new Map();
  lastRangesA = res.rangesA;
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
    statusEl.textContent = t(lastErrorKey);
    return;
  }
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

  focusDiffInView(viewA, targetId, diffMapA.get(targetId));
  focusDiffInView(viewB, targetId, diffMapB.get(targetId));

  updateStatusText();
}

/**
 * 一键切除已匹配前段（严格使用原文 UTF-16 offset）：
 * 1. 若 A 框存在有效光标位置（> 0），优先按光标位置切除；
 * 2. 否则，若存在差异区间，按 A 框第一个差异块的起始偏移切除（保留待处理内容）。
 */
function handleCutMatched(): void {
  const cursorPos = viewA.state.selection.main.head;
  let cutPos = 0;

  if (cursorPos > 0) {
    cutPos = cursorPos;
  } else if (lastRangesA.length > 0) {
    cutPos = lastRangesA[0].from;
  }

  lastCutCount = cutPrefix(viewA, cutPos);
  updateStatusText();
}

async function runDiff(): Promise<void> {
  const reqId = ++latestReqId;
  lastErrorKey = null;
  lastCutCount = null;
  runBtn.disabled = true;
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
    indexDiffs(res);

    viewA.dispatch({
      effects: [setDiffRanges.of(res.rangesA), setActiveDiffId.of(null)],
    });
    viewB.dispatch({
      effects: [setDiffRanges.of(res.rangesB), setActiveDiffId.of(null)],
    });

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
  runBtn.textContent = t('runBtn');
  prevBtn.textContent = t('prevBtn');
  nextBtn.textContent = t('nextBtn');
  cutMatchedBtn.textContent = t('cutMatchedBtn');
  cutMatchedBtn.title = t('cutMatchedTip');

  document.querySelectorAll<HTMLElement>('[data-i18n]').forEach((el) => {
    const key = el.dataset.i18n as Parameters<typeof t>[0];
    el.textContent = t(key);
  });

  setEditorPlaceholder(viewA, t('placeholderA'));
  setEditorPlaceholder(viewB, t('placeholderB'));
  updateStatusText();
}

runBtn.addEventListener('click', () => void runDiff());
prevBtn.addEventListener('click', () => focusDiff(curIdx - 1));
nextBtn.addEventListener('click', () => focusDiff(curIdx + 1));
cutMatchedBtn.addEventListener('click', handleCutMatched);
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
onLangChange(() => applyI18n());
applyI18n();