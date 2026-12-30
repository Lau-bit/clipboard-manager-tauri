'use strict';

// Resolve the Tauri bridge lazily (at call time) rather than once at module load.
// With `withGlobalTauri` it is normally injected before this script runs, but at early
// boot the injection can lag a tick; reading it on demand keeps a transient gap from
// permanently breaking every API call.
function bridge() {
  return window.__TAURI__;
}

function invoke(command, args) {
  const fn = bridge()?.core?.invoke;
  if (!fn) return Promise.reject(new Error(`Tauri API not ready for "${command}"`));
  return fn(command, args);
}

const IMAGE_FILTERS = [
  {
    name: 'Image Files',
    extensions: ['jpg', 'jpeg', 'png', 'gif', 'bmp', 'webp', 'ico'],
  },
  { name: 'All Files', extensions: ['*'] },
];

window.clipboardAPI = {
  isReady: () => !!bridge()?.core?.invoke,
  assetUrl: filePath => {
    const convert = bridge()?.core?.convertFileSrc;
    return convert ? convert(filePath) : '';
  },
  loadSettings: () => invoke('load_settings'),
  saveSettings: settings => invoke('save_settings', { settings }),
  takeSettingsNotice: () => invoke('take_settings_notice'),
  onSettingsNotice: handler => bridge()?.event?.listen('settings-notice', handler),
  // Two records, two calls: `saveWindowState` writes only "where I left it"; the explicit
  // stamp below is the only thing that may move the window's home (`windowDefault`).
  saveWindowState: () => invoke('save_window_state'),
  saveDefaultWindowState: () => invoke('save_default_window_state'),
  adjustWindowBorderlessEdges: expand => invoke('adjust_window_borderless_edges', { expand }),
  setDisplayersEnabledWindowConstraint: enabled => invoke('set_displayers_enabled_window_constraint', { enabled }),
  drainClipboardItems: () => invoke('drain_clipboard_items'),
  onClipboardItemsReady: handler => {
    const listen = bridge()?.event?.listen;
    if (!listen) return Promise.reject(new Error('Tauri event API not ready'));
    return listen('clipboard-items-ready', handler);
  },
  clearHistory: () => invoke('clear_history'),
  // The cached files on show here, so the backend's cache trim leaves them alone.
  setShownFiles: paths => invoke('set_shown_files', { paths }),
  loadHiddenHistory: () => invoke('load_hidden_history'),
  saveHiddenHistory: items => invoke('save_hidden_history', { items }),
  copyItem: item => invoke('copy_item_to_clipboard', {
    kind: item.kind,
    text: item.text || null,
    filePath: item.filePath || null,
  }),
  saveImageAsDefault: filePath => invoke('save_image_as_default', { filePath }),
  listDefaultImages: () => invoke('list_default_images'),
  addDefaultImage: filePath => invoke('add_default_image', { filePath }),
  removeDefaultImage: filePath => invoke('remove_default_image', { filePath }),
  pasteDefaultImage: () => invoke('paste_default_image'),
  openImageWindow: (path, cursorX, cursorY, naturalWidth, naturalHeight) => invoke('open_image_window', {
    path,
    cursorX,
    cursorY,
    naturalW: naturalWidth,
    naturalH: naturalHeight,
  }),
  getAssignedImagePath: () => invoke('get_assigned_image_path'),
  // Viewing log (src-tauri/src/view_log.rs). Never worth an error in the user's face.
  viewLogShow: () => invoke('view_log_show').catch(() => {}),
  viewLogZoomed: () => invoke('view_log_zoomed').catch(() => {}),
  // The saved file behind a history image: its name only, looked up by the cached copy's path.
  originalFileName: filePath => invoke('original_file_name', { filePath }),
  showOriginalInExplorer: filePath => invoke('show_original_in_explorer', { filePath }),
  openTextInEditor: text => invoke('open_text_in_editor', { text }),
  pickImage: async () => {
    const dialog = bridge()?.dialog;
    if (!dialog) throw new Error('Dialog API not ready');
    const selected = await dialog.open({
      multiple: false,
      directory: false,
      filters: IMAGE_FILTERS,
      title: 'Add image to pool',
    });
    return Array.isArray(selected) ? selected[0] || null : selected;
  },
  minimize: () => invoke('window_minimize'),
  minimizeAllImageWindows: () => invoke('minimize_all_image_windows'),
  toggleImageWindowsAlwaysOnTop: () => invoke('toggle_image_windows_always_on_top'),
  getImageWindowsAlwaysOnTop: () => invoke('get_image_windows_always_on_top'),
  close: () => invoke('window_close'),
  show: () => invoke('window_show'),
  startWindowDrag: () => invoke('window_start_drag'),
};
