'use strict';

const ZOOM_STEP = 1.1;
const MIN_ZOOM = 0.1;
const MAX_ZOOM = 12;
const BUNDLED_DEFAULT_IMAGE = 'pyramid-source.png';
const CLIPBOARD_FALLBACK_POLL_MS = 5000;
// If a drain has been "in flight" longer than this, its await was almost certainly frozen by a
// WebView2 suspend / sleep-wake and will never settle; the guard is treated as stale so a new
// drain can proceed. Must comfortably exceed any real drain (a single fast IPC round-trip).
const DRAIN_STUCK_MS = 8000;
// Number of distinct abstract-shape styles to cycle tiles through. Anchors themselves
// are unlimited; this only controls the visual variety of the generated shapes.
const ANCHOR_SHAPE_VARIANTS = 6;
const DEFAULT_ANCHOR_COUNT = 6;
// Anchors are unlimited, but only this many may be active (shown in the column) at once.
const MAX_ACTIVE_ANCHORS = 6;
// The history grid shows 6 rows at a time and scrolls to the rest; the user picks how many
// columns (1-5). When the anchor column is showing, it eats one column's worth of width, so the
// effective column count drops by 1, floored at 1 (see effectiveHistoryColumns).
const HISTORY_ROWS = 6;
const HISTORY_COLUMNS_MIN = 1;
const HISTORY_COLUMNS_MAX = 5;
const HISTORY_COLUMNS_DEFAULT = 3;
// Max items ever retained in state.history, all of them reachable by scrolling.
const HISTORY_LIMIT = HISTORY_COLUMNS_MAX * HISTORY_ROWS;
// History-thumbnail "fill bias": each nudge shifts the cover crop by 1px of the source image,
// computed per thumbnail (see applyThumbBias). The amount is stored in source-image pixels and
// clamped per image to its available crop room. Press-and-hold auto-repeats since 1px is tiny.
const PREVIEW_BIAS_MAX = 4000;
const PREVIEW_BIAS_HOLD_DELAY_MS = 280;
const PREVIEW_BIAS_REPEAT_MS = 1000 / 30;
// Portrait "focus on face" auto-bias (mirrors super-image-viewer): images meaningfully taller
// than their cell get their cover crop panned up toward the top, where faces usually sit.
const PORTRAIT_MIN_ASPECT = 1.02;
const PORTRAIT_FACE_SAFE_PAN = 0.78;
// Size a clicked-open floating image window opens at: 0 = "Default" (fit a comfortable share of
// the monitor), 25..100 = that percent of the image's true size, where 100 is "True size". The
// slider steps in 25s; the Rust side (open_image_window) does the actual sizing math.
const OPENED_IMAGE_SIZE_DEFAULT = 0;
const OPENED_IMAGE_SIZE_MIN_PERCENT = 25;
const OPENED_IMAGE_SIZE_MAX_PERCENT = 100;
// Cap on how much of the monitor (per dimension) an image window may cover when it OPENS, on top
// of the size above. 100 = no cap. Mirrors OPENED_IMAGE_SCREEN_CAP_* in lib.rs.
const OPENED_IMAGE_SCREEN_CAP_MIN = 20;
const OPENED_IMAGE_SCREEN_CAP_MAX = 100;
const OPENED_IMAGE_SCREEN_CAP_DEFAULT = 45;
// A copied text item can be megabytes (a whole file, a build log). The item keeps all of it (up to
// the backend's 4 MB cap) — copying it back must be lossless — but the DOM only ever needs enough to fill a small grid
// cell, a tooltip, or a displayer. Handing the full payload to any of those costs layout time
// and memory for characters nobody can read: a 4 MB item measured ~165ms of layout per tile,
// and `title` hands the whole string to the OS tooltip.
const PREVIEW_TEXT_MAX = 2000;
const TOOLTIP_TEXT_MAX = 400;
// Tile text steps up in size when there is little of it. Mirrored by .text-large / .text-medium
// in styles.css; line heights are in px there so whole lines can be counted here.
const TILE_TEXT_LARGE_MAX = 28;
const TILE_TEXT_MEDIUM_MAX = 80;
const TILE_LINE_HEIGHTS = { large: 23, medium: 18, small: 15 };
const TILE_TEXT_MARGIN_Y = 5;
// Thumbnails used to fit in a 360px box, and saved fill-bias amounts were tuned against that.
const BIAS_REFERENCE_EDGE = 360;
const DISPLAYER_TEXT_MAX = 50000;
// Anchor emoji are capped by CODE POINT, not by UTF-16 unit: slicing mid-surrogate leaves a
// lone half that renders as a replacement glyph and gets persisted that way.
const ANCHOR_EMOJI_MAX_CODE_POINTS = 8;
// What the backend puts after a text it had to cut (truncate_clipboard_text in lib.rs).
const TEXT_CUT_MARK = '\n… (truncated)';
// A message about something gone wrong stays long enough to be read.
const PROBLEM_TOAST_MS = 9000;

function clamp(value, min, max) {
  return Math.min(max, Math.max(min, value));
}

// Shorten for display only — never for what gets copied back.
function excerpt(text, limit) {
  if (!text) return '';
  return text.length > limit ? `${text.slice(0, limit)}…` : text;
}

// What a tile shows of a text item: no blank lines or trailing space eating its few rows.
function tileText(item) {
  return excerpt(item.text, PREVIEW_TEXT_MAX).replace(/^(?:[^\S\n]*\n)+/, '').trimEnd();
}

function timeAgo(timestamp) {
  const minutes = Math.floor((Date.now() - Number(timestamp)) / 60000);
  if (!Number.isFinite(minutes)) return '';
  if (minutes < 1) return 'just now';
  if (minutes < 60) return `${minutes} min ago`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours} h ago`;
  const days = Math.floor(hours / 24);
  return `${days} day${days === 1 ? '' : 's'} ago`;
}

function pixelSize(item) {
  return item.kind === 'image' && item.width && item.height ? `${item.width} × ${item.height} px` : '';
}

// Truncate by code point so an emoji is never cut in half. `String.prototype.slice` counts
// UTF-16 units, so slicing 👨 (2 units) at an odd boundary yields a lone surrogate.
function trimToCodePoints(value, max) {
  if (typeof value !== 'string') return '';
  const points = [...value];
  return points.length > max ? points.slice(0, max).join('') : value;
}

const els = {
  body: document.body,
  titleDrag: document.getElementById('title-drag'),
  hiddenDragStrip: document.getElementById('hidden-drag-strip'),
  toolbar: document.getElementById('toolbar'),
  btnDisplayers: document.getElementById('btn-displayers'),
  btnDual: document.getElementById('btn-dual'),
  btnMirror: document.getElementById('btn-mirror'),
  btnTopbar: document.getElementById('btn-topbar'),
  btnSettings: document.getElementById('btn-settings'),
  btnSettingsClose: document.getElementById('btn-settings-close'),
  btnMinimize: document.getElementById('btn-minimize'),
  btnClose: document.getElementById('btn-close'),
  settingsPanel: document.getElementById('settings-panel'),
  settingDisplayersEnabled: document.getElementById('setting-displayers-enabled'),
  settingDualDisplayers: document.getElementById('setting-dual-displayers'),
  settingMirrorUi: document.getElementById('setting-mirror-ui'),
  settingHideTopbarStartup: document.getElementById('setting-hide-topbar-startup'),
  settingRememberWindowPosition: document.getElementById('setting-remember-window-position'),
  settingExpandBorderlessEdges: document.getElementById('setting-expand-borderless-edges'),
  settingHideWindowBorder: document.getElementById('setting-hide-window-border'),
  settingAttentionAnchors: document.getElementById('setting-attention-anchors'),
  settingThumbnailFill: document.getElementById('setting-thumbnail-fill'),
  settingPortraitTopBias: document.getElementById('setting-portrait-top-bias'),
  historyColumnsControl: document.getElementById('history-columns-control'),
  settingOpenedImageSize: document.getElementById('setting-opened-image-size'),
  openedImageSizeValue: document.getElementById('opened-image-size-value'),
  settingOpenedImageScreenCap: document.getElementById('setting-opened-image-screen-cap'),
  openedImageScreenCapValue: document.getElementById('opened-image-screen-cap-value'),
  previewBiasControl: document.getElementById('preview-bias-control'),
  previewBiasLetter: document.getElementById('preview-bias-letter'),
  previewBiasValue: document.getElementById('preview-bias-value'),
  btnSaveDefaultPosition: document.getElementById('btn-save-default-position'),
  defaultPositionNote: document.getElementById('default-position-note'),
  btnAttentionAnchors: document.getElementById('btn-attention-anchors'),
  displayers: document.getElementById('displayers'),
  historyPanel: document.getElementById('history-panel'),
  historyGrid: document.getElementById('history-grid'),
  anchorColumn: document.getElementById('anchor-column'),
  anchorGrid: document.getElementById('anchor-grid'),
  btnClear: document.getElementById('btn-clear'),
  btnCoverItems: document.getElementById('btn-cover-items'),
  btnClearAnchors: document.getElementById('btn-clear-anchors'),
  contextMenu: document.getElementById('context-menu'),
  imagePicker: document.getElementById('image-picker'),
  imagePickerPanel: document.getElementById('image-picker-panel'),
  imagePickerGrid: document.getElementById('image-picker-grid'),
  imagePickerTarget: document.getElementById('image-picker-target'),
  btnAddDefaultImage: document.getElementById('btn-add-default-image'),
  btnPasteDefaultImage: document.getElementById('btn-paste-default-image'),
  btnImagePickerClose: document.getElementById('btn-image-picker-close'),
  anchorManager: document.getElementById('anchor-manager'),
  anchorManagerList: document.getElementById('anchor-manager-list'),
  anchorManagerCount: document.getElementById('anchor-manager-count'),
  btnAddAnchor: document.getElementById('btn-add-anchor'),
  btnClearActiveAnchors: document.getElementById('btn-clear-active-anchors'),
  btnAnchorManagerClose: document.getElementById('btn-anchor-manager-close'),
  toast: document.getElementById('toast'),
};

const state = {
  settings: null,
  settingsLoaded: false, // false: what is in `settings` is made up, and must never be saved
  history: [],
  selectedId: null,
  selectedItemSnapshot: null,
  selectedAnchorId: null,
  focusedAnchorIndex: 0,
  settingsOpen: false,
  imagePickerOpen: false,
  anchorManagerOpen: false,
  imagePickerIndex: 0,
  displayers: [],
  pollTimer: null,
  clipboardUnlisten: null,
  onClipboard: null, // fingerprint of the item last put on the clipboard, here or elsewhere
  drainInFlight: false,
  drainAgain: false,
  drainStartedAt: 0,
  saveWindowTimer: null,
  anchorSaveTimer: null,
  hiddenHistorySaveTimer: null,
  shownFilesTimer: null,
  toastTimer: null,
  previewBiasSaveTimer: null,
  previewBiasHoldTimer: null,
  previewBiasRepeatTimer: null,
};

function defaultAttentionAnchors() {
  return Array.from({ length: DEFAULT_ANCHOR_COUNT }, (_, index) => ({
    id: `anchor-${index + 1}`,
    active: false,
    emoji: '',
    title: '',
    imagePath: null,
    shapePattern: null,
  }));
}

function blankAnchor() {
  return { id: makeAnchorId(), active: false, emoji: '', title: '', imagePath: null, shapePattern: null };
}

function makeAnchorId() {
  const existing = new Set((state.settings?.attentionAnchors || []).map(anchor => anchor.id));
  let id;
  do {
    id = `anchor-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`;
  } while (existing.has(id));
  return id;
}

function defaultSettings() {
  return {
    mirrorUi: false,
    topbarVisible: true,
    hideTopbarOnStartup: false,
    rememberWindowPosition: true,
    hideWindowBorder: true,
    expandBorderlessEdges: false,
    attentionAnchorsEnabled: true,
    attentionAnchors: defaultAttentionAnchors(),
    thumbnailZoomToFill: false,
    thumbnailFillBiasDirection: '',
    thumbnailFillBiasAmount: 0,
    portraitTopBias: true,
    historyColumns: HISTORY_COLUMNS_DEFAULT,
    displayersEnabled: true,
    openedImageSize: OPENED_IMAGE_SIZE_DEFAULT,
    openedImageScreenCap: OPENED_IMAGE_SCREEN_CAP_DEFAULT,
    dualDisplayers: false,
    activeDisplayer: 0,
    maxHistory: HISTORY_LIMIT,
    window: null,
    // The window's home. Shape parity only — the backend owns this key and carries the
    // stored value across every save, so nothing the frontend sends here can clear it.
    windowDefault: null,
    displayers: [
      {
        mode: 'defaultImage',
        defaultImagePath: null,
        background: 'solid',
        defaultImageZoomToFill: false,
        clipboardImageZoomToFill: false,
      },
      {
        mode: 'clipboard',
        defaultImagePath: null,
        background: 'solid',
        defaultImageZoomToFill: false,
        clipboardImageZoomToFill: false,
      },
    ],
  };
}

function normalizeSettings(settings) {
  const base = defaultSettings();
  const next = { ...base, ...(settings || {}) };
  next.displayers = [0, 1].map(index => ({
    ...base.displayers[index],
    ...(settings?.displayers?.[index] || {}),
  }));
  next.displayers.forEach(displayer => {
    displayer.defaultImageZoomToFill = !!displayer.defaultImageZoomToFill;
    displayer.clipboardImageZoomToFill = !!displayer.clipboardImageZoomToFill;
  });
  next.maxHistory = HISTORY_LIMIT;
  next.activeDisplayer = next.activeDisplayer === 1 ? 1 : 0;
  next.hideTopbarOnStartup = !!next.hideTopbarOnStartup;
  next.rememberWindowPosition = next.rememberWindowPosition !== false;
  next.expandBorderlessEdges = !!next.expandBorderlessEdges;
  next.hideWindowBorder = next.hideWindowBorder !== false;
  next.attentionAnchorsEnabled = next.attentionAnchorsEnabled !== false;
  next.attentionAnchors = normalizeAnchors(settings?.attentionAnchors || base.attentionAnchors);
  next.thumbnailZoomToFill = !!next.thumbnailZoomToFill;
  next.thumbnailFillBiasDirection = ['L', 'R', 'U', 'D'].includes(next.thumbnailFillBiasDirection)
    ? next.thumbnailFillBiasDirection
    : '';
  next.thumbnailFillBiasAmount = Math.max(
    0,
    Math.min(PREVIEW_BIAS_MAX, Math.round(Number(next.thumbnailFillBiasAmount) || 0))
  );
  if (!next.thumbnailFillBiasDirection || next.thumbnailFillBiasAmount === 0) {
    next.thumbnailFillBiasDirection = '';
    next.thumbnailFillBiasAmount = 0;
  }
  next.portraitTopBias = next.portraitTopBias !== false;
  next.historyColumns = clamp(
    Math.round(Number(next.historyColumns) || HISTORY_COLUMNS_DEFAULT),
    HISTORY_COLUMNS_MIN,
    HISTORY_COLUMNS_MAX
  );
  next.displayersEnabled = next.displayersEnabled !== false;
  next.openedImageSize = normalizeOpenedImageSize(next.openedImageSize);
  next.openedImageScreenCap = normalizeOpenedImageScreenCap(next.openedImageScreenCap);
  return next;
}

function normalizeOpenedImageSize(value) {
  const n = Math.round(Number(value) || 0);
  if (n <= 0) return OPENED_IMAGE_SIZE_DEFAULT;
  return clamp(n, OPENED_IMAGE_SIZE_MIN_PERCENT, OPENED_IMAGE_SIZE_MAX_PERCENT);
}

function normalizeOpenedImageScreenCap(value) {
  const n = Math.round(Number(value));
  if (!Number.isFinite(n)) return OPENED_IMAGE_SCREEN_CAP_DEFAULT;
  return clamp(n, OPENED_IMAGE_SCREEN_CAP_MIN, OPENED_IMAGE_SCREEN_CAP_MAX);
}

function openedImageScreenCapLabelText(value) {
  return value >= OPENED_IMAGE_SCREEN_CAP_MAX ? 'No cap' : `${value}%`;
}

function openedImageSizeLabelText(value) {
  if (!value) return 'Default';
  if (value >= OPENED_IMAGE_SIZE_MAX_PERCENT) return 'True size';
  return `${value}%`;
}

function normalizeAnchors(anchors) {
  if (!Array.isArray(anchors) || anchors.length === 0) {
    return defaultAttentionAnchors();
  }
  const seen = new Set();
  return anchors.map((anchor, index) => {
    const item = anchor || {};
    let id = typeof item.id === 'string' && item.id ? item.id : `anchor-${index + 1}`;
    while (seen.has(id)) {
      id = `anchor-${index + 1}-${Math.random().toString(36).slice(2, 6)}`;
    }
    seen.add(id);
    if (isLegacyDefaultAnchor(item, index)) {
      return { id, active: false, emoji: '', title: '', imagePath: null, shapePattern: null };
    }
    return {
      id,
      active: typeof item.active === 'boolean' ? item.active : false,
      emoji: trimToCodePoints(item.emoji, ANCHOR_EMOJI_MAX_CODE_POINTS),
      title: typeof item.title === 'string' ? item.title : '',
      imagePath: typeof item.imagePath === 'string' && item.imagePath ? item.imagePath : null,
      shapePattern: normalizeShapePattern(item.shapePattern),
    };
  });
}

function isLegacyDefaultAnchor(anchor, index) {
  const legacy = [
    { id: 'next-thread', emoji: '🧭', title: 'Open the next code thread' },
    { id: 'rough-edge', emoji: '🔎', title: 'Review one rough edge' },
    { id: 'tiny-fix', emoji: '✅', title: 'Ship a tiny fix' },
    { id: 'write-note', emoji: '📝', title: 'Write the note down' },
    { id: 'unstick-path', emoji: '🛠️', title: 'Refactor a stuck path' },
    { id: 'capture-reference', emoji: '🖼️', title: 'Capture a useful image' },
  ][index];
  if (!legacy) return false;
  return anchor?.id === legacy.id
    && anchor.active !== false
    && anchor.emoji === legacy.emoji
    && anchor.title === legacy.title
    && !anchor.imagePath
    && !anchor.shapePattern;
}

function normalizeShapePattern(pattern) {
  if (!pattern || typeof pattern !== 'object') return null;
  const stringKeys = [
    'bg',
    'a',
    'b',
    'c',
    'p1',
    'p2',
    'p3',
    's1',
    's2',
    'angle',
  ];
  const next = {};
  for (const key of stringKeys) {
    if (typeof pattern[key] !== 'string' || !pattern[key]) return null;
    next[key] = pattern[key];
  }
  return next;
}

function activeDisplayer() {
  return state.displayers[state.settings.activeDisplayer] || state.displayers[0];
}

function itemUrl(item) {
  if (!item?.filePath) return '';
  return window.clipboardAPI.assetUrl(item.filePath);
}

function itemThumbnailUrl(item) {
  return window.clipboardAPI.assetUrl(item.thumbnailPath || item.filePath);
}

function modeLabel(mode) {
  switch (mode) {
    case 'defaultImage': return 'default image';
    case 'sticky': return 'sticky';
    default: return 'clipboard';
  }
}

function showToast(message, duration = 1300) {
  clearTimeout(state.toastTimer);
  els.toast.textContent = message;
  els.toast.classList.add('visible');
  state.toastTimer = setTimeout(() => els.toast.classList.remove('visible'), duration);
}

// Settings the BACKEND owns: save_settings carries them over from disk whatever we send, and
// they change from outside this renderer (drag end, the image windows' menu).
const BACKEND_OWNED_SETTINGS = ['window', 'windowDefault', 'imageWindowsAlwaysOnTop'];

// Null when the file is there but cannot be read, for a second or so of trying.
async function loadSettings() {
  for (let attempt = 1; ; attempt += 1) {
    try {
      return await window.clipboardAPI.loadSettings();
    } catch (error) {
      console.error('Settings could not be loaded', error);
      if (attempt === 5) return null;
      await new Promise(resolve => setTimeout(resolve, 200));
    }
  }
}

// The backend had to repair the settings file: say so once.
async function showSettingsNotice() {
  const notice = await window.clipboardAPI.takeSettingsNotice().catch(() => null);
  if (notice) showToast(notice, PROBLEM_TOAST_MS);
}

// True when the settings are on disk. When they are not, the user has been told, so a caller only
// has to keep its own "saved" message to itself.
async function saveSettings() {
  if (!state.settingsLoaded) {
    showToast('The settings file could not be read, so changes are not saved. Restart to try again.', PROBLEM_TOAST_MS);
    return false;
  }
  let saved;
  try {
    saved = await window.clipboardAPI.saveSettings(state.settings);
  } catch (error) {
    console.error('Settings could not be saved', error);
    showToast(`Settings not saved: ${error?.message || error}`, PROBLEM_TOAST_MS);
    return false;
  }
  // Take only the backend-owned keys from the reply. Replacing the whole object with it used
  // to revert any edit made while the save was in flight — the tail of an anchor title typed
  // during the round trip — and the next save then wrote that reverted copy to disk.
  for (const key of BACKEND_OWNED_SETTINGS) {
    if (saved && key in saved) state.settings[key] = saved[key];
  }
  applySettingsClasses();
  return true;
}

function validAnchor(anchor) {
  return !!(anchor?.imagePath || anchor?.emoji?.trim() || anchor?.title?.trim());
}

function activeAnchors() {
  if (!state.settings?.attentionAnchorsEnabled) return [];
  return configuredActiveAnchors();
}

function configuredActiveAnchors() {
  return state.settings.attentionAnchors
    .filter(anchor => anchor.active && validAnchor(anchor))
    .slice(0, MAX_ACTIVE_ANCHORS);
}

function anchorColumnVisible() {
  return !!state.settings?.attentionAnchorsEnabled;
}

// Columns actually available to the history grid right now: the anchor column's width
// squeeze costs exactly one column's worth of room off the user's chosen count.
function effectiveHistoryColumns() {
  const columns = state.settings.historyColumns || HISTORY_COLUMNS_DEFAULT;
  return anchorColumnVisible() ? Math.max(HISTORY_COLUMNS_MIN, columns - 1) : columns;
}

// Capacity with the anchor column showing, regardless of whether it's showing right now —
// used to find the boundary between "still visible with anchors on" and "pushed into the
// hidden-history buffer" (see hiddenHistoryItems/restoreHiddenHistory).
function anchorVisibleSlotCount() {
  const columns = state.settings.historyColumns || HISTORY_COLUMNS_DEFAULT;
  return Math.max(HISTORY_COLUMNS_MIN, columns - 1) * HISTORY_ROWS;
}

function fullSlotCount() {
  return (state.settings.historyColumns || HISTORY_COLUMNS_DEFAULT) * HISTORY_ROWS;
}

function hiddenHistoryItems() {
  return state.history.slice(anchorVisibleSlotCount(), fullSlotCount());
}

function scheduleHiddenHistorySave() {
  clearTimeout(state.hiddenHistorySaveTimer);
  if (!anchorColumnVisible()) return;
  state.hiddenHistorySaveTimer = setTimeout(() => {
    window.clipboardAPI.saveHiddenHistory(hiddenHistoryItems()).catch(() => {});
  }, 250);
}

// The files behind everything on show, so that the backend's cache trim spares them. It cannot tell
// by itself which of the files it wrote are still in the grid.
function scheduleShownFilesReport() {
  clearTimeout(state.shownFilesTimer);
  state.shownFilesTimer = setTimeout(() => {
    const items = [...state.history, ...state.displayers.map(displayer => displayer.item)];
    const paths = items.flatMap(item => [item?.filePath, item?.thumbnailPath]).filter(Boolean);
    window.clipboardAPI.setShownFiles([...new Set(paths)]).catch(() => {});
  }, 100);
}

async function restoreHiddenHistory() {
  let hidden = [];
  try {
    hidden = await window.clipboardAPI.loadHiddenHistory();
  } catch {
    return;
  }
  if (!hidden.length) return;

  const seen = new Set(state.history.map(item => item.fingerprint || item.id));
  const restored = hidden.filter(item => {
    const key = item?.fingerprint || item?.id;
    if (!key || seen.has(key)) return false;
    seen.add(key);
    return true;
  });
  if (!restored.length) return;

  const head = state.history.slice(0, anchorVisibleSlotCount());
  const tail = state.history.slice(anchorVisibleSlotCount());
  state.history = [...head, ...restored, ...tail].slice(0, state.settings.maxHistory);
}

function scheduleWindowSave() {
  clearTimeout(state.saveWindowTimer);
  state.saveWindowTimer = setTimeout(() => {
    window.clipboardAPI.saveWindowState().catch(() => {});
  }, 450);
}

function saveWindowSoonAfterDrag() {
  window.clipboardAPI.startWindowDrag();
  scheduleWindowSave();
  setTimeout(scheduleWindowSave, 350);
  setTimeout(scheduleWindowSave, 1000);
  setTimeout(scheduleWindowSave, 1800);
}

// Declaring where the window BELONGS, which is not the same as where it last was. The two
// live in separate settings keys on purpose: `window` is rewritten at the end of every drag
// and on close, so when it also served as the default, dragging the window destroyed the
// stamp within 250 ms. This button writes `windowDefault` (the home, which nothing else
// touches) and `window` (so the app also opens there next time). `window-control`'s "send
// all apps home" reads the home to put each app back after a display-topology change sweeps
// it onto the wrong monitor — a second desk, a sim-racing display.
async function saveDefaultWindowPosition() {
  let bounds = null;
  try {
    bounds = await window.clipboardAPI.saveDefaultWindowState();
  } catch {
    els.defaultPositionNote.textContent = 'Could not save the position.';
    return;
  }
  if (!bounds) {
    // The backend declines while hidden or minimized, where the measured shape is a lie.
    els.defaultPositionNote.textContent = 'Restore the window first — nothing was saved.';
    return;
  }
  const shape = `${bounds.x}, ${bounds.y} · ${bounds.width}×${bounds.height}`;
  els.defaultPositionNote.textContent = state.settings.rememberWindowPosition
    ? `Default position saved: ${shape}`
    : `Saved: ${shape} — turn on "Remember last app position on startup" to launch there.`;
}

function applySettingsClasses() {
  els.body.classList.toggle('mirrored', state.settings.mirrorUi);
  els.body.classList.toggle('topbar-hidden', !state.settings.topbarVisible);
  els.body.classList.toggle('displayers-hidden', !state.settings.displayersEnabled);
  els.body.classList.toggle('dual-displayers', state.settings.dualDisplayers);
  els.body.classList.toggle('anchors-visible', anchorColumnVisible());
  els.btnDisplayers.classList.toggle('active', !state.settings.displayersEnabled);
  els.btnDual.classList.toggle('active', state.settings.dualDisplayers);
  els.btnDual.disabled = !state.settings.displayersEnabled;
  els.btnMirror.classList.toggle('active', state.settings.mirrorUi);
  els.btnTopbar.classList.toggle('active', !state.settings.topbarVisible);
  els.btnSettings.classList.toggle('active', state.settingsOpen);
  els.settingsPanel.classList.toggle('open', state.settingsOpen);
  els.settingsPanel.setAttribute('aria-hidden', state.settingsOpen ? 'false' : 'true');
  els.settingDisplayersEnabled.checked = state.settings.displayersEnabled;
  els.settingDualDisplayers.checked = state.settings.dualDisplayers;
  els.settingDualDisplayers.disabled = !state.settings.displayersEnabled;
  els.settingMirrorUi.checked = state.settings.mirrorUi;
  els.settingHideTopbarStartup.checked = state.settings.hideTopbarOnStartup;
  els.settingRememberWindowPosition.checked = state.settings.rememberWindowPosition;
  els.settingExpandBorderlessEdges.checked = state.settings.expandBorderlessEdges;
  els.settingHideWindowBorder.checked = state.settings.hideWindowBorder;
  els.settingAttentionAnchors.checked = state.settings.attentionAnchorsEnabled;
  applyHistoryColumnsControl();
  applyOpenedImageSizeControl();
  applyPreviewFillSettings();
}

function applyOpenedImageSizeControl() {
  if (!els.settingOpenedImageSize) return;
  const value = state.settings.openedImageSize || OPENED_IMAGE_SIZE_DEFAULT;
  els.settingOpenedImageSize.value = String(value);
  if (els.openedImageSizeValue) {
    els.openedImageSizeValue.textContent = openedImageSizeLabelText(value);
  }
  applyOpenedImageScreenCapControl();
}

function applyOpenedImageScreenCapControl() {
  if (!els.settingOpenedImageScreenCap) return;
  const value = normalizeOpenedImageScreenCap(state.settings.openedImageScreenCap);
  els.settingOpenedImageScreenCap.value = String(value);
  if (els.openedImageScreenCapValue) {
    els.openedImageScreenCapValue.textContent = openedImageScreenCapLabelText(value);
  }
}

function applyPreviewFillSettings() {
  const fill = !!state.settings.thumbnailZoomToFill;
  els.body.classList.toggle('previews-fill', fill);
  if (els.settingThumbnailFill) els.settingThumbnailFill.checked = fill;
  if (els.settingPortraitTopBias) {
    els.settingPortraitTopBias.checked = !!state.settings.portraitTopBias;
    els.settingPortraitTopBias.disabled = !fill;
  }
  if (els.previewBiasControl) {
    els.previewBiasControl.classList.toggle('disabled', !fill);
    const direction = state.settings.thumbnailFillBiasDirection;
    const amount = state.settings.thumbnailFillBiasAmount || 0;
    if (els.previewBiasLetter) els.previewBiasLetter.textContent = direction || '·';
    if (els.previewBiasValue) els.previewBiasValue.textContent = String(amount);
    els.previewBiasControl
      .querySelectorAll('[data-bias-direction]')
      .forEach(button => {
        button.disabled = !fill;
        button.classList.toggle('active', fill && direction === button.dataset.biasDirection);
      });
  }
  applyAllThumbBias();
}

// Position one thumbnail's cover crop. Two contributions, both in rendered pixels (so 1 source
// px = `scale` rendered px): the manual fill bias on its axis, plus an automatic upward pan for
// portrait-shaped images so faces aren't cropped off in the small preview. Each axis is clamped
// to that image's available crop room.
function applyThumbBias(image) {
  if (!image) return;
  image.style.objectPosition = '';
  image.style.objectFit = '';
  if (!state.settings.thumbnailZoomToFill) return;

  const natW = image.naturalWidth;
  const natH = image.naturalHeight;
  const boxW = image.clientWidth;
  const boxH = image.clientHeight;
  // Not laid out / not loaded yet — the load and resize handlers will call back.
  if (!natW || !natH || !boxW || !boxH) return;

  const scale = Math.max(boxW / natW, boxH / natH); // rendered px per source px (cover)
  // Filling a cell larger than the image would mean upscaling it (blurry/"warped"). Never do
  // that: leave such images at the scale-down fallback. Only images already big enough to fill
  // without enlarging get cover-cropped.
  if (scale > 1) return;
  image.style.objectFit = 'cover';
  const maxX = (natW * scale - boxW) / 2; // half the horizontal overflow (max shift from center)
  const maxY = (natH * scale - boxH) / 2;

  const direction = state.settings.thumbnailFillBiasDirection;
  const biasUnit = Math.max(1, Math.max(natW, natH) / BIAS_REFERENCE_EDGE);
  const userShift = (state.settings.thumbnailFillBiasAmount || 0) * biasUnit * scale;
  let offsetX = 0;
  let offsetY = 0;
  // Manual bias: +x reveals the left edge, +y reveals the top edge.
  if (direction === 'L') offsetX = userShift;
  else if (direction === 'R') offsetX = -userShift;
  else if (direction === 'U') offsetY = userShift;
  else if (direction === 'D') offsetY = -userShift;

  // Auto portrait top-focus: a portrait image cover-cropped in a near-square cell loses both
  // head and feet; pan the crop up so the face survives. Only when the image is meaningfully
  // taller than its cell (otherwise there's nothing portrait to correct).
  if (state.settings.portraitTopBias && maxY > 0.5) {
    const imageAspect = natH / natW;
    const cellAspect = boxH / boxW;
    if (imageAspect > Math.max(PORTRAIT_MIN_ASPECT, cellAspect * 1.05)) {
      offsetY += maxY * PORTRAIT_FACE_SAFE_PAN;
    }
  }

  offsetX = clamp(offsetX, -maxX, maxX);
  offsetY = clamp(offsetY, -maxY, maxY);
  if (Math.abs(offsetX) < 0.5 && Math.abs(offsetY) < 0.5) return;
  image.style.objectPosition = `${axisExpr(offsetX)} ${axisExpr(offsetY)}`;
}

function axisExpr(offset) {
  if (Math.abs(offset) < 0.5) return '50%';
  return offset >= 0 ? `calc(50% + ${offset}px)` : `calc(50% - ${Math.abs(offset)}px)`;
}

function applyAllThumbBias() {
  els.historyGrid.querySelectorAll('.history-thumb').forEach(applyThumbBias);
}

// Nudge the single-axis fill bias by 1px toward `direction` (mirrors super-image-viewer: one
// active direction with an amount). The opposite direction backs it off; reaching zero clears.
function nudgePreviewBias(direction) {
  if (!state.settings.thumbnailZoomToFill) return;
  const opposite = { L: 'R', R: 'L', U: 'D', D: 'U' };
  let current = state.settings.thumbnailFillBiasDirection;
  let amount = state.settings.thumbnailFillBiasAmount || 0;
  if (current === direction) {
    amount = Math.min(PREVIEW_BIAS_MAX, amount + 1);
  } else if (current === opposite[direction]) {
    amount -= 1;
    if (amount <= 0) {
      amount = 0;
      current = '';
    }
  } else {
    current = direction;
    amount = 1;
  }
  if (amount === 0) current = '';
  state.settings.thumbnailFillBiasDirection = current;
  state.settings.thumbnailFillBiasAmount = amount;
  applyPreviewFillSettings();
  schedulePreviewBiasSave();
}

function resetPreviewBias() {
  if (!state.settings.thumbnailFillBiasDirection && !state.settings.thumbnailFillBiasAmount) return;
  state.settings.thumbnailFillBiasDirection = '';
  state.settings.thumbnailFillBiasAmount = 0;
  applyPreviewFillSettings();
  schedulePreviewBiasSave();
}

// Debounced: press-and-hold can fire many nudges/second, but each settings save round-trips to
// disk. Persist once the nudging settles.
function schedulePreviewBiasSave() {
  clearTimeout(state.previewBiasSaveTimer);
  state.previewBiasSaveTimer = setTimeout(() => {
    saveSettings();
  }, 300);
}

function startPreviewBiasRepeat(direction) {
  stopPreviewBiasRepeat();
  if (!state.settings.thumbnailZoomToFill) return;
  nudgePreviewBias(direction);
  state.previewBiasHoldTimer = setTimeout(() => {
    state.previewBiasRepeatTimer = setInterval(() => nudgePreviewBias(direction), PREVIEW_BIAS_REPEAT_MS);
  }, PREVIEW_BIAS_HOLD_DELAY_MS);
}

function stopPreviewBiasRepeat() {
  clearTimeout(state.previewBiasHoldTimer);
  clearInterval(state.previewBiasRepeatTimer);
  state.previewBiasHoldTimer = null;
  state.previewBiasRepeatTimer = null;
}

function createDisplayer(index) {
  const root = document.createElement('article');
  root.className = 'displayer';
  root.tabIndex = 0;
  root.dataset.index = String(index);

  const content = document.createElement('div');
  content.className = 'displayer-content';

  const tools = document.createElement('div');
  tools.className = 'displayer-tools';

  const copy = document.createElement('button');
  copy.className = 'tool-button';
  copy.title = 'Copy displayed item';
  copy.textContent = '⧉';

  const menu = document.createElement('button');
  menu.className = 'tool-button';
  menu.title = 'Displayer settings';
  menu.textContent = '⋯';

  const chip = document.createElement('div');
  chip.className = 'mode-chip';

  tools.append(copy, menu);
  root.append(content, tools, chip);
  els.displayers.append(root);

  const displayer = {
    index,
    root,
    content,
    chip,
    item: null,
    zoom: 1,
    panX: 0,
    panY: 0,
    isPanning: false,
    startX: 0,
    startY: 0,
    basePanX: 0,
    basePanY: 0,
  };

  root.addEventListener('focus', () => setActiveDisplayer(index));
  root.addEventListener('pointerdown', () => setActiveDisplayer(index));
  root.addEventListener('contextmenu', event => openDisplayerMenu(event, index));
  root.addEventListener('wheel', event => zoomDisplayer(event, displayer), { passive: false });
  root.addEventListener('mousedown', event => startPan(event, displayer));
  root.addEventListener('mousemove', event => movePan(event, displayer));
  root.addEventListener('mouseup', () => endPan(displayer));
  root.addEventListener('mouseleave', () => endPan(displayer));
  root.addEventListener('dblclick', () => resetTransform(displayer));
  copy.addEventListener('click', event => {
    event.stopPropagation();
    copyDisplayed(displayer);
  });
  menu.addEventListener('click', event => {
    event.stopPropagation();
    openDisplayerMenu(event, index);
  });

  return displayer;
}

function buildDisplayers() {
  els.displayers.replaceChildren();
  state.displayers = [createDisplayer(0), createDisplayer(1)];
  renderDisplayers();
}

function setActiveDisplayer(index) {
  const next = index === 1 ? 1 : 0;
  const changed = state.settings.activeDisplayer !== next;
  state.settings.activeDisplayer = next;
  state.displayers.forEach(displayer => {
    displayer.root.classList.toggle('active', displayer.index === next);
  });
  // Only persist when the active displayer actually changes; this fires on every
  // focus/pointerdown, so an unconditional save would spam settings.json to disk.
  if (changed) saveSettings();
}

function visibleDisplayers() {
  return state.settings.dualDisplayers ? state.displayers : [state.displayers[0]];
}

function renderDisplayers() {
  state.displayers.forEach(displayer => {
    displayer.root.hidden = displayer.index === 1 && !state.settings.dualDisplayers;
    displayer.root.classList.toggle('active', displayer.index === state.settings.activeDisplayer);
    renderDisplayer(displayer);
  });
}

function defaultImageItem(displayer) {
  const settings = state.settings.displayers[displayer.index];
  return {
    kind: 'image',
    filePath: settings.defaultImagePath || BUNDLED_DEFAULT_IMAGE,
    thumbnailPath: null,
    bundled: !settings.defaultImagePath,
  };
}

function renderDisplayer(displayer) {
  const settings = state.settings.displayers[displayer.index];
  displayer.root.classList.toggle('checker', settings.background === 'checker');
  displayer.chip.textContent = `${displayer.index + 1}: ${modeLabel(settings.mode)}`;

  if (settings.mode === 'defaultImage') {
    drawItem(displayer, defaultImageItem(displayer), { preserveTransform: false, source: 'defaultImage' });
    return;
  }

  if (!displayer.item) {
    displayer.content.replaceChildren(emptyDisplayer());
    return;
  }

  drawItem(displayer, displayer.item, { preserveTransform: true, source: 'clipboard' });
}

function emptyDisplayer() {
  const empty = document.createElement('div');
  empty.className = 'empty-displayer';
  empty.textContent = '▲';
  return empty;
}

function drawItem(displayer, item, options = {}) {
  if (!options.preserveTransform) resetTransform(displayer, false);
  displayer.item = item;
  displayer.content.replaceChildren();

  if (item.kind === 'text') {
    const text = document.createElement('div');
    text.className = 'display-text';
    // Zoomable, pannable text — but still only a preview. A multi-megabyte item is laid out
    // in full otherwise, for characters far past anything readable at this size.
    text.textContent = excerpt(item.text, DISPLAYER_TEXT_MAX);
    displayer.content.append(text);
    applyTransform(displayer);
    return;
  }

  if (item.kind === 'image' && item.filePath) {
    const image = document.createElement('img');
    image.className = 'display-image';
    image.classList.toggle('zoom-fill', shouldZoomImageToFill(displayer, item, options.source));
    image.draggable = false;
    image.addEventListener('error', () => {
      displayer.root.classList.add('missing-image');
    });
    image.addEventListener('load', () => displayer.root.classList.remove('missing-image'));
    displayer.root.classList.remove('missing-image');
    image.src = item.bundled ? item.filePath : itemUrl(item);
    displayer.content.append(image);
    applyTransform(displayer);
    return;
  }

  displayer.content.append(emptyDisplayer());
}

function shouldZoomImageToFill(displayer, item, source) {
  if (item.kind !== 'image') return false;
  const settings = state.settings.displayers[displayer.index];
  return source === 'defaultImage'
    ? settings.defaultImageZoomToFill
    : settings.clipboardImageZoomToFill;
}

function applyTransform(displayer) {
  const target = displayer.content.querySelector('.display-image, .display-text');
  if (!target) return;
  const fillBoost = target.classList.contains('zoom-fill') ? ZOOM_STEP : 1;
  const zoom = Math.min(MAX_ZOOM, displayer.zoom * fillBoost);
  target.style.transform = `translate(${displayer.panX}px, ${displayer.panY}px) scale(${zoom})`;
}

function resetTransform(displayer, apply = true) {
  displayer.zoom = 1;
  displayer.panX = 0;
  displayer.panY = 0;
  if (apply) applyTransform(displayer);
}

function zoomDisplayer(event, displayer) {
  if (!displayer.item) return;
  event.preventDefault();
  const factor = event.deltaY < 0 ? ZOOM_STEP : 1 / ZOOM_STEP;
  displayer.zoom = Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, displayer.zoom * factor));
  applyTransform(displayer);
}

function startPan(event, displayer) {
  if (event.button !== 0 || !displayer.item) return;
  displayer.root.focus();
  displayer.isPanning = true;
  displayer.startX = event.clientX;
  displayer.startY = event.clientY;
  displayer.basePanX = displayer.panX;
  displayer.basePanY = displayer.panY;
}

function movePan(event, displayer) {
  if (!displayer.isPanning) return;
  displayer.panX = displayer.basePanX + event.clientX - displayer.startX;
  displayer.panY = displayer.basePanY + event.clientY - displayer.startY;
  applyTransform(displayer);
}

function endPan(displayer) {
  displayer.isPanning = false;
}

function addHistoryItem(item, { animate = true } = {}) {
  if (!item?.fingerprint) return;
  state.onClipboard = item.fingerprint;
  // The same content copied again while it is already the newest AND selected changes
  // nothing. If something else is selected, fall through: a fresh copy has to come back to
  // the front of the displayers exactly like a new one would. Trade-off: a tool that
  // re-asserts the same clipboard on its own (remote-desktop clipboard sync) will also pull
  // the selection back to the top.
  if (state.history[0]?.fingerprint === item.fingerprint && state.selectedId === state.history[0].id) return;
  state.history = state.history.filter(existing => existing.fingerprint !== item.fingerprint);
  state.history.unshift(item);
  state.history.length = Math.min(state.history.length, state.settings.maxHistory);
  // Showing a fresh copy is the whole job of a "Display clipboard items" displayer; a
  // displayer that should hold still across new copies is what "Sticky current item" mode is
  // for. This used to be skipped whenever anything was selected, and since the very first
  // capture of a session set the selection itself, in practice the clipboard displayers
  // stopped following the clipboard after one copy and only resumed after Escape.
  showSelection(false);
  state.selectedAnchorId = null;
  state.selectedId = item.id;
  state.selectedItemSnapshot = item;
  showItemInClipboardDisplayers(item);
  renderAnchors();
  if (animate) tileMotion.arrive(item.id, renderHistoryFromTop);
  else renderHistoryFromTop();
}

function showItemInClipboardDisplayers(item) {
  visibleDisplayers().forEach(displayer => {
    if (state.settings.displayers[displayer.index].mode === 'clipboard') {
      drawItem(displayer, item, { preserveTransform: false, source: 'clipboard' });
    }
  });
}

// The grid is a fixed rows*columns layout (no scrolling), so rows have to be derived from
// the chosen column count and however many slots are actually available right now (fewer
// when the anchor column is showing) so every visible item always has a cell.
function applyHistoryGridColumns() {
  els.historyGrid.style.setProperty('--history-cols', effectiveHistoryColumns());
  els.historyGrid.style.setProperty('--history-rows', HISTORY_ROWS);
}

function applyHistoryColumnsControl() {
  if (!els.historyColumnsControl) return;
  els.historyColumnsControl.querySelectorAll('[data-columns]').forEach(button => {
    button.classList.toggle('active', Number(button.dataset.columns) === state.settings.historyColumns);
  });
}

// Where an item sits. Each screenful of 6 rows fills column by column: the newest 6 down the
// left, the next 6 beside them, and so on; then the next screenful starts below.
function tileCell(index) {
  const perScreen = effectiveHistoryColumns() * HISTORY_ROWS;
  const inScreen = index % perScreen;
  return {
    row: Math.floor(index / perScreen) * HISTORY_ROWS + (inScreen % HISTORY_ROWS),
    column: Math.floor(inScreen / HISTORY_ROWS),
  };
}

function renderHistory() {
  els.body.classList.toggle('anchors-visible', anchorColumnVisible());
  applyHistoryGridColumns();
  const visibleItems = state.history;
  els.body.classList.toggle('has-history', visibleItems.length > 0);
  const existingNodes = new Map(
    [...els.historyGrid.children].map(node => [node.dataset.itemId, node])
  );
  const nodes = visibleItems.map((item, index) => {
    const node = existingNodes.get(item.id) || createHistoryNode(item);
    updateHistoryNode(node, item);
    const { row, column } = tileCell(index);
    node.style.gridArea = `${row + 1} / ${column + 1}`;
    return node;
  });
  const { scrollTop } = els.historyGrid;
  els.historyGrid.replaceChildren(...nodes);
  els.historyGrid.scrollTop = scrollTop;
  scheduleHiddenHistorySave();
  scheduleShownFilesReport();
}

// For changes that put an item first: that is where the selection went, so show it.
function renderHistoryFromTop() {
  renderHistory();
  els.historyGrid.scrollTop = 0;
}

// Text tiles end on a whole line with an ellipsis, so the number of lines that fit has to
// follow the tile height.
function fitTileText() {
  const tileHeight = (els.historyGrid.clientHeight - (HISTORY_ROWS - 1)) / HISTORY_ROWS;
  for (const [size, lineHeight] of Object.entries(TILE_LINE_HEIGHTS)) {
    const lines = Math.max(1, Math.floor((tileHeight - TILE_TEXT_MARGIN_Y) / lineHeight));
    els.historyGrid.style.setProperty(`--lines-${size}`, lines);
  }
}

function scrollSelectionIntoView({ smooth = true } = {}) {
  const node = [...els.historyGrid.children].find(child => child.dataset.itemId === state.selectedId);
  node?.scrollIntoView({ block: 'nearest', behavior: smooth ? 'smooth' : 'instant' });
}

function renderAnchors() {
  els.body.classList.toggle('anchors-visible', anchorColumnVisible());
  const fragment = document.createDocumentFragment();
  activeAnchors().forEach((anchor, index) => fragment.append(createAnchorNode(anchor, index)));
  els.anchorGrid.replaceChildren(fragment);
}

function createAnchorNode(anchor, index) {
  const node = document.createElement('button');
  node.className = `anchor-item anchor-shape-${index % ANCHOR_SHAPE_VARIANTS}`;
  node.dataset.anchorId = anchor.id;
  node.classList.toggle('no-image', !anchor.imagePath);
  node.classList.toggle('selected', anchor.id === state.selectedAnchorId);
  applyShapePattern(node, anchor.shapePattern);
  node.title = [anchor.emoji, anchor.title].filter(Boolean).join(' ');
  // Selection is updated in place (see updateAnchorSelectionClasses) rather than by
  // rebuilding the grid, so the tile survives between the two clicks of a double-click.
  // Double-click itself is handled by delegation on #anchor-column (see bindChrome).
  node.addEventListener('click', () => selectAnchor(anchor));

  if (anchor.imagePath) {
    const image = document.createElement('img');
    image.className = 'anchor-image';
    image.draggable = false;
    image.src = window.clipboardAPI.assetUrl(anchor.imagePath);
    node.append(image);
  }

  const content = document.createElement('div');
  content.className = 'anchor-content';

  if (anchor.emoji?.trim()) {
    const emoji = document.createElement('span');
    emoji.className = 'anchor-emoji';
    emoji.textContent = anchor.emoji.trim();
    content.append(emoji);
  }

  if (anchor.title?.trim()) {
    const title = document.createElement('span');
    title.className = 'anchor-title';
    title.textContent = anchor.title.trim();
    content.append(title);
  }

  node.append(content);
  return node;
}

function updateAnchorSelectionClasses() {
  els.anchorGrid.querySelectorAll('.anchor-item').forEach(node => {
    node.classList.toggle('selected', node.dataset.anchorId === state.selectedAnchorId);
  });
}

function applyShapePattern(node, pattern) {
  if (!pattern) return;
  node.style.setProperty('--shape-bg', pattern.bg);
  node.style.setProperty('--shape-a', pattern.a);
  node.style.setProperty('--shape-b', pattern.b);
  node.style.setProperty('--shape-c', pattern.c);
  node.style.setProperty('--shape-p1', pattern.p1);
  node.style.setProperty('--shape-p2', pattern.p2);
  node.style.setProperty('--shape-p3', pattern.p3);
  node.style.setProperty('--shape-s1', pattern.s1);
  node.style.setProperty('--shape-s2', pattern.s2);
  node.style.setProperty('--shape-angle', pattern.angle);
}

function anchorDisplayItem(anchor) {
  if (anchor.imagePath) {
    return {
      id: `anchor-${anchor.id}`,
      kind: 'image',
      filePath: anchor.imagePath,
      thumbnailPath: null,
      fingerprint: `anchor-image:${anchor.id}:${anchor.imagePath}`,
    };
  }

  const text = [anchor.emoji, anchor.title].filter(value => value?.trim()).join(' ').trim();
  return {
    id: `anchor-${anchor.id}`,
    kind: 'text',
    text,
    fingerprint: `anchor-text:${anchor.id}:${text}`,
  };
}

function selectAnchor(anchor) {
  if (!validAnchor(anchor)) return;
  showSelection(true);
  state.selectedAnchorId = anchor.id;
  state.selectedId = null;
  state.selectedItemSnapshot = null;
  visibleDisplayers().forEach(displayer => {
    if (state.settings.displayers[displayer.index].mode === 'clipboard') {
      drawItem(displayer, anchorDisplayItem(anchor), { preserveTransform: false, source: 'clipboard' });
    }
  });
  els.historyPanel.focus();
  updateAnchorSelectionClasses();
  renderHistory();
}

function createHistoryNode(item) {
  const node = document.createElement('button');
  node.className = 'history-item';
  node.dataset.itemId = item.id;
  node.addEventListener('click', () => selectItem(item));
  node.addEventListener('dblclick', event => openItemInViewer(item, event));
  node.addEventListener('contextmenu', event => openHistoryItemMenu(event, item));

  if (item.kind === 'image') {
    const image = document.createElement('img');
    image.className = 'history-thumb';
    image.draggable = false;
    image.decoding = 'async';
    image.loading = 'lazy';
    // Natural size is unknown until load, so (re)apply the per-image bias once it's available.
    image.addEventListener('load', () => {
      node.classList.remove('missing-image');
      applyThumbBias(image);
    });
    // A cached image can go away underneath a still-listed item (the cache is wiped at
    // startup and trimmed as it grows). Without this the tile just renders as an empty cell,
    // which is indistinguishable from a blank image.
    image.addEventListener('error', () => node.classList.add('missing-image'));
    node.append(image);
  } else {
    const text = document.createElement('div');
    text.className = 'history-text';
    node.append(text);
  }

  const meta = document.createElement('span');
  meta.className = 'history-meta';
  node.append(meta);
  node.addEventListener('pointerenter', () => { meta.textContent = timeAgo(item.createdAt); });

  return node;
}

function updateHistoryNode(node, item) {
  node.classList.toggle('selected', item.id === state.selectedId);
  if (item.kind === 'text') node.title = excerpt(item.text, TOOLTIP_TEXT_MAX);
  node.querySelector('.history-meta').textContent = timeAgo(item.createdAt);
  if (item.kind === 'image') {
    const image = node.querySelector('.history-thumb');
    if (image) {
      // Fill vs. natural-size is a global mode (body.previews-fill), so no per-thumb class here.
      const src = itemThumbnailUrl(item);
      if (image.dataset.src !== src) {
        image.dataset.src = src;
        node.classList.remove('missing-image');
        image.src = src;
      }
      applyThumbBias(image);
    }
  } else {
    const text = node.querySelector('.history-text');
    const preview = tileText(item);
    if (text && text.textContent !== preview) {
      text.textContent = preview;
      const oneLine = !preview.includes('\n');
      const large = oneLine && preview.length <= TILE_TEXT_LARGE_MAX;
      text.classList.toggle('text-large', large);
      text.classList.toggle('text-medium', oneLine && !large && preview.length <= TILE_TEXT_MEDIUM_MAX);
    }
  }
}

function selectedItem() {
  return state.history.find(item => item.id === state.selectedId) || state.selectedItemSnapshot || null;
}

// Something is always selected (the newest copy, for Ctrl+C), but it is only marked once the user
// picks an item themselves, by clicking or with the arrow keys, and until the app loses focus.
function showSelection(shown) {
  els.body.classList.toggle('selection-shown', shown);
}

function selectItem(item) {
  showSelection(true);
  state.selectedAnchorId = null;
  state.selectedId = item.id;
  state.selectedItemSnapshot = item;
  showItemInClipboardDisplayers(item);
  els.historyPanel.focus();
  renderAnchors();
  renderHistory();
}

async function copyAndRaise(item) {
  if (!item) return;
  let already;
  try {
    const untouched = await window.clipboardAPI.copyItem(item);
    already = untouched && state.onClipboard === item.fingerprint;
    state.onClipboard = item.fingerprint;
  } catch (error) {
    console.error(error);
    showToast('Could not copy');
    return;
  }
  item.createdAt = Date.now(); // copied again just now, which is also why it moves to the front
  // By content too: the same thing may have been announced again while the copy was under way.
  state.history = state.history.filter(existing => existing.id !== item.id && existing.fingerprint !== item.fingerprint);
  state.history.unshift(item);
  state.history.length = Math.min(state.history.length, state.settings.maxHistory);
  state.selectedAnchorId = null;
  state.selectedId = item.id;
  state.selectedItemSnapshot = item;
  renderAnchors();
  // The tile itself says it was copied; in words only when it cannot.
  if (!tileMotion.copied(item.id, renderHistoryFromTop, already)) showToast('Copied');
  if (item.text?.endsWith(TEXT_CUT_MARK)) showToast('Copied without its end: the text was over 4 MB', PROBLEM_TOAST_MS);
}

// Double-click: images open in their own floating viewer window; text still copies.
async function openItemInViewer(item, event) {
  if (item.kind === 'image' && item.filePath) {
    try {
      await window.clipboardAPI.openImageWindow(item.filePath, event.clientX, event.clientY, item.width || 0, item.height || 0);
    } catch (error) {
      console.error(error);
      showToast('Could not open image window');
    }
    return;
  }
  // Text item: open its contents in the system's default text editor in a new window.
  const text = item.text || '';
  if (!text) return;
  try {
    await window.clipboardAPI.openTextInEditor(text);
  } catch (error) {
    console.error(error);
    showToast('Could not open text editor');
  }
}

function deleteSelected() {
  const item = selectedItem();
  if (!item) return;
  // The item that takes its place is selected, so deleting further down does not lose the spot.
  const index = Math.max(0, state.history.findIndex(existing => existing.id === item.id));
  state.history = state.history.filter(existing => existing.id !== item.id);
  const next = state.history[Math.min(index, state.history.length - 1)] || null;
  state.selectedId = next?.id || null;
  state.selectedItemSnapshot = next;
  // The deleted item may still be on show in a clipboard displayer. Move those onto whatever
  // is selected now (or empty them), so the highlighted tile and the big preview can never
  // disagree about which item is current.
  if (next) showItemInClipboardDisplayers(next);
  else clearClipboardDisplayers();
  renderAnchors();
  renderHistory();
}

// Empty every displayer that is in "clipboard" mode, leaving default-image and sticky ones be.
function clearClipboardDisplayers({ includeStickyHistoryImages = false, keepAnchors = false } = {}) {
  state.displayers.forEach(displayer => {
    const mode = state.settings.displayers[displayer.index].mode;
    const clearClipboardMode = mode === 'clipboard' && !(keepAnchors && isAnchorItem(displayer.item));
    if (clearClipboardMode || (includeStickyHistoryImages && mode === 'sticky' && isHistoryImage(displayer.item))) {
      displayer.item = null;
      resetTransform(displayer, false);
    }
  });
  renderDisplayers();
}

// A captured clipboard image, whose file lives in the history cache — as opposed to an anchor
// or pool image (anchor items carry an `anchor-` fingerprint; default images carry none).
function isHistoryImage(item) {
  return item?.kind === 'image' && !!item.fingerprint && !isAnchorItem(item);
}

function isAnchorItem(item) {
  return !!item?.fingerprint?.startsWith('anchor-');
}

// What Ctrl+C means right now. A displayer is the source only when it is actually on screen
// and has focus; otherwise the selection wins. It used to be "displayer unless the history
// panel has focus", so after clicking any toolbar button, with the displayers hidden, Ctrl+C
// copied the hidden default image instead of the selected history item.
function itemForCopyShortcut() {
  const focusedDisplayer = state.settings.displayersEnabled
    ? visibleDisplayers().find(displayer => displayer.root.contains(document.activeElement))
    : null;
  if (focusedDisplayer?.item) return focusedDisplayer.item;
  const selected = selectedItem();
  if (selected) return selected;
  const anchor = state.selectedAnchorId
    ? activeAnchors().find(candidate => candidate.id === state.selectedAnchorId)
    : null;
  if (anchor) return anchorDisplayItem(anchor);
  return state.settings.displayersEnabled ? activeDisplayer().item : null;
}

// Arrow keys move the selection the way they point, one tile at a time, and the grid scrolls to
// keep it in view. Page Up/Down move a screenful; Home/End go to the newest and oldest item.
function moveSelection(key, { repeat = false } = {}) {
  const items = state.history;
  if (!items.length) return;
  const last = items.length - 1;
  // The first press only shows where the selection starts: the first tile in view.
  const shown = els.body.classList.contains('selection-shown');
  const index = shown ? items.findIndex(item => item.id === state.selectedId) : -1;
  const gridTop = els.historyGrid.getBoundingClientRect().top - 1;
  let next = Math.max(0, [...els.historyGrid.children].findIndex(node => node.getBoundingClientRect().top >= gridTop));
  if (key === 'End') next = last;
  else if (key === 'Home') next = 0;
  else if (index >= 0) {
    const cells = items.map((_, itemIndex) => tileCell(itemIndex));
    const { row, column } = cells[index];
    const lastRow = Math.max(...cells.map(cell => cell.row));
    // The last screenful may be part empty: -1 when there is no tile in that cell.
    const at = (r, c) => cells.findIndex(cell => cell.row === r && cell.column === c);
    // Up or down into a gap lands on the nearest tile to the left in that row.
    const vertical = rows => {
      const target = clamp(row + rows, 0, lastRow);
      if (target === row) return index;
      for (let c = column; c >= 0; c -= 1) if (at(target, c) >= 0) return at(target, c);
      return index;
    };
    const sideways = step => (at(row, column + step) >= 0 ? at(row, column + step) : index);
    switch (key) {
      case 'ArrowLeft': next = sideways(-1); break;
      case 'ArrowRight': next = sideways(1); break;
      case 'ArrowUp': next = vertical(-1); break;
      case 'ArrowDown': next = vertical(1); break;
      case 'PageUp': next = vertical(-HISTORY_ROWS); break;
      case 'PageDown': next = vertical(HISTORY_ROWS); break;
    }
  }
  showSelection(true);
  if (next !== index) {
    state.selectedAnchorId = null;
    state.selectedId = items[next].id;
    state.selectedItemSnapshot = items[next];
    showItemInClipboardDisplayers(items[next]);
    renderAnchors();
    renderHistory();
  }
  // A held key outruns a smooth scroll, so follow it directly.
  scrollSelectionIntoView({ smooth: !repeat });
}

async function copyDisplayed(displayer = activeDisplayer()) {
  if (!displayer?.item) return;
  if (displayer.item.bundled) {
    showToast('Bundled default is display-only');
    return;
  }
  try {
    await window.clipboardAPI.copyItem(displayer.item);
    state.onClipboard = displayer.item.fingerprint;
  } catch (error) {
    console.error(error);
    showToast('Could not copy');
    return;
  }
  showToast('Copied');
}

function openDisplayerMenu(event, index) {
  event.preventDefault();
  setActiveDisplayer(index);
  const settings = state.settings.displayers[index];
  const displayer = state.displayers[index];
  const hasImage = displayer.item?.kind === 'image' && displayer.item.filePath && !displayer.item.bundled;
  const buttons = [
    menuButton('Display clipboard items', settings.mode === 'clipboard', () => setDisplayerMode(index, 'clipboard')),
    menuButton('Default image', settings.mode === 'defaultImage', () => setDisplayerMode(index, 'defaultImage')),
    menuButton('Sticky current item', settings.mode === 'sticky', () => setDisplayerMode(index, 'sticky')),
    separator(),
    menuButton('Checker background', settings.background === 'checker', () => toggleChecker(index)),
    menuButton('Zoom default image to fill', settings.defaultImageZoomToFill, () => toggleDefaultImageZoomToFill(index)),
    menuButton('Zoom clipboard images to fill', settings.clipboardImageZoomToFill, () => toggleClipboardImageZoomToFill(index)),
    separator(),
    menuButton('Save current image as default', false, () => saveCurrentAsDefault(index), !hasImage),
    menuButton('Choose default image...', false, () => openImagePicker(index)),
    menuButton('Copy displayed item', false, () => copyDisplayed(displayer), !displayer.item || displayer.item.bundled),
    menuButton('Clear displayer', false, () => clearDisplayer(index), settings.mode === 'defaultImage'),
  ];

  showContextMenu(buttons, event);
}

// Right-click menu for a clipboard history item. Selecting first (so the item is the
// current selection) means the menu's actions and any follow-up keyboard shortcut both
// operate on the item the user actually clicked.
function openHistoryItemMenu(event, item) {
  event.preventDefault();
  event.stopPropagation();
  selectItem(item);
  const buttons = [menuButton('Copy', false, () => copyAndRaise(item), !!item.bundled)];
  if (item.kind === 'text') {
    buttons.push(menuButton('Open in text editor', false, () => openItemInViewer(item, event)));
  } else if (item.kind === 'image' && item.filePath) {
    buttons.push(menuButton('Open image', false, () => openItemInViewer(item, event)));
  }
  buttons.push(separator());
  if (pixelSize(item)) buttons.push(menuData('Size', pixelSize(item)));
  if (item.kind === 'text') buttons.push(menuData('Length', `${(item.text || '').length.toLocaleString('en-US')} characters`));
  buttons.push(menuData('Copied', timeAgo(item.createdAt)));
  if (item.sourceApp) buttons.push(menuData('From', item.sourceApp));
  if (item.kind === 'image' && item.filePath) buttons.push(menuFile(item));
  showContextMenu(buttons, event);
}

// Populate, open, and position the shared context menu at the event's cursor, clamped to
// the window.
function showContextMenu(buttons, event) {
  els.contextMenu.replaceChildren(...buttons);
  els.contextMenu.classList.add('open');
  const menuRect = els.contextMenu.getBoundingClientRect();
  const maxX = window.innerWidth - menuRect.width - 4;
  const maxY = window.innerHeight - menuRect.height - 4;
  els.contextMenu.style.left = `${Math.max(4, Math.min(event.clientX, maxX))}px`;
  els.contextMenu.style.top = `${Math.max(4, Math.min(event.clientY, maxY))}px`;
}

function menuButton(label, checked, action, disabled = false) {
  const button = document.createElement('button');
  button.textContent = `${checked ? '✓ ' : ''}${label}`;
  button.classList.toggle('checked', checked);
  button.disabled = disabled;
  button.addEventListener('click', async event => {
    event.stopPropagation();
    els.contextMenu.classList.remove('open');
    await action();
  });
  return button;
}

// A line of information in the context menu, not something to click.
function menuData(label, value) {
  const row = document.createElement('div');
  row.className = 'menu-data';
  const name = document.createElement('span');
  name.textContent = label;
  const data = document.createElement('span');
  data.textContent = value;
  row.append(name, data);
  row.addEventListener('click', event => event.stopPropagation());
  return row;
}

// The saved file behind an image, found while the menu is already open. The line goes away when
// there is none; a click shows the file in File Explorer.
function menuFile(item) {
  const button = menuButton('', false, async () => {
    try {
      await window.clipboardAPI.showOriginalInExplorer(item.filePath);
    } catch (error) {
      console.error(error);
      showToast('The saved file is gone');
    }
  }, true);
  button.className = 'menu-data menu-file';
  const label = document.createElement('span');
  label.textContent = 'File';
  const name = document.createElement('span');
  name.textContent = '…';
  button.replaceChildren(label, name);
  window.clipboardAPI.originalFileName(item.filePath).catch(() => null).then(fileName => {
    if (!fileName) {
      button.remove();
      return;
    }
    name.textContent = fileName;
    button.title = `${fileName}\nShow in File Explorer`;
    button.disabled = false;
    // The name widens the menu, which may now reach past the window's edge.
    const overflow = els.contextMenu.getBoundingClientRect().right - (window.innerWidth - 4);
    if (button.isConnected && overflow > 0) {
      els.contextMenu.style.left = `${Math.max(4, els.contextMenu.offsetLeft - overflow)}px`;
    }
  });
  return button;
}

function separator() {
  const line = document.createElement('div');
  line.className = 'menu-separator';
  return line;
}

async function setDisplayerMode(index, mode) {
  state.settings.displayers[index].mode = mode;
  if (mode === 'clipboard' && selectedItem()) {
    drawItem(state.displayers[index], selectedItem(), { preserveTransform: false, source: 'clipboard' });
  }
  renderDisplayers();
  await saveSettings();
}

async function toggleChecker(index) {
  const settings = state.settings.displayers[index];
  settings.background = settings.background === 'checker' ? 'solid' : 'checker';
  renderDisplayers();
  await saveSettings();
}

async function toggleDefaultImageZoomToFill(index) {
  const settings = state.settings.displayers[index];
  settings.defaultImageZoomToFill = !settings.defaultImageZoomToFill;
  resetTransform(state.displayers[index], false);
  renderDisplayers();
  await saveSettings();
}

async function toggleClipboardImageZoomToFill(index) {
  const settings = state.settings.displayers[index];
  settings.clipboardImageZoomToFill = !settings.clipboardImageZoomToFill;
  resetTransform(state.displayers[index], false);
  renderDisplayers();
  await saveSettings();
}

// Clear the clipboard selection and empty any displayer showing it. Default-image and
// sticky displayers keep their content.
function deselectAll() {
  state.selectedAnchorId = null;
  state.selectedId = null;
  state.selectedItemSnapshot = null;
  clearClipboardDisplayers();
  renderAnchors();
  renderHistory();
}

function openImagePicker(index) {
  state.imagePickerIndex = index;
  state.imagePickerOpen = true;
  els.imagePicker.classList.add('open');
  els.imagePicker.setAttribute('aria-hidden', 'false');
  els.imagePickerTarget.textContent = `Displayer ${index + 1}`;
  renderImagePool();
}

function closeImagePicker() {
  state.imagePickerOpen = false;
  els.imagePicker.classList.remove('open');
  els.imagePicker.setAttribute('aria-hidden', 'true');
  // Drop the tiles. Closing only hides the overlay, so without this every pool image stays
  // in the document — at full resolution — for the rest of the session, and one glance at
  // the picker pins the whole pool's decoded bitmaps. openImagePicker rebuilds them.
  els.imagePickerGrid.replaceChildren();
}

async function renderImagePool() {
  const current = state.settings.displayers[state.imagePickerIndex]?.defaultImagePath || null;
  let pool = [];
  try {
    pool = await window.clipboardAPI.listDefaultImages();
  } catch (error) {
    console.error(error);
  }

  // Escape can close the picker during the await above (and every pool mutation re-renders
  // through here after one). Repopulating a hidden overlay would silently undo the teardown
  // in closeImagePicker, so the "tiles exist only while open" invariant is enforced here.
  if (!state.imagePickerOpen) {
    els.imagePickerGrid.replaceChildren();
    return;
  }

  const tiles = [
    // The bundled built-in default is always available and cannot be removed.
    createPoolTile({ path: null, src: BUNDLED_DEFAULT_IMAGE, selected: !current, label: 'Built-in' }),
    ...pool.map(path => createPoolTile({
      path,
      src: window.clipboardAPI.assetUrl(path),
      selected: current === path,
      removable: true,
    })),
    createAddTile(),
  ];
  els.imagePickerGrid.replaceChildren(...tiles);
}

function createPoolTile({ path, src, selected, removable = false, label }) {
  // A div (not a button) so the optional remove button can nest inside it.
  const tile = document.createElement('div');
  tile.className = 'pool-tile';
  tile.classList.toggle('selected', selected);
  tile.addEventListener('click', () => selectPoolImage(path));

  const image = document.createElement('img');
  image.className = 'pool-thumb';
  image.draggable = false;
  image.src = src;
  tile.append(image);

  if (label) {
    const tag = document.createElement('span');
    tag.className = 'pool-tag';
    tag.textContent = label;
    tile.append(tag);
  }

  if (removable) {
    const remove = document.createElement('button');
    remove.className = 'pool-remove';
    remove.title = 'Remove from pool';
    remove.textContent = '×';
    remove.addEventListener('click', event => {
      event.stopPropagation();
      removeFromPool(path);
    });
    tile.append(remove);
  }

  return tile;
}

function createAddTile() {
  const tile = document.createElement('button');
  tile.className = 'pool-tile pool-add';
  tile.title = 'Add image to pool';
  tile.textContent = '+';
  tile.addEventListener('click', addToPool);
  return tile;
}

async function selectPoolImage(path) {
  const index = state.imagePickerIndex;
  state.settings.displayers[index].defaultImagePath = path;
  state.settings.displayers[index].mode = 'defaultImage';
  resetTransform(state.displayers[index], false);
  renderDisplayers();
  await saveSettings();
  closeImagePicker();
}

async function addToPool() {
  let filePath = null;
  try {
    filePath = await window.clipboardAPI.pickImage();
  } catch (error) {
    console.error(error);
    showToast('Could not open file picker');
    return;
  }
  if (!filePath) return;
  try {
    await window.clipboardAPI.addDefaultImage(filePath);
  } catch (error) {
    console.error(error);
    showToast('Could not add image');
    return;
  }
  await renderImagePool();
  showToast('Added to pool');
}

async function pasteToPool() {
  let path = null;
  try {
    path = await window.clipboardAPI.pasteDefaultImage();
  } catch (error) {
    console.error(error);
    showToast('Could not paste image');
    return;
  }
  if (!path) {
    showToast('No image on clipboard');
    return;
  }
  await renderImagePool();
  showToast('Pasted to pool');
}

async function removeFromPool(path) {
  try {
    await window.clipboardAPI.removeDefaultImage(path);
  } catch (error) {
    console.error(error);
    showToast('Could not remove image');
    return;
  }
  // Any displayer using the removed image falls back to the built-in default.
  let changed = false;
  state.settings.displayers.forEach(displayer => {
    if (displayer.defaultImagePath === path) {
      displayer.defaultImagePath = null;
      changed = true;
    }
  });
  // Anchor images live in the same pool.
  state.settings.attentionAnchors.forEach(anchor => {
    if (anchor.imagePath === path) {
      anchor.imagePath = null;
      changed = true;
    }
  });
  if (changed) {
    renderDisplayers();
    renderAnchors();
    await saveSettings();
  }
  await renderImagePool();
}

async function saveCurrentAsDefault(index) {
  const displayer = state.displayers[index];
  if (!displayer.item?.filePath || displayer.item.bundled) return;
  let savedPath;
  try {
    savedPath = await window.clipboardAPI.saveImageAsDefault(displayer.item.filePath);
  } catch (error) {
    console.error(error);
    showToast('Could not save the image');
    return;
  }
  state.settings.displayers[index].defaultImagePath = savedPath;
  state.settings.displayers[index].mode = 'defaultImage';
  renderDisplayers();
  if (await saveSettings()) showToast('Default saved');
}

async function clearDisplayer(index) {
  state.displayers[index].item = null;
  resetTransform(state.displayers[index], false);
  renderDisplayers();
}

function openAnchorManager(focusAnchorId = null) {
  reflowAnchorsActiveFirst();
  const anchors = state.settings.attentionAnchors;
  const lastIndex = Math.max(0, anchors.length - 1);
  let focusIndex = state.focusedAnchorIndex;
  if (focusAnchorId) {
    const found = anchors.findIndex(anchor => anchor.id === focusAnchorId);
    if (found >= 0) focusIndex = found;
  }
  state.focusedAnchorIndex = Math.max(0, Math.min(lastIndex, focusIndex || 0));
  state.anchorManagerOpen = true;
  setSettingsOpen(false);
  els.anchorManager.classList.add('open');
  els.anchorManager.setAttribute('aria-hidden', 'false');
  renderAnchorManager();
}

// Float active anchors to the top (stable) so the column order and the manager order
// agree after the menu is re-opened. Persists only when the order actually changes.
function reflowAnchorsActiveFirst() {
  const anchors = state.settings.attentionAnchors;
  const isActive = anchor => anchor.active && validAnchor(anchor);
  const reordered = [...anchors.filter(isActive), ...anchors.filter(anchor => !isActive(anchor))];
  if (reordered.some((anchor, i) => anchor !== anchors[i])) {
    state.settings.attentionAnchors = reordered;
    scheduleAnchorSave();
  }
}

function closeAnchorManager() {
  state.anchorManagerOpen = false;
  els.anchorManager.classList.remove('open');
  els.anchorManager.setAttribute('aria-hidden', 'true');
  // Same reason as closeImagePicker: every row carries a full-resolution anchor <img>, and
  // anchors are unlimited. openAnchorManager rebuilds the rows from state, and
  // state.focusedAnchorIndex survives independently, so nothing is lost by dropping them.
  els.anchorManagerList.replaceChildren();
}

function updateAnchorManagerCount() {
  const activeCount = configuredActiveAnchors().length;
  const total = state.settings.attentionAnchors.length;
  els.anchorManagerCount.textContent = `${activeCount}/${MAX_ACTIVE_ANCHORS} active · ${total} total`;
  els.btnClearActiveAnchors.disabled = activeCount === 0;
}

function renderAnchorManager() {
  // Several callers (addAnchor, deleteAnchor, clearActiveAnchors, updateAnchor) reach here
  // only after `await saveSettings()`, by which point Escape may have closed the panel.
  // Guarding once here keeps "rows exist only while open" true for every caller, present
  // and future, instead of repeating the check at each call site.
  if (!state.anchorManagerOpen) {
    els.anchorManagerList.replaceChildren();
    return;
  }
  updateAnchorManagerCount();
  const rows = state.settings.attentionAnchors.map((anchor, index) => createAnchorEditor(anchor, index));
  els.anchorManagerList.replaceChildren(...rows);
}

function createAnchorEditor(anchor, index) {
  const row = document.createElement('div');
  row.className = 'anchor-editor';
  row.tabIndex = 0;
  row.dataset.anchorId = anchor.id;
  row.classList.toggle('invalid', !validAnchor(anchor));
  row.classList.toggle('focused', index === state.focusedAnchorIndex);
  row.addEventListener('pointerdown', event => {
    if (event.target.tagName !== 'INPUT') {
      row.focus();
    }
    setFocusedAnchorIndex(index);
  });
  row.addEventListener('focus', () => setFocusedAnchorIndex(index));

  const handle = document.createElement('div');
  handle.className = 'anchor-drag-handle';
  handle.textContent = '⠿';
  handle.title = 'Drag to reorder';
  handle.addEventListener('pointerdown', event => startAnchorDrag(event, row));

  const active = document.createElement('input');
  active.type = 'checkbox';
  active.checked = anchor.active && validAnchor(anchor);
  active.title = 'Active';
  active.addEventListener('change', async () => {
    if (active.checked && !validAnchor(anchor)) {
      active.checked = false;
      showToast('Add content first');
      return;
    }
    if (active.checked && configuredActiveAnchors().length >= MAX_ACTIVE_ANCHORS) {
      active.checked = false;
      showToast(`Up to ${MAX_ACTIVE_ANCHORS} anchors can be active`);
      return;
    }
    await updateAnchor(index, { active: active.checked }, true);
  });

  const shapePreview = document.createElement('div');
  shapePreview.className = `anchor-shape-preview anchor-shape-${index % ANCHOR_SHAPE_VARIANTS} no-image`;
  shapePreview.title = 'Current abstract shape';
  applyShapePattern(shapePreview, anchor.shapePattern);
  shapePreview.addEventListener('click', () => generateAnchorShape(index));

  const imagePreview = document.createElement('button');
  imagePreview.className = 'anchor-image-preview';
  imagePreview.classList.toggle('empty', !anchor.imagePath);
  imagePreview.title = anchor.imagePath ? 'Current image' : 'No image';
  imagePreview.type = 'button';
  imagePreview.addEventListener('click', () => pickAnchorImage(index));

  if (anchor.imagePath) {
    const previewImage = document.createElement('img');
    previewImage.draggable = false;
    previewImage.src = window.clipboardAPI.assetUrl(anchor.imagePath);
    imagePreview.append(previewImage);
  }

  const emoji = document.createElement('input');
  emoji.type = 'text';
  emoji.className = 'emoji-input';
  // `maxLength` counts UTF-16 units, so a cap of 8 there rejects a single ZWJ emoji such as
  // 👨‍👩‍👧‍👦 (11 units). Leave the element's own limit loose and enforce the real limit —
  // 8 code points — in the input handler below.
  emoji.maxLength = ANCHOR_EMOJI_MAX_CODE_POINTS * 4;
  emoji.value = anchor.emoji || '';
  emoji.title = 'Emoji';
  emoji.addEventListener('input', () => {
    const trimmed = trimToCodePoints(emoji.value, ANCHOR_EMOJI_MAX_CODE_POINTS);
    if (trimmed !== emoji.value) emoji.value = trimmed;
    state.settings.attentionAnchors[index].emoji = trimmed;
    refreshEditor();
    updateAnchorsAfterLocalEdit();
  });
  emoji.addEventListener('change', saveSettings);

  const title = document.createElement('input');
  title.type = 'text';
  title.value = anchor.title || '';
  title.placeholder = 'Title';
  title.title = 'Title';
  title.addEventListener('input', () => {
    state.settings.attentionAnchors[index].title = title.value;
    refreshEditor();
    updateAnchorsAfterLocalEdit();
  });
  title.addEventListener('change', saveSettings);

  const imageState = document.createElement('span');
  imageState.className = 'anchor-image-state';
  imageState.textContent = anchor.imagePath ? 'Image set' : 'No image';
  imageState.title = anchor.imagePath || 'No image';

  const pick = document.createElement('button');
  pick.textContent = 'Pick';
  pick.title = 'Choose image';
  pick.addEventListener('click', () => pickAnchorImage(index));

  const paste = document.createElement('button');
  paste.textContent = 'Paste';
  paste.title = 'Paste image from clipboard';
  paste.addEventListener('click', () => pasteAnchorImage(index));

  const shape = document.createElement('button');
  shape.textContent = 'Shape';
  shape.title = 'Generate abstract shape pattern';
  shape.addEventListener('click', () => generateAnchorShape(index));

  const remove = document.createElement('button');
  remove.className = 'anchor-remove-image';
  remove.textContent = '×';
  remove.title = 'Remove image';
  remove.disabled = !anchor.imagePath;
  remove.addEventListener('click', () => updateAnchor(index, { imagePath: null }, true));

  const deleteAnchorBtn = document.createElement('button');
  deleteAnchorBtn.className = 'anchor-delete';
  deleteAnchorBtn.textContent = '🗑';
  deleteAnchorBtn.title = 'Delete anchor';
  deleteAnchorBtn.addEventListener('click', () => deleteAnchor(index));

  row.append(handle, active, shapePreview, imagePreview, emoji, title, imageState, pick, paste, shape, remove, deleteAnchorBtn);
  return row;

  function refreshEditor() {
    const current = state.settings.attentionAnchors[index];
    const isValid = validAnchor(current);
    row.classList.toggle('invalid', !isValid);
    active.checked = current.active && isValid;
    updateAnchorManagerCount();
  }
}

function randomInt(min, max) {
  return Math.floor(min + Math.random() * (max - min + 1));
}

function hsl(hue, saturation, lightness, alpha = 1) {
  return `hsl(${Math.round(hue)} ${Math.round(saturation)}% ${Math.round(lightness)}% / ${alpha})`;
}

function generateShapePattern() {
  const hue = randomInt(0, 359);
  const accentA = (hue + randomInt(24, 52)) % 360;
  const accentB = (hue + randomInt(126, 168)) % 360;
  const accentC = (hue + randomInt(198, 238)) % 360;
  return {
    bg: hsl(hue, randomInt(28, 42), randomInt(11, 18)),
    a: hsl(accentA, randomInt(58, 76), randomInt(56, 68), 0.48),
    b: hsl(accentB, randomInt(48, 68), randomInt(48, 62), 0.42),
    c: hsl(accentC, randomInt(34, 58), randomInt(70, 82), 0.16),
    p1: `${randomInt(18, 34)}% ${randomInt(18, 38)}%`,
    p2: `${randomInt(62, 82)}% ${randomInt(58, 78)}%`,
    p3: `${randomInt(42, 68)}% ${randomInt(32, 58)}%`,
    s1: `${randomInt(12, 20)}%`,
    s2: `${randomInt(17, 26)}%`,
    angle: `${randomInt(18, 72)}deg`,
  };
}

async function generateAnchorShape(index) {
  if (await updateAnchor(index, { shapePattern: generateShapePattern() }, true)) showToast('Shape generated');
}

function setFocusedAnchorIndex(index) {
  const lastIndex = Math.max(0, state.settings.attentionAnchors.length - 1);
  state.focusedAnchorIndex = Math.max(0, Math.min(lastIndex, index));
  [...els.anchorManagerList.children].forEach((row, rowIndex) => {
    row.classList.toggle('focused', rowIndex === state.focusedAnchorIndex);
  });
}

function updateAnchorsAfterLocalEdit() {
  renderAnchors();
  renderHistory();
  applySettingsClasses();
  scheduleAnchorSave();
}

function scheduleAnchorSave() {
  clearTimeout(state.anchorSaveTimer);
  state.anchorSaveTimer = setTimeout(() => {
    saveSettings();
  }, 350);
}

async function updateAnchor(index, patch, rerenderManager = false) {
  const current = state.settings.attentionAnchors[index];
  state.settings.attentionAnchors[index] = { ...current, ...patch };
  if (state.selectedAnchorId === current.id && !validAnchor(state.settings.attentionAnchors[index])) {
    state.selectedAnchorId = null;
  }
  renderAnchors();
  renderHistory();
  const saved = await saveSettings();
  if (rerenderManager && state.anchorManagerOpen) renderAnchorManager();
  return saved;
}

async function pickAnchorImage(index) {
  let filePath = null;
  try {
    filePath = await window.clipboardAPI.pickImage();
  } catch (error) {
    console.error(error);
    showToast('Could not open file picker');
    return;
  }
  if (!filePath) return;

  try {
    const imagePath = await window.clipboardAPI.addDefaultImage(filePath);
    if (await updateAnchor(index, { imagePath }, true)) showToast('Image set');
  } catch (error) {
    console.error(error);
    showToast('Could not add image');
  }
}

async function pasteAnchorImage(index) {
  let imagePath = null;
  try {
    imagePath = await window.clipboardAPI.pasteDefaultImage();
  } catch (error) {
    console.error(error);
    showToast('Could not paste image');
    return;
  }
  if (!imagePath) {
    showToast('No image on clipboard');
    return;
  }
  if (await updateAnchor(index, { imagePath }, true)) showToast('Image set');
}

async function addAnchor() {
  state.settings.attentionAnchors.push(blankAnchor());
  state.focusedAnchorIndex = state.settings.attentionAnchors.length - 1;
  renderAnchors();
  renderHistory();
  await saveSettings();
  renderAnchorManager();
  const rows = els.anchorManagerList.children;
  const newRow = rows[rows.length - 1];
  if (newRow) {
    newRow.scrollIntoView({ block: 'nearest' });
    const titleInput = newRow.querySelector('input[type="text"]:not(.emoji-input)');
    if (titleInput) titleInput.focus();
  }
}

// Pointer-based drag-and-drop reordering for manager rows. The dragged row is moved
// among its siblings as the pointer crosses each row's midpoint; holding near the top
// or bottom edge auto-scrolls the list when there are enough rows to scroll.
function startAnchorDrag(event, row) {
  if (event.button != null && event.button !== 0) return;
  event.preventDefault();
  const list = els.anchorManagerList;
  const EDGE = 36;
  const SCROLL_SPEED = 9;
  let pointerY = event.clientY;
  let scrollDir = 0;
  let rafId = null;

  row.classList.add('dragging');
  document.body.classList.add('anchor-dragging');

  function repositionRow() {
    const siblings = [...list.querySelectorAll('.anchor-editor')].filter(item => item !== row);
    const before = siblings.find(item => {
      const rect = item.getBoundingClientRect();
      return pointerY < rect.top + rect.height / 2;
    });
    if (before) {
      if (before.previousElementSibling !== row) list.insertBefore(row, before);
    } else if (list.lastElementChild !== row) {
      list.append(row);
    }
  }

  function tick() {
    if (scrollDir !== 0 && list.scrollHeight > list.clientHeight) {
      list.scrollTop += scrollDir * SCROLL_SPEED;
      repositionRow();
    }
    rafId = requestAnimationFrame(tick);
  }

  function onMove(moveEvent) {
    pointerY = moveEvent.clientY;
    const rect = list.getBoundingClientRect();
    if (pointerY < rect.top + EDGE) scrollDir = -1;
    else if (pointerY > rect.bottom - EDGE) scrollDir = 1;
    else scrollDir = 0;
    repositionRow();
  }

  function onUp() {
    document.removeEventListener('pointermove', onMove);
    document.removeEventListener('pointerup', onUp);
    cancelAnimationFrame(rafId);
    row.classList.remove('dragging');
    document.body.classList.remove('anchor-dragging');
    commitAnchorOrderFromDom(row.dataset.anchorId);
  }

  document.addEventListener('pointermove', onMove);
  document.addEventListener('pointerup', onUp);
  rafId = requestAnimationFrame(tick);
}

async function commitAnchorOrderFromDom(focusAnchorId = null) {
  // A drag can outlive the panel: Escape closes the manager while the pointer is still down,
  // and the rows go with it. There is then no DOM order to read — and none to lose, since a
  // drag only ever reorders nodes, never state. Bail rather than fall into the mismatch
  // branch below, which would re-render rows into a closed panel.
  if (!state.anchorManagerOpen) return;
  const ids = [...els.anchorManagerList.querySelectorAll('.anchor-editor')].map(item => item.dataset.anchorId);
  const byId = new Map(state.settings.attentionAnchors.map(anchor => [anchor.id, anchor]));
  const reordered = ids.map(id => byId.get(id)).filter(Boolean);
  if (reordered.length !== state.settings.attentionAnchors.length) {
    // DOM and state disagree (shouldn't happen) — just re-render from state.
    renderAnchorManager();
    return;
  }
  const changed = reordered.some((anchor, i) => anchor !== state.settings.attentionAnchors[i]);
  state.settings.attentionAnchors = reordered;
  if (focusAnchorId) {
    const i = reordered.findIndex(anchor => anchor.id === focusAnchorId);
    if (i >= 0) state.focusedAnchorIndex = i;
  }
  if (changed) {
    renderAnchors();
    renderHistory();
    await saveSettings();
  }
  renderAnchorManager();
}

async function deleteAnchor(index) {
  const list = state.settings.attentionAnchors;
  const removed = list[index];
  if (!removed) return;
  list.splice(index, 1);
  // Keep at least one row so the manager is never empty and an anchor can always be added.
  if (list.length === 0) list.push(blankAnchor());
  if (state.selectedAnchorId === removed.id) state.selectedAnchorId = null;
  state.focusedAnchorIndex = Math.max(0, Math.min(index, list.length - 1));
  renderAnchors();
  renderHistory();
  await saveSettings();
  renderAnchorManager();
}

async function clearActiveAnchors() {
  state.settings.attentionAnchors = state.settings.attentionAnchors.map(anchor => ({
    ...anchor,
    active: false,
  }));
  state.selectedAnchorId = null;
  renderAnchors();
  renderHistory();
  await saveSettings();
  renderAnchorManager();
}

async function toggleDualDisplayers() {
  state.settings.dualDisplayers = !state.settings.dualDisplayers;
  if (!state.settings.dualDisplayers) state.settings.activeDisplayer = 0;
  applySettingsClasses();
  renderDisplayers();
  await saveSettings();
}

// Hides the whole displayers column (both displayers) rather than just going from two down to
// one. Kept separate from dualDisplayers so re-enabling restores whatever 1-vs-2 state it had.
async function setDisplayersEnabled(enabled) {
  state.settings.displayersEnabled = enabled;
  applySettingsClasses();
  await saveSettings();
  // Only relaxes/restores the native minimum width; never resizes the window itself.
  await window.clipboardAPI.setDisplayersEnabledWindowConstraint(enabled).catch(() => {});
}

async function toggleDisplayersEnabled() {
  await setDisplayersEnabled(!state.settings.displayersEnabled);
}

async function drainClipboardQueue() {
  if (state.drainInFlight) {
    // A drain's `await` can be frozen by a WebView2 suspend / sleep-wake and never settle,
    // which would wedge this flag true forever and silently stop every future drain (captures
    // then pile up unseen in the backend's pending queue). If we've been "in flight" far
    // longer than any real drain could take, treat the old one as dead and fall through so
    // draining can resume on its own.
    //
    // What was announced just now may have missed the list already on its way here. Look again
    // when that has arrived, or the item waits for the backstop poll: up to 5 seconds.
    state.drainAgain = true;
    if (Date.now() - state.drainStartedAt < DRAIN_STUCK_MS) return;
  }
  state.drainInFlight = true;
  state.drainAgain = false;
  state.drainStartedAt = Date.now();
  try {
    const items = await window.clipboardAPI.drainClipboardItems();
    // A backlog (after a sleep, say) comes in at once; only its newest item is shown arriving.
    items.forEach((item, i) => addHistoryItem(item, { animate: i === items.length - 1 }));
  } catch {
    // Clipboard contention is normal on Windows; the next tick gets another chance.
  } finally {
    state.drainInFlight = false;
  }
  if (state.drainAgain) await drainClipboardQueue();
}

function scheduleClipboardFallbackDrain() {
  clearTimeout(state.pollTimer);
  state.pollTimer = setTimeout(async () => {
    await drainClipboardQueue();
    scheduleClipboardFallbackDrain();
  }, CLIPBOARD_FALLBACK_POLL_MS);
}

// Long-session / sleep-wake recovery. WebView2 throttles or fully suspends JS for a window
// that is occluded or asleep, and the clipboard-items-ready event bridge can go quiet across
// a suspend. Whenever the window becomes active again (visible or focused — i.e. exactly when
// the user looks at it after a resume), clear any wedged in-flight flag and immediately drain
// everything the backend captured while we were out, rather than waiting for the backstop
// poll. Resetting the flag is safe: the backend drains its pending queue atomically, so a
// genuinely concurrent drain just gets an empty list, and addHistoryItem dedupes by
// fingerprint anyway.
function recoverClipboardDrain() {
  state.drainInFlight = false;
  drainClipboardQueue();
}

async function startClipboardDrain() {
  await drainClipboardQueue();
  tileMotion.start();
  try {
    state.clipboardUnlisten = await window.clipboardAPI.onClipboardItemsReady(drainClipboardQueue);
  } catch {
    // Event wiring is unavailable — the backstop poll below still keeps the app working.
  }
  // The clipboard-items-ready event is the fast path, but it can go quiet across a WebView2
  // suspend / sleep-wake. Run a low-frequency backstop poll ALWAYS (not only when event wiring
  // fails): it drains the in-memory pending queue (no clipboard access, so far cheaper than the
  // old clipboard poll and silent when nothing is pending), catching anything the event bridge
  // missed — including the second-monitor case where the window never loses or regains focus,
  // so the visibility/focus recovery below never fires.
  scheduleClipboardFallbackDrain();
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'visible') recoverClipboardDrain();
  });
  window.addEventListener('focus', recoverClipboardDrain);
}

function setSettingsOpen(open) {
  state.settingsOpen = open;
  // The stamp confirmation names coordinates the window may have left since; it must not
  // read as still true the next time the panel is opened.
  if (!open) els.defaultPositionNote.textContent = '';
  applySettingsClasses();
}

function bindChrome() {
  document.addEventListener('contextmenu', event => {
    event.preventDefault();
  });
  els.titleDrag.addEventListener('mousedown', event => {
    if (event.button === 0) saveWindowSoonAfterDrag();
  });
  els.hiddenDragStrip.addEventListener('mousedown', event => {
    if (event.button === 0) saveWindowSoonAfterDrag();
  });
  els.btnDisplayers.addEventListener('click', toggleDisplayersEnabled);
  els.btnDual.addEventListener('click', toggleDualDisplayers);
  els.btnMirror.addEventListener('click', async () => {
    state.settings.mirrorUi = !state.settings.mirrorUi;
    applySettingsClasses();
    await saveSettings();
  });
  els.btnTopbar.addEventListener('click', toggleTopbar);
  els.btnSettings.addEventListener('click', event => {
    event.stopPropagation();
    setSettingsOpen(!state.settingsOpen);
  });
  els.btnSettingsClose.addEventListener('click', event => {
    event.stopPropagation();
    setSettingsOpen(false);
  });
  els.settingsPanel.addEventListener('click', event => event.stopPropagation());
  els.btnAddDefaultImage.addEventListener('click', addToPool);
  els.btnPasteDefaultImage.addEventListener('click', pasteToPool);
  els.btnImagePickerClose.addEventListener('click', closeImagePicker);
  els.imagePicker.addEventListener('click', event => {
    if (event.target === els.imagePicker) closeImagePicker();
  });
  els.btnSaveDefaultPosition.addEventListener('click', event => {
    event.stopPropagation();
    saveDefaultWindowPosition();
  });
  els.btnAttentionAnchors.addEventListener('click', event => {
    event.stopPropagation();
    openAnchorManager();
  });
  els.btnAddAnchor.addEventListener('click', addAnchor);
  els.btnClearActiveAnchors.addEventListener('click', clearActiveAnchors);
  els.btnAnchorManagerClose.addEventListener('click', closeAnchorManager);
  els.anchorManager.addEventListener('click', event => {
    if (event.target === els.anchorManager) closeAnchorManager();
  });
  els.btnClearAnchors.addEventListener('click', event => {
    event.stopPropagation();
    clearActiveAnchors();
  });
  els.anchorColumn.addEventListener('dblclick', event => {
    if (event.target.closest('#btn-clear-anchors')) return;
    event.preventDefault();
    event.stopPropagation();
    const tile = event.target.closest('.anchor-item');
    openAnchorManager(tile?.dataset.anchorId || null);
  });
  els.settingDisplayersEnabled.addEventListener('change', async () => {
    await setDisplayersEnabled(els.settingDisplayersEnabled.checked);
  });
  els.settingDualDisplayers.addEventListener('change', async () => {
    state.settings.dualDisplayers = els.settingDualDisplayers.checked;
    if (!state.settings.dualDisplayers) state.settings.activeDisplayer = 0;
    applySettingsClasses();
    renderDisplayers();
    await saveSettings();
  });
  els.settingMirrorUi.addEventListener('change', async () => {
    state.settings.mirrorUi = els.settingMirrorUi.checked;
    applySettingsClasses();
    await saveSettings();
  });
  els.settingThumbnailFill.addEventListener('change', async () => {
    state.settings.thumbnailZoomToFill = els.settingThumbnailFill.checked;
    applyPreviewFillSettings();
    if (await saveSettings()) showToast(state.settings.thumbnailZoomToFill ? 'Previews fill their cell' : 'Previews shown at natural size');
  });
  els.settingPortraitTopBias.addEventListener('change', async () => {
    state.settings.portraitTopBias = els.settingPortraitTopBias.checked;
    applyPreviewFillSettings();
    if (await saveSettings()) showToast(state.settings.portraitTopBias ? 'Portraits focus on top (faces)' : 'Portraits centered');
  });
  els.historyColumnsControl.addEventListener('click', async event => {
    const button = event.target.closest('[data-columns]');
    if (!button) return;
    const columns = clamp(Number(button.dataset.columns), HISTORY_COLUMNS_MIN, HISTORY_COLUMNS_MAX);
    if (columns === state.settings.historyColumns) return;
    state.settings.historyColumns = columns;
    applyHistoryColumnsControl();
    renderHistory();
    await saveSettings();
  });
  if (els.settingOpenedImageSize) {
    // Live-update the label as the slider is dragged; persist only on release/commit.
    els.settingOpenedImageSize.addEventListener('input', () => {
      const value = normalizeOpenedImageSize(els.settingOpenedImageSize.value);
      state.settings.openedImageSize = value;
      if (els.openedImageSizeValue) {
        els.openedImageSizeValue.textContent = openedImageSizeLabelText(value);
      }
    });
    els.settingOpenedImageSize.addEventListener('change', async () => {
      state.settings.openedImageSize = normalizeOpenedImageSize(els.settingOpenedImageSize.value);
      applyOpenedImageSizeControl();
      if (await saveSettings()) showToast(`Images open at ${openedImageSizeLabelText(state.settings.openedImageSize).toLowerCase()}`);
    });
  }
  if (els.settingOpenedImageScreenCap) {
    els.settingOpenedImageScreenCap.addEventListener('input', () => {
      const value = normalizeOpenedImageScreenCap(els.settingOpenedImageScreenCap.value);
      state.settings.openedImageScreenCap = value;
      if (els.openedImageScreenCapValue) {
        els.openedImageScreenCapValue.textContent = openedImageScreenCapLabelText(value);
      }
    });
    els.settingOpenedImageScreenCap.addEventListener('change', async () => {
      state.settings.openedImageScreenCap = normalizeOpenedImageScreenCap(els.settingOpenedImageScreenCap.value);
      applyOpenedImageScreenCapControl();
      if (!await saveSettings()) return;
      const value = state.settings.openedImageScreenCap;
      showToast(value >= OPENED_IMAGE_SCREEN_CAP_MAX
        ? 'Opened images: no screen cap'
        : `Opened images: at most ${value}% of the screen`);
    });
  }
  els.previewBiasControl.addEventListener('pointerdown', event => {
    const button = event.target.closest('[data-bias-direction]');
    if (button && !button.disabled) {
      event.preventDefault();
      startPreviewBiasRepeat(button.dataset.biasDirection);
    }
  });
  els.previewBiasControl.addEventListener('click', event => {
    if (event.target.closest('#preview-bias-display')) resetPreviewBias();
  });
  els.previewBiasControl.addEventListener('pointerleave', stopPreviewBiasRepeat);
  document.addEventListener('pointerup', stopPreviewBiasRepeat);
  document.addEventListener('pointercancel', stopPreviewBiasRepeat);
  els.settingHideTopbarStartup.addEventListener('change', async () => {
    state.settings.hideTopbarOnStartup = els.settingHideTopbarStartup.checked;
    if (await saveSettings()) showToast(state.settings.hideTopbarOnStartup ? 'Top bar will hide on startup' : 'Top bar will show on startup');
  });
  els.settingRememberWindowPosition.addEventListener('change', async () => {
    state.settings.rememberWindowPosition = els.settingRememberWindowPosition.checked;
    if (!await saveSettings()) return;
    if (state.settings.rememberWindowPosition) {
      await window.clipboardAPI.saveWindowState().catch(() => {});
    }
    showToast(state.settings.rememberWindowPosition ? 'Window position will restore on startup' : 'Window position restore disabled');
  });
  els.settingHideWindowBorder.addEventListener('change', async () => {
    state.settings.hideWindowBorder = els.settingHideWindowBorder.checked;
    applySettingsClasses();
    window.windowFrame.set(state.settings.hideWindowBorder);
    if (await saveSettings()) showToast(state.settings.hideWindowBorder ? 'Windows border hidden' : 'Windows border shown');
  });
  els.settingExpandBorderlessEdges.addEventListener('change', async () => {
    state.settings.expandBorderlessEdges = els.settingExpandBorderlessEdges.checked;
    applySettingsClasses();
    const saved = await saveSettings();
    await window.clipboardAPI.adjustWindowBorderlessEdges(state.settings.expandBorderlessEdges).catch(() => {});
    if (!saved) return;
    await window.clipboardAPI.saveWindowState().catch(() => {});
    showToast(state.settings.expandBorderlessEdges ? 'Borderless edges expanded' : 'Borderless edges restored');
  });
  els.settingAttentionAnchors.addEventListener('change', async () => {
    const enabled = els.settingAttentionAnchors.checked;
    if (!enabled) {
      await restoreHiddenHistory();
    }
    state.settings.attentionAnchorsEnabled = enabled;
    state.selectedAnchorId = null;
    renderAnchors();
    renderHistory();
    applySettingsClasses();
    await saveSettings();
  });
  els.btnMinimize.addEventListener('click', () => window.clipboardAPI.minimize());
  els.btnClose.addEventListener('click', async () => {
    await window.clipboardAPI.saveWindowState().catch(() => {});
    window.clipboardAPI.close();
  });
  els.btnCoverItems.addEventListener('click', event => {
    event.stopPropagation();
    toggleItemsCovered();
  });
  els.btnClear.addEventListener('click', () => {
    state.history = [];
    state.selectedId = null;
    state.selectedItemSnapshot = null;
    // The cache files are about to be deleted, so a displayer still showing a history image
    // would turn into a broken tile that cannot be copied. Sticky ones holding a history image
    // go too; sticky text, anchors and default images stay. A selected anchor is not history,
    // so it keeps both its highlight and its place in the displayers.
    clearClipboardDisplayers({ includeStickyHistoryImages: true, keepAnchors: true });
    renderHistory();
    // Also drop any queued items on the backend and purge the cached image files,
    // otherwise drained items repopulate and the cache grows unbounded for the session.
    window.clipboardAPI.clearHistory().catch(() => {});
  });

  document.addEventListener('click', () => {
    els.contextMenu.classList.remove('open');
    setSettingsOpen(false);
  });
  // Cell size changes with the window, the top bar, the displayers and the scrollbar, so the
  // per-image px bias and the text line counts have to be recomputed.
  new ResizeObserver(() => {
    fitTileText();
    applyAllThumbBias();
  }).observe(els.historyGrid);
  // The geometry save used to hang off `resize` and `blur` here. Neither is a
  // placement signal: `blur` fires when another window takes focus, when the
  // screen locks, and — the case that did the damage — when a display topology
  // change sweeps the desktop, which blurs every window at once. `resize` has
  // the same defect via WM_DPICHANGED. It now runs in Rust off WM_EXITSIZEMOVE,
  // the end of Windows' modal size/move loop, which only a gesture the *user*
  // made ever enters. Full account:
  // D:\Users\slaur\Documents\claude-config-archive\app-window-positions-sim-racing-topology-2026-08-29.md
  window.addEventListener('blur', () => showSelection(false));
  window.addEventListener('beforeunload', () => {
    clearTimeout(state.anchorSaveTimer);
    clearTimeout(state.pollTimer);
    if (typeof state.clipboardUnlisten === 'function') state.clipboardUnlisten();
    window.clipboardAPI.saveWindowState().catch(() => {});
    if (state.settingsLoaded) window.clipboardAPI.saveSettings(state.settings).catch(() => {});
  });
}

async function toggleTopbar() {
  state.settings.topbarVisible = !state.settings.topbarVisible;
  applySettingsClasses();
  await saveSettings();
}

function bindKeyboard() {
  document.addEventListener('keydown', async event => {
    if (state.anchorManagerOpen) {
      if (event.key === 'Escape') {
        event.preventDefault();
        closeAnchorManager();
      } else if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'v' && !isTextInput(event.target)) {
        event.preventDefault();
        await pasteAnchorImage(state.focusedAnchorIndex);
      }
      return;
    }

    // While the image picker overlay is open, only Escape (to close it) is handled.
    if (state.imagePickerOpen) {
      if (event.key === 'Escape') {
        event.preventDefault();
        closeImagePicker();
      } else if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'v') {
        event.preventDefault();
        pasteToPool();
      }
      return;
    }

    const key = event.key.toLowerCase();
    if (event.shiftKey && key === 'q' && !event.ctrlKey && !event.altKey && !event.metaKey) {
      event.preventDefault();
      await toggleTopbar();
      return;
    }

    // H (Shift+H too) toggles the ◐ cover over the clipboard items.
    if (key === 'h' && !event.ctrlKey && !event.altKey && !event.metaKey && !isTextInput(event.target)) {
      event.preventDefault();
      toggleItemsCovered();
      return;
    }

    if (event.ctrlKey && key === 'c') {
      event.preventDefault();
      const item = itemForCopyShortcut();
      if (!item) return;
      if (item.bundled) {
        showToast('Bundled default is display-only');
        return;
      }
      // Raise only real history items; an anchor or a default image is not in the history.
      if (state.history.some(existing => existing.id === item.id)) await copyAndRaise(item);
      else await copyDisplayed({ item });
      return;
    }

    // These keys belong to a focused slider (Opened image size) or checkbox, not the grid.
    if (/^(Arrow|Page|Home$|End$)/.test(event.key) && event.target instanceof HTMLInputElement) return;

    switch (event.key) {
      case 'ArrowUp':
      case 'ArrowDown':
      case 'ArrowLeft':
      case 'ArrowRight':
      case 'PageUp':
      case 'PageDown':
      case 'Home':
      case 'End':
        event.preventDefault();
        moveSelection(event.key, { repeat: event.repeat });
        break;
      case 'Delete':
        event.preventDefault();
        deleteSelected();
        break;
      case 'Escape':
        event.preventDefault();
        if (state.settingsOpen) {
          setSettingsOpen(false);
          break;
        }
        deselectAll();
        break;
      case 'c':
      case 'C':
        if (!event.ctrlKey && !event.metaKey) {
          event.preventDefault();
          resetTransform(activeDisplayer());
        }
        break;
    }
  });
}

// Visual-only privacy cover over the history grid and displayers. Session-only on purpose:
// history itself is not persisted across restarts, so there is nothing to keep hidden.
function toggleItemsCovered(force) {
  const covered = typeof force === 'boolean' ? force : !els.body.classList.contains('items-covered');
  els.body.classList.toggle('items-covered', covered);
  els.btnCoverItems.setAttribute('aria-pressed', covered ? 'true' : 'false');
  els.btnCoverItems.title = covered ? 'Show clipboard items (H)' : 'Hide clipboard items (H)';
}

function isTextInput(target) {
  return target instanceof HTMLInputElement && target.type === 'text';
}

async function init() {
  const stored = await loadSettings();
  state.settingsLoaded = !!stored;
  state.settings = normalizeSettings(stored || defaultSettings());
  state.settings.topbarVisible = !state.settings.hideTopbarOnStartup;
  applySettingsClasses();
  window.windowFrame.set(state.settings.hideWindowBorder);
  buildDisplayers();
  bindChrome();
  bindKeyboard();
  motion.menu(document.getElementById('animation-menu'), [
    { id: 'copy', label: 'Copied item', title: 'Copying an item raises its tile and marks it, instead of a "Copied" message. One that is on the clipboard already is only marked' },
    { id: 'arrive', label: 'New item', title: 'A new item inks in while the others make room for it' },
  ], 'settings-action');
  setActiveDisplayer(state.settings.activeDisplayer);
  renderAnchors();
  renderHistory();
  // Window position is restored natively at startup (see src-tauri setup), so there is no
  // JS restore here — doing both caused a visible jump on launch.
  if (state.settings.expandBorderlessEdges && (!state.settings.rememberWindowPosition || !state.settings.window)) {
    await window.clipboardAPI.adjustWindowBorderlessEdges(true).catch(() => {});
    await window.clipboardAPI.saveWindowState().catch(() => {});
  }
  startClipboardDrain();
  if (!stored) showToast('The settings file could not be read. These are the defaults, and changes are not saved.', PROBLEM_TOAST_MS);
  window.clipboardAPI.onSettingsNotice(showSettingsNotice)?.catch(() => {});
  showSettingsNotice();
}

async function start() {
  // The Tauri bridge is normally injected before this runs, but at early boot it can lag a
  // few ticks. Wait briefly so a transient timing gap never kills the app outright.
  for (let attempt = 0; attempt < 20 && !window.clipboardAPI.isReady(); attempt += 1) {
    await new Promise(resolve => setTimeout(resolve, 50));
  }
  try {
    await init();
  } catch (error) {
    console.error('Initialization failed', error);
  } finally {
    // The window starts hidden; always reveal it so a failure never leaves a black frame.
    window.clipboardAPI.show().catch(() => {});
  }
}

start();
