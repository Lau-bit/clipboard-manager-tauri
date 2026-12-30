mod shared_style;
mod originals;
mod settings_file;
mod source_app;
mod view_log;

use arboard::{Clipboard, ImageData};
use image::{
    codecs::png::{CompressionType, FilterType, PngEncoder},
    imageops, ColorType, ImageEncoder, ImageFormat, ImageReader, Limits, RgbaImage,
};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    cell::Cell,
    collections::{hash_map::DefaultHasher, HashMap, HashSet, VecDeque},
    fs::{self, File},
    hash::{Hash, Hasher},
    io::{self, BufReader},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
        mpsc::{self, Receiver},
        Arc, Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{
    utils::config::Color, AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, Position, Size,
    WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};

#[cfg(windows)]
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
#[cfg(windows)]
use windows_sys::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DwmSetWindowAttribute, DWMWA_BORDER_COLOR,
};
#[cfg(windows)]
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
#[cfg(windows)]
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
};
#[cfg(windows)]
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
#[cfg(windows)]
use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetWindowLongPtrW,
    GetWindowRect, IsIconic, IsZoomed, KillTimer, PostQuitMessage, RegisterClassW, SetTimer,
    SetWindowLongPtrW, TranslateMessage, GWLP_USERDATA, HWND_MESSAGE, MSG, WM_CLIPBOARDUPDATE,
    WM_DESTROY, WM_TIMER, WNDCLASSW,
};

const HISTORY_CACHE_DIR: &str = "clipboard-history";
const DEFAULTS_DIR: &str = "default-images";
const SETTINGS_FILE: &str = "settings.json";
const HIDDEN_HISTORY_FILE: &str = "attention-anchor-hidden-history.json";
const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "gif", "bmp", "webp", "ico"];

/// Where `open_text_in_editor` spills a text item so the OS text editor can open it. Named
/// here rather than inline because the wipe at startup has to name the same directory.
const TEXT_EDITOR_TEMP_DIR: &str = "clipboard-manager-text";

/// Clipboard text longer than this is truncated at capture. Without a cap, one enormous copy
/// (a database dump) is held in the pending queue and shipped whole over IPC. High enough for a
/// long log, because what is cut here is also missing when the item is copied back; at 256 KB,
/// the cap until 2026-12-30, that was a quarter of a 1 MB log.
const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;

/// Ceilings for decoding an image that arrived from outside the app. A clipboard manager
/// decodes whatever the user happens to copy without anyone clicking anything, so a small
/// file declaring enormous dimensions is a decompression bomb aimed at a passive reader.
///
/// The allocation is the guard. The edge only has to be sane: long screenshots pass 16,384 px,
/// and a file taller than this was silently left out of the history.
const MAX_DECODE_EDGE: u32 = 32_768;
const MAX_DECODE_ALLOC: u64 = 512 * 1024 * 1024;

/// A file offered to the shared pool larger than this is refused before it is decoded.
const MAX_POOL_IMAGE_BYTES: u64 = 64 * 1024 * 1024;

/// How long a *text* entry may survive in the anchor hidden-history. Image entries are bounded
/// by their cache file, which the startup wipe removes; text has no such backing file, so
/// without this a copied secret sits in the roaming profile indefinitely.
const HIDDEN_HISTORY_TEXT_TTL_MS: u128 = 24 * 60 * 60 * 1000;

/// The clipboard formats a producer sets to say "do not record this". Presence alone is the
/// signal for the first two; `CanIncludeInClipboardHistory` carries a DWORD and means exclude
/// only when that value is zero.
#[cfg(windows)]
const CLIPBOARD_EXCLUDE_MARKERS: &[&str] = &[
    "ExcludeClipboardContentFromMonitorProcessing",
    "Clipboard Viewer Ignore",
];
#[cfg(windows)]
const CLIPBOARD_HISTORY_MARKER: &str = "CanIncludeInClipboardHistory";
// The clipboard history grid always has a fixed 6 rows; the frontend's column setting (1-5)
// is what actually determines how many items are visible at once (columns * rows).
const HISTORY_ROWS: usize = 6;
const HISTORY_COLUMNS_MIN: u32 = 1;
const HISTORY_COLUMNS_MAX: u32 = 5;
const HISTORY_COLUMNS_DEFAULT: u32 = 3;
// Max items ever retained/sent to the frontend, across every possible column choice, so
// raising the column count later doesn't need to wait for fresh clipboard captures.
const HISTORY_LIMIT: usize = HISTORY_COLUMNS_MAX as usize * HISTORY_ROWS;
// Thumbnails are sized by their SHORT side, so a tall or wide picture still has enough pixels to
// fill a tile edge to edge; the long side is capped for full-page screenshots.
const HISTORY_THUMB_SHORT_EDGE: u32 = 360;
const HISTORY_THUMB_LONG_EDGE_MAX: u32 = 2400;
// Largest "fill bias" nudge accepted for the history-thumbnail fill mode. The amount is in
// source-image pixels (each step shifts the cover crop 1px of the image); the per-thumbnail
// renderer clamps it to whatever crop room each image actually has, so this is just a sane cap.
const THUMBNAIL_FILL_BIAS_MAX: u32 = 4000;
// Newest clipboard cache files to keep on disk. A fresh PNG (and sometimes a thumbnail) is written
// for every clipboard change, but only the most recent ~30 items are ever shown. Without trimming,
// the cache grows without bound across a long-running session (days of sleep/wake with no restart),
// and every stale file stays a distinct asset URL the WebView2 image cache holds a decoded bitmap
// for — which is what eventually drives the webview out of memory. The startup wipe only helps if
// the app is actually restarted, so trim continuously as items arrive. The limit comfortably covers
// the visible (<=30) plus hidden (6) history, each using at most an image plus a thumbnail.
const HISTORY_CACHE_FILE_LIMIT: usize = 96;
const BORDERLESS_EDGE_EXPAND: i32 = 1;
// Native window minimum width. With the displayers column showing, it needs room for that
// column's own 200px minimum plus a usable history grid; with displayers disabled, only the
// history grid needs to fit, so the window can narrow much further.
const MIN_WINDOW_WIDTH_WITH_DISPLAYERS: f64 = 520.0;
const MIN_WINDOW_WIDTH_WITHOUT_DISPLAYERS: f64 = 260.0;
const MIN_WINDOW_HEIGHT: f64 = 360.0;
const CLIPBOARD_COPY_ATTEMPTS: usize = 6;
const CLIPBOARD_COPY_RETRY_DELAY: Duration = Duration::from_millis(35);
// A clipboard-changed notification can arrive while the app that made the change still holds
// the clipboard open, so a read can briefly fail. Retry a few times before giving up on a
// revision (there is no periodic re-poll to fall back on anymore).
const CLIPBOARD_READ_ATTEMPTS: usize = 6;
const CLIPBOARD_READ_RETRY_DELAY: Duration = Duration::from_millis(20);
// If every read attempt found the clipboard locked, the revision is NOT abandoned — a timer
// on the listener window brings us back to it. Without that, a revision that happened to be
// unreadable for ~120ms would be marked consumed and the clipboard's current contents would
// never reach the history at all, since nothing else ever re-reads the clipboard.
#[cfg(windows)]
const CLIPBOARD_RECHECK_TIMER_ID: usize = 1;
#[cfg(windows)]
const CLIPBOARD_RECHECK_DELAY_MS: u32 = 200;
#[cfg(windows)]
const CLIPBOARD_RECHECK_MAX_ROUNDS: u32 = 25;
// Attempts to open the clipboard for the native bitmap fallback (5ms apart).
#[cfg(windows)]
const CLIPBOARD_OPEN_ATTEMPTS: usize = 8;
#[cfg(windows)]
const CF_DIB: u32 = 8;
#[cfg(windows)]
const CF_DIBV5: u32 = 17;
#[cfg(windows)]
const BI_RGB: u32 = 0;
#[cfg(windows)]
const BI_BITFIELDS: u32 = 3;
// Sanity ceiling for a DIB we will decode ourselves, so a corrupt header cannot make us
// allocate an absurd buffer.
#[cfg(windows)]
const DIB_MAX_EDGE: u32 = 32768;

#[cfg(windows)]
const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
#[cfg(windows)]
const DWMWCP_DONOTROUND: u32 = 1;
#[cfg(windows)]
const DWMWCP_ROUND: u32 = 2;
// The window's visible frame, excluding the invisible resize border WS_THICKFRAME adds
// (~7px on this app's windows) that GetWindowRect counts as part of the window.
#[cfg(windows)]
const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;
// Physical-pixel slack for calling a window edge "flush" with the monitor work area.
#[cfg(windows)]
const SNAP_EDGE_TOLERANCE: i32 = 4;
// A snapped window always covers at least about half of the work area along one axis: halves
// and thirds span its full height, quarters span half of both. Requiring that alongside flush
// edges keeps a small floating image nudged into a screen corner from reading as snapped.
#[cfg(windows)]
const SNAP_SPAN_PERCENT: i32 = 45;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
struct DisplayerSettings {
    mode: String,
    default_image_path: Option<String>,
    background: String,
    #[serde(default)]
    default_image_zoom_to_fill: bool,
    #[serde(default)]
    clipboard_image_zoom_to_fill: bool,
}

impl Default for DisplayerSettings {
    fn default() -> Self {
        Self {
            mode: "defaultImage".to_string(),
            default_image_path: None,
            background: "solid".to_string(),
            default_image_zoom_to_fill: false,
            clipboard_image_zoom_to_fill: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AttentionAnchorSettings {
    #[serde(default)]
    id: String,
    #[serde(default = "default_true")]
    active: bool,
    #[serde(default)]
    emoji: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    image_path: Option<String>,
    #[serde(default)]
    shape_pattern: Option<serde_json::Value>,
}

fn default_attention_anchors_enabled() -> bool {
    true
}

fn default_attention_anchors() -> Vec<AttentionAnchorSettings> {
    (1..=6)
        .map(|index| AttentionAnchorSettings {
            id: format!("anchor-{index}"),
            active: false,
            emoji: String::new(),
            title: String::new(),
            image_path: None,
            shape_pattern: None,
        })
        .collect()
}

fn is_legacy_default_anchor(index: usize, anchor: &AttentionAnchorSettings) -> bool {
    const IDS: [&str; 6] = [
        "next-thread",
        "rough-edge",
        "tiny-fix",
        "write-note",
        "unstick-path",
        "capture-reference",
    ];
    const EMOJIS: [&str; 6] = ["🧭", "🔎", "✅", "📝", "🛠️", "🖼️"];
    const TITLES: [&str; 6] = [
        "Open the next code thread",
        "Review one rough edge",
        "Ship a tiny fix",
        "Write the note down",
        "Refactor a stuck path",
        "Capture a useful image",
    ];

    index < IDS.len()
        && anchor.id == IDS[index]
        && anchor.active
        && anchor.emoji == EMOJIS[index]
        && anchor.title == TITLES[index]
        && anchor.image_path.is_none()
        && anchor.shape_pattern.is_none()
}


// Stored in logical (scale-independent) pixels so the window restores to the same visual
// size and place across monitors with different DPI scaling.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct WindowState {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

fn default_true() -> bool {
    true
}

// How large a floating image window opens. `0` is the sentinel "Default" fit mode; any other
// value is a percent of the image's true (native) size, where `100` == "True size". Kept in
// [OPENED_IMAGE_SIZE_MIN_PERCENT, OPENED_IMAGE_SIZE_MAX_PERCENT] when not the sentinel.
const OPENED_IMAGE_SIZE_DEFAULT: i32 = 0;
const OPENED_IMAGE_SIZE_MIN_PERCENT: i32 = 25;
const OPENED_IMAGE_SIZE_MAX_PERCENT: i32 = 100;

fn default_opened_image_size() -> i32 {
    OPENED_IMAGE_SIZE_DEFAULT
}

// Upper bound on a floating image window's size AT OPEN, as a percent of the monitor's width
// and height (each dimension separately). Applies on top of `opened_image_size` in every mode,
// so a ~1080p image no longer opens filling most of a 1080p monitor and several can be compared
// side by side. Only the opening size: the window resizes freely afterwards. 100 = no cap.
const OPENED_IMAGE_SCREEN_CAP_MIN: u32 = 20;
const OPENED_IMAGE_SCREEN_CAP_MAX: u32 = 100;
const OPENED_IMAGE_SCREEN_CAP_DEFAULT: u32 = 45;

fn default_opened_image_screen_cap() -> u32 {
    OPENED_IMAGE_SCREEN_CAP_DEFAULT
}

fn default_history_columns() -> u32 {
    HISTORY_COLUMNS_DEFAULT
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
struct Settings {
    mirror_ui: bool,
    topbar_visible: bool,
    #[serde(default)]
    hide_topbar_on_startup: bool,
    #[serde(default = "default_true")]
    remember_window_position: bool,
    // Paint Windows' 1px outline in the page colour, so tiled apps sit flush.
    #[serde(default = "default_true")]
    hide_window_border: bool,
    #[serde(default)]
    expand_borderless_edges: bool,
    #[serde(default = "default_attention_anchors_enabled")]
    attention_anchors_enabled: bool,
    #[serde(default = "default_attention_anchors")]
    attention_anchors: Vec<AttentionAnchorSettings>,
    // History thumbnails ("small clipboard previews"): off shows each preview at natural size
    // (never upscaled); on fills the cell by cover-cropping, with an optional directional bias.
    #[serde(default)]
    thumbnail_zoom_to_fill: bool,
    #[serde(default)]
    thumbnail_fill_bias_direction: String,
    #[serde(default)]
    thumbnail_fill_bias_amount: u32,
    // Pan portrait-shaped previews' cover crop toward the top (faces) instead of centering.
    #[serde(default = "default_true")]
    portrait_top_bias: bool,
    // How many columns the clipboard history grid is arranged into (rows are derived from
    // this so the same fixed number of history slots always fits, see `HISTORY_COLUMNS_*`).
    #[serde(default = "default_history_columns")]
    history_columns: u32,
    // Whether the image displayers column shows at all. Off lets the window narrow past the
    // width the displayers column would otherwise require (see `apply_window_min_size`).
    #[serde(default = "default_true")]
    displayers_enabled: bool,
    // How big a clicked-open floating image window is: 0 = "Default" (fit a comfortable share
    // of the monitor, never upscaled past native); 25..=100 = that percent of the image's true
    // size, where 100 is "True size" (native pixels). Always clamped to fit the monitor.
    #[serde(default = "default_opened_image_size")]
    opened_image_size: i32,
    // Percent of the monitor an image window may take up when it opens (see
    // `OPENED_IMAGE_SCREEN_CAP_*`).
    #[serde(default = "default_opened_image_screen_cap")]
    opened_image_screen_cap: u32,
    // Whether floating image windows stay above other windows. One app-wide choice: toggling it
    // from any image window's menu applies to every open image window and to each new one, and
    // it survives restarts. Backend-owned (see `save_settings`).
    #[serde(default = "default_true")]
    image_windows_always_on_top: bool,
    dual_displayers: bool,
    active_displayer: usize,
    max_history: usize,
    // Where the window was LAST LEFT. Rewritten at the end of every drag or resize and on
    // close, so it is a running record, never a stable reference point — that is
    // `window_default` below.
    window: Option<WindowState>,
    // Where the window BELONGS: its home. Written by exactly one thing, the explicit
    // "Save as default position" button. It is a separate record because the desk switches
    // between three monitors and a single sim-racing display; the topology change sweeps
    // every window onto whatever surface survives, and `window-control`'s "send all apps
    // home" restores each app from its own record. When one record served both jobs, a drag
    // overwrote the stamped home within 250 ms and there was nothing left to restore — a
    // default anything else can move is not a default.
    #[serde(default)]
    window_default: Option<WindowState>,
    displayers: Vec<DisplayerSettings>,
}

impl Default for Settings {
    fn default() -> Self {
        let mut first = DisplayerSettings::default();
        first.mode = "defaultImage".to_string();

        let mut second = DisplayerSettings::default();
        second.mode = "clipboard".to_string();

        Self {
            mirror_ui: false,
            topbar_visible: true,
            hide_topbar_on_startup: false,
            remember_window_position: true,
            hide_window_border: true,
            expand_borderless_edges: false,
            attention_anchors_enabled: true,
            attention_anchors: default_attention_anchors(),
            thumbnail_zoom_to_fill: false,
            thumbnail_fill_bias_direction: String::new(),
            thumbnail_fill_bias_amount: 0,
            portrait_top_bias: true,
            history_columns: HISTORY_COLUMNS_DEFAULT,
            displayers_enabled: true,
            opened_image_size: OPENED_IMAGE_SIZE_DEFAULT,
            opened_image_screen_cap: OPENED_IMAGE_SCREEN_CAP_DEFAULT,
            image_windows_always_on_top: true,
            dual_displayers: false,
            active_displayer: 0,
            max_history: HISTORY_LIMIT,
            window: None,
            window_default: None,
            displayers: vec![first, second],
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ClipboardItem {
    id: String,
    kind: String,
    text: Option<String>,
    file_path: Option<String>,
    thumbnail_path: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    fingerprint: String,
    created_at: u128,
    /// The app it was copied from, by name (source_app.rs). Absent when Windows cannot say.
    #[serde(default)]
    source_app: Option<String>,
}

#[derive(Debug)]
enum RawClipboardItem {
    Image {
        sequence: u32,
        created_at: u128,
        width: usize,
        height: usize,
        bytes: Vec<u8>,
    },
    Text {
        sequence: u32,
        created_at: u128,
        text: String,
    },
    FileImage(ClipboardItem),
}

/// A clipboard read and the app it came from.
type CapturedItem = (RawClipboardItem, Option<String>);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WindowBounds {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

/// The app handle for background threads: set once in `setup`, never dropped, only borrowed to
/// post work to the main thread. Cloning or dropping one off the main thread, which `emit` and
/// `get_webview_window` do inside, races a non-atomic Rc in tao and can kill the app without a
/// message (measured in video-player-tauri, 2026-12-08). Every copied item used to do that.
static APP: OnceLock<AppHandle> = OnceLock::new();

fn on_main_thread(f: impl FnOnce(&AppHandle) + Send + 'static) {
    if let Some(app) = APP.get() {
        let _ = app.run_on_main_thread(move || {
            if let Some(app) = APP.get() {
                f(app);
            }
        });
    }
}

struct AppState {
    pending_items: Mutex<VecDeque<ClipboardItem>>,
    ignored_sequences: Mutex<VecDeque<u32>>,
    own_clipboard_write_active: AtomicBool,
    /// The clipboard's sequence number when it last held an item the main window knows of, 0
    /// when it holds something else. While it still matches, that item is still on it.
    known_sequence: AtomicU32,
    window_shown: AtomicBool,
    image_window_counter: AtomicUsize,
    /// Colour of the windows' 1px outline; `None` leaves it to Windows. Image windows opened
    /// later take it too.
    window_border: Mutex<Option<u32>>,
    /// Floating image window label -> source file path.
    image_paths: Mutex<HashMap<String, String>>,
    /// Floating image window label -> the app window that opened it.
    image_owners: Mutex<HashMap<String, String>>,
    /// Cached copy -> the saved file it stands for: copied from it in Explorer, or a screenshot
    /// found by its pixels. Backend only: the renderer is
    /// never told, so it still cannot name anything outside the app's own directories.
    image_sources: Mutex<HashMap<PathBuf, PathBuf>>,
    /// Image fingerprint -> when it was first copied. The same picture is often announced again
    /// (another program touching the clipboard is enough) and gets a new cached copy, but its
    /// screenshot was saved around the first time.
    first_copied: Mutex<HashMap<String, SystemTime>>,
    /// Cached copy -> that first time, for the copies that are repeats.
    repeat_copies: Mutex<HashMap<PathBuf, SystemTime>>,
    /// Cached files the main window has on show, as it last reported them. Never trimmed.
    shown_files: Mutex<HashSet<PathBuf>>,
    /// What to tell the user about the settings file, until the main window collects it.
    settings_notice: Mutex<Option<String>>,
    /// The window opened somewhere else because no monitor shows its saved place. That is not
    /// where the user put it, so it is not recorded until they move the window themselves.
    stand_in_place: AtomicBool,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            pending_items: Mutex::new(VecDeque::new()),
            ignored_sequences: Mutex::new(VecDeque::new()),
            own_clipboard_write_active: AtomicBool::new(false),
            known_sequence: AtomicU32::new(0),
            window_shown: AtomicBool::new(false),
            image_window_counter: AtomicUsize::new(0),
            window_border: Mutex::new(None),
            image_paths: Mutex::new(HashMap::new()),
            image_owners: Mutex::new(HashMap::new()),
            image_sources: Mutex::new(HashMap::new()),
            first_copied: Mutex::new(HashMap::new()),
            repeat_copies: Mutex::new(HashMap::new()),
            shown_files: Mutex::new(HashSet::new()),
            settings_notice: Mutex::new(None),
            stand_in_place: AtomicBool::new(false),
        }
    }
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default()
}

fn hash_value<T: Hash>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

fn normalize_settings(mut settings: Settings) -> Settings {
    let defaults = Settings::default();
    while settings.displayers.len() < 2 {
        settings
            .displayers
            .push(defaults.displayers[settings.displayers.len()].clone());
    }
    settings.displayers.truncate(2);
    settings.opened_image_screen_cap = settings
        .opened_image_screen_cap
        .clamp(OPENED_IMAGE_SCREEN_CAP_MIN, OPENED_IMAGE_SCREEN_CAP_MAX);
    // Anchors are unlimited; only seed the default set when none exist. Never truncate —
    // the UI allows creating arbitrarily many anchors.
    if settings.attention_anchors.is_empty() {
        settings.attention_anchors = defaults.attention_anchors.clone();
    }

    for displayer in &mut settings.displayers {
        if !matches!(
            displayer.mode.as_str(),
            "clipboard" | "defaultImage" | "sticky"
        ) {
            displayer.mode = "clipboard".to_string();
        }
        if !matches!(displayer.background.as_str(), "solid" | "checker") {
            displayer.background = "solid".to_string();
        }
    }

    for (index, anchor) in settings.attention_anchors.iter_mut().enumerate() {
        if is_legacy_default_anchor(index, anchor) {
            *anchor = defaults.attention_anchors[index].clone();
            continue;
        }
        if anchor.id.trim().is_empty() {
            anchor.id = format!("anchor-{}", index + 1);
        }
        if anchor.emoji.chars().count() > 8 {
            anchor.emoji = anchor.emoji.chars().take(8).collect();
        }
        if anchor.image_path.as_deref() == Some("") {
            anchor.image_path = None;
        }
        if !matches!(anchor.shape_pattern, Some(serde_json::Value::Object(_))) {
            anchor.shape_pattern = None;
        }
    }

    if settings.active_displayer > 1 {
        settings.active_displayer = 0;
    }
    settings.max_history = HISTORY_LIMIT;
    settings.history_columns = settings
        .history_columns
        .clamp(HISTORY_COLUMNS_MIN, HISTORY_COLUMNS_MAX);
    if settings.opened_image_size != OPENED_IMAGE_SIZE_DEFAULT {
        settings.opened_image_size = settings
            .opened_image_size
            .clamp(OPENED_IMAGE_SIZE_MIN_PERCENT, OPENED_IMAGE_SIZE_MAX_PERCENT);
    }

    if !matches!(
        settings.thumbnail_fill_bias_direction.as_str(),
        "L" | "R" | "U" | "D"
    ) {
        settings.thumbnail_fill_bias_direction = String::new();
    }
    settings.thumbnail_fill_bias_amount = settings
        .thumbnail_fill_bias_amount
        .min(THUMBNAIL_FILL_BIAS_MAX);
    if settings.thumbnail_fill_bias_direction.is_empty() {
        settings.thumbnail_fill_bias_amount = 0;
    } else if settings.thumbnail_fill_bias_amount == 0 {
        settings.thumbnail_fill_bias_direction = String::new();
    }

    settings
}

fn settings_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app
        .path()
        .app_data_dir()
        .map_err(|error| format!("Failed to resolve app data directory: {error}"))?
        .join(SETTINGS_FILE))
}

fn hidden_history_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app
        .path()
        .app_data_dir()
        .map_err(|error| format!("Failed to resolve app data directory: {error}"))?
        .join(HIDDEN_HISTORY_FILE))
}

/// The settings on disk, repaired if need be. An error means the file is there and cannot be read
/// right now: whoever wants to write must not go on from the defaults then.
fn read_settings(app: &AppHandle) -> Result<Settings, String> {
    settings_file::load(&settings_path(app)?).map(|loaded| settings_of(app, loaded))
}

fn update_settings(app: &AppHandle, change: impl FnOnce(&mut Settings)) -> Result<Settings, String> {
    settings_file::update(&settings_path(app)?, change).map(|loaded| settings_of(app, loaded))
}

fn settings_of(app: &AppHandle, loaded: settings_file::Loaded) -> Settings {
    if let Some(notice) = loaded.notice {
        if let Ok(mut waiting) = app.state::<AppState>().settings_notice.lock() {
            *waiting = Some(notice);
        }
        let _ = app.emit("settings-notice", ());
    }
    loaded.settings
}

fn cache_dir(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app
        .path()
        .app_cache_dir()
        .map_err(|error| format!("Failed to resolve app cache directory: {error}"))?
        .join(HISTORY_CACHE_DIR))
}

fn write_rgba_png(path: &Path, width: u32, height: u32, bytes: &[u8]) -> Result<(), String> {
    let file =
        File::create(path).map_err(|error| format!("Failed to create image file: {error}"))?;
    let encoder = PngEncoder::new_with_quality(file, CompressionType::Fast, FilterType::NoFilter);
    encoder
        .write_image(bytes, width, height, ColorType::Rgba8.into())
        .map_err(|error| format!("Failed to save image: {error}"))
}

/// Size of the history thumbnail, aspect ratio preserved, or `None` when the image is already
/// small enough to be its own thumbnail. `imageops::thumbnail` resizes to the *exact* dimensions
/// it's given (it does NOT keep aspect), so always feed it these fitted dims.
fn thumbnail_dimensions(width: u32, height: u32) -> Option<(u32, u32)> {
    let short = f64::from(width.min(height).max(1));
    let long = f64::from(width.max(height).max(1));
    let scale = (f64::from(HISTORY_THUMB_SHORT_EDGE) / short)
        .min(f64::from(HISTORY_THUMB_LONG_EDGE_MAX) / long);
    if scale >= 1.0 {
        return None;
    }
    let scaled = |edge: u32| ((f64::from(edge) * scale).round() as u32).max(1);
    Some((scaled(width), scaled(height)))
}

fn thumbnail_path_for(path: &Path) -> PathBuf {
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("clip");
    path.with_file_name(format!("{stem}-thumb.png"))
}

fn save_thumbnail_from_rgba(
    path: &Path,
    width: u32,
    height: u32,
    bytes: &[u8],
) -> Result<Option<String>, String> {
    let Some((thumb_w, thumb_h)) = thumbnail_dimensions(width, height) else {
        return Ok(None);
    };
    let Some(image) = RgbaImage::from_raw(width, height, bytes.to_vec()) else {
        return Ok(None);
    };
    let thumb = imageops::thumbnail(&image, thumb_w, thumb_h);
    let thumb_path = thumbnail_path_for(path);
    write_rgba_png(&thumb_path, thumb.width(), thumb.height(), thumb.as_raw())?;
    Ok(Some(thumb_path.to_string_lossy().to_string()))
}

fn save_thumbnail_from_file(
    app: &AppHandle,
    source: &Path,
    sequence: u32,
    created_at: u128,
) -> Result<Option<String>, String> {
    let image = open_bounded_image(source)?
        .decode()
        .map_err(|error| format!("Failed to decode clipboard image: {error}"))?
        .to_rgba8();
    let Some((thumb_w, thumb_h)) = thumbnail_dimensions(image.width(), image.height()) else {
        return Ok(None);
    };
    let dir = cache_dir(app)?;
    fs::create_dir_all(&dir)
        .map_err(|error| format!("Failed to create clipboard image cache: {error}"))?;
    let thumb = imageops::thumbnail(&image, thumb_w, thumb_h);
    let path = dir.join(format!("clip-file-{sequence}-{created_at}-thumb.png"));
    write_rgba_png(&path, thumb.width(), thumb.height(), thumb.as_raw())?;
    Ok(Some(path.to_string_lossy().to_string()))
}

/// Copy what is in a file, not the file. `fs::copy` brings the source's date along, and the cache
/// trim then took a photo from 2017 for the oldest file there and deleted it on arrival; it also
/// brings a read-only flag along, which keeps a file from being deleted at all.
fn copy_contents(from: &Path, to: &Path) -> io::Result<()> {
    let mut source = File::open(from)?;
    let copied = io::copy(&mut source, &mut File::create(to)?);
    if copied.is_err() {
        let _ = fs::remove_file(to);
    }
    copied.map(|_| ())
}

fn default_images_dir(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app
        .path()
        .app_data_dir()
        .map_err(|error| format!("Failed to resolve app data directory: {error}"))?
        .join(DEFAULTS_DIR))
}

/// Where `open_text_in_editor` writes a text item so the OS can hand it to a text editor.
fn text_editor_temp_dir() -> PathBuf {
    std::env::temp_dir().join(TEXT_EDITOR_TEMP_DIR)
}

/// The name says what was written into the file, so one that no longer matches its contents has
/// been edited and saved by the user since.
fn text_copy_name(text: &str) -> String {
    format!("clip-{:016x}.txt", hash_value(&text))
}

/// Write a text item where an editor can open it. A copy that is there already is left alone: it
/// is the same text, or the user's edited version of it.
fn write_text_copy(dir: &Path, text: &str) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let path = dir.join(text_copy_name(text));
    if !path.exists() {
        fs::write(&path, text.as_bytes())?;
    }
    Ok(path)
}

/// Delete the text copies that are still as this app wrote them. An edited one is the user's work.
fn remove_text_copies(dir: &Path) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let ours = fs::read_to_string(entry.path())
            .is_ok_and(|text| *entry.file_name() == *text_copy_name(&text));
        if ours {
            let _ = fs::remove_file(entry.path());
        }
    }
    // Refused by Windows while something is left in it.
    let _ = fs::remove_dir(dir);
}

/// Wipe every transient spill of clipboard content: the decoded image cache, and the plaintext
/// `.txt` files `open_text_in_editor` leaves in the temp directory.
///
/// The temp files belong here — not only in `clear_history` — because they are exactly as
/// transient as the image cache and were the one copy nothing ever removed. Both call sites
/// reach this function, so both now clear both. Only a copy the user has edited stays.
fn clean_history_cache(app: &AppHandle) {
    if let Ok(dir) = cache_dir(app) {
        if dir.exists() {
            let _ = fs::remove_dir_all(dir);
        }
    }
    remove_text_copies(&text_editor_temp_dir());
}

/// Every cached file something still needs: what the main window has on show, what it has not
/// collected yet, and what the floating image windows show (they copy from it).
fn files_in_use(state: &AppState) -> HashSet<PathBuf> {
    let mut used = state.shown_files.lock().map(|files| files.clone()).unwrap_or_default();
    if let Ok(pending) = state.pending_items.lock() {
        used.extend(
            pending
                .iter()
                .flat_map(|item| [&item.file_path, &item.thumbnail_path])
                .flatten()
                .map(PathBuf::from),
        );
    }
    if let Ok(paths) = state.image_paths.lock() {
        used.extend(paths.values().map(PathBuf::from));
    }
    used
}

/// All but the newest `limit` files, except the ones in use. Age alone does not say what is still
/// on show: one picture announced over and over fills the cache with copies of itself, and used to
/// push out the files of every other item in the grid.
fn files_to_trim(
    mut files: Vec<(SystemTime, PathBuf)>,
    limit: usize,
    in_use: &HashSet<PathBuf>,
) -> Vec<PathBuf> {
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files
        .into_iter()
        .skip(limit)
        .map(|(_, path)| path)
        .filter(|path| !in_use.contains(path))
        .collect()
}

/// Keep the clipboard cache bounded while the app runs: delete all but the newest
/// `HISTORY_CACHE_FILE_LIMIT` files and the ones in use. Called on every capture so a long-lived
/// session never accumulates an unbounded set of cached images (and the asset URLs the webview
/// caches for them).
fn trim_history_cache(app: &AppHandle) {
    let Ok(dir) = cache_dir(app) else {
        return;
    };
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    let files: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_file() {
                return None;
            }
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, path))
        })
        .collect();
    if files.len() <= HISTORY_CACHE_FILE_LIMIT {
        return;
    }
    let state = app.state::<AppState>();
    for path in files_to_trim(files, HISTORY_CACHE_FILE_LIMIT, &files_in_use(&state)) {
        let _ = fs::remove_file(path);
    }
    if let Ok(mut sources) = state.image_sources.lock() {
        sources.retain(|copy, _| copy.is_file());
    };
    if let Ok(mut repeats) = state.repeat_copies.lock() {
        repeats.retain(|copy, _| copy.is_file());
    };
}

/// Open an image that came from outside the app, with hard ceilings on what its header may
/// ask the decoder to allocate.
///
/// `image` allocates what the header declares, so a ~1 KB PNG claiming 60000x60000 is a
/// multi-gigabyte allocation. The trigger here is passive — copying such a file in Explorer is
/// enough, the watcher decodes it with no click involved — so the limits are not optional.
/// The hand-written DIB path already caps its edges at `DIB_MAX_EDGE`; this is the same guard
/// for the paths that go through the crate.
fn open_bounded_image(path: &Path) -> Result<ImageReader<BufReader<File>>, String> {
    let mut reader = ImageReader::open(path)
        .map_err(|error| format!("Failed to open image: {error}"))?
        .with_guessed_format()
        .map_err(|error| format!("Failed to detect image format: {error}"))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_EDGE);
    limits.max_image_height = Some(MAX_DECODE_EDGE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits);
    Ok(reader)
}

/// The directories whose files the renderer is allowed to name in a command.
///
/// Every path the renderer can legitimately hold points into one of these two: clipboard items
/// live in the cache (images copied from Explorer are copied in by `image_item_from_file`), and
/// pool images live in the defaults directory. Nothing else should ever arrive, so anything
/// else is refused rather than acted on.
fn renderer_path_allowed(app: &AppHandle, path: &Path) -> bool {
    [cache_dir(app), default_images_dir(app)]
        .into_iter()
        .flatten()
        .any(|dir| path_is_within(&dir, path))
}

fn is_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| {
            IMAGE_EXTS
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(ext))
        })
        .unwrap_or(false)
}

#[cfg(windows)]
fn clipboard_sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

#[cfg(not(windows))]
fn clipboard_sequence() -> u32 {
    0
}

fn remember_first_copy(state: &AppState, fingerprint: &str, copy: &Path) {
    let Ok(mut first) = state.first_copied.lock() else {
        return;
    };
    if let Some(time) = first.get(fingerprint) {
        if let Ok(mut repeats) = state.repeat_copies.lock() {
            repeats.insert(copy.to_path_buf(), *time);
        }
        return;
    }
    // Far more than the history ever shows; forgetting only costs a match.
    if first.len() >= 1000 {
        first.clear();
    }
    first.insert(fingerprint.to_string(), SystemTime::now());
}

fn image_item_from_rgba_with_timestamp(
    app: &AppHandle,
    sequence: u32,
    created_at: u128,
    width: usize,
    height: usize,
    bytes: Vec<u8>,
) -> Result<ClipboardItem, String> {
    let width_u32 = u32::try_from(width).map_err(|_| "Clipboard image is too wide.".to_string())?;
    let height_u32 =
        u32::try_from(height).map_err(|_| "Clipboard image is too tall.".to_string())?;
    if bytes.len() != width.saturating_mul(height).saturating_mul(4) {
        return Err("Clipboard image data is invalid.".to_string());
    }

    let dir = cache_dir(app)?;
    fs::create_dir_all(&dir)
        .map_err(|error| format!("Failed to create clipboard image cache: {error}"))?;

    let path = dir.join(format!("clip-{sequence}-{created_at}.png"));
    write_rgba_png(&path, width_u32, height_u32, &bytes)?;
    let thumbnail_path = save_thumbnail_from_rgba(&path, width_u32, height_u32, &bytes)
        .ok()
        .flatten();

    let fingerprint = format!("image:{width}x{height}:{}", hash_value(&bytes));
    remember_first_copy(&app.state::<AppState>(), &fingerprint, &path);
    Ok(ClipboardItem {
        id: format!("{sequence}-{created_at}"),
        kind: "image".to_string(),
        text: None,
        file_path: Some(path.to_string_lossy().to_string()),
        thumbnail_path,
        width: Some(width_u32),
        height: Some(height_u32),
        fingerprint,
        created_at,
        source_app: None,
    })
}

/// Cap a captured text item, cutting on a character boundary so the result stays valid UTF-8.
fn truncate_clipboard_text(text: String) -> String {
    if text.len() <= MAX_TEXT_BYTES {
        return text;
    }
    let mut end = MAX_TEXT_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut truncated = text[..end].to_string();
    truncated.push_str("\n… (truncated)");
    truncated
}

fn text_item(sequence: u32, created_at: u128, text: String) -> Option<ClipboardItem> {
    if text.is_empty() {
        return None;
    }
    Some(ClipboardItem {
        id: format!("{sequence}-{created_at}"),
        kind: "text".to_string(),
        text: Some(text.clone()),
        file_path: None,
        thumbnail_path: None,
        width: None,
        height: None,
        fingerprint: format!("text:{}:{}", text.len(), hash_value(&text)),
        created_at,
        source_app: None,
    })
}

fn image_item_from_file(
    app: &AppHandle,
    file_path: PathBuf,
    sequence: u32,
) -> Result<ClipboardItem, String> {
    let dimensions = open_bounded_image(&file_path)?
        .into_dimensions()
        .map_err(|error| format!("Failed to read clipboard image dimensions: {error}"))?;
    let metadata = fs::metadata(&file_path).ok();
    let modified = metadata
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis())
        .unwrap_or_default();
    let created_at = now_ms();

    // Copy the source into the cache and point the item at the copy. Referencing the original
    // path meant every asset URL the webview built could name an arbitrary place on disk, which
    // is why the asset protocol had to be scoped to the whole filesystem to work at all. With
    // the bytes here instead, the scope is the two directories this app owns.
    //
    // It also makes a file-list image behave like every other history entry: it lives in the
    // cache, so the startup wipe and the 96-file trim bound it, and it no longer outlives a
    // restart just because the file it was copied from still exists.
    let dir = cache_dir(app)?;
    fs::create_dir_all(&dir)
        .map_err(|error| format!("Failed to create clipboard image cache: {error}"))?;
    let extension = file_path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("png")
        .to_lowercase();
    let cached_path = dir.join(format!("clip-file-{sequence}-{created_at}.{extension}"));
    copy_contents(&file_path, &cached_path)
        .map_err(|error| format!("Failed to cache clipboard image file: {error}"))?;
    if let Ok(mut sources) = app.state::<AppState>().image_sources.lock() {
        sources.insert(cached_path.clone(), file_path.clone());
    }

    let thumbnail_path = save_thumbnail_from_file(app, &cached_path, sequence, created_at)
        .ok()
        .flatten();
    // Keyed on the ORIGINAL path, so copying the same file twice still deduplicates — the
    // cached copy has a fresh name every time and would not.
    let fingerprint = format!(
        "image-file:{}:{}:{}x{}",
        file_path.to_string_lossy(),
        modified,
        dimensions.0,
        dimensions.1
    );

    Ok(ClipboardItem {
        id: format!("{sequence}-{created_at}"),
        kind: "image".to_string(),
        text: None,
        file_path: Some(cached_path.to_string_lossy().to_string()),
        thumbnail_path,
        width: Some(dimensions.0),
        height: Some(dimensions.1),
        fingerprint,
        created_at,
        source_app: None,
    })
}

fn raw_file_image_from_paths(
    app: &AppHandle,
    paths: Vec<PathBuf>,
    sequence: u32,
) -> Option<RawClipboardItem> {
    paths
        .into_iter()
        .find(|path| path.is_file() && is_image_path(path))
        .and_then(|path| image_item_from_file(app, path, sequence).ok())
        .map(RawClipboardItem::FileImage)
}

/// What one look at the clipboard found. `Nothing` and `Unreadable` are deliberately
/// distinct: the first means the clipboard genuinely holds no format this app supports and
/// the revision is finished with, the second means someone else had the clipboard open and
/// the revision must be tried again.
enum ClipboardRead {
    Item(Box<RawClipboardItem>),
    Nothing,
    Unreadable,
}

#[cfg(windows)]
struct ClipboardSession;

#[cfg(windows)]
impl ClipboardSession {
    fn open() -> Option<Self> {
        for _ in 0..CLIPBOARD_OPEN_ATTEMPTS {
            if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                return Some(Self);
            }
            thread::sleep(Duration::from_millis(5));
        }
        None
    }
}

#[cfg(windows)]
impl Drop for ClipboardSession {
    fn drop(&mut self) {
        unsafe { CloseClipboard() };
    }
}

/// Resolve a named clipboard format to its per-session id. Registering a name that already
/// exists returns the existing id, so this is safe to call on every revision.
#[cfg(windows)]
fn clipboard_format_id(name: &str) -> u32 {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { RegisterClipboardFormatW(wide.as_ptr()) }
}

/// Whether the current clipboard revision is marked "do not record" by its producer.
///
/// Password managers (KeePass, KeePassXC, Bitwarden, 1Password) and Windows' own clipboard
/// history use these markers to keep a secret out of clipboard managers. Honouring them is
/// what separates "records what I copy" from "records my passwords", and it has to happen
/// before any read: everything downstream — the grid, the anchor hidden-history on disk, the
/// temp file `open_text_in_editor` writes — assumes the item was allowed to be captured.
///
/// `None` means the clipboard could not be opened, so nothing is known yet. That is
/// deliberately distinct from `Some(false)`: a privacy guard must fail closed, and the
/// caller turns it into a retry rather than a capture.
#[cfg(windows)]
fn clipboard_marked_private() -> Option<bool> {
    let _session = ClipboardSession::open()?;

    for name in CLIPBOARD_EXCLUDE_MARKERS {
        let format = clipboard_format_id(name);
        if format != 0 && unsafe { IsClipboardFormatAvailable(format) } != 0 {
            return Some(true);
        }
    }

    let format = clipboard_format_id(CLIPBOARD_HISTORY_MARKER);
    if format != 0 && unsafe { IsClipboardFormatAvailable(format) } != 0 {
        let handle = unsafe { GetClipboardData(format) };
        if !handle.is_null() && unsafe { GlobalSize(handle) } >= 4 {
            let pointer = unsafe { GlobalLock(handle) } as *const u8;
            if !pointer.is_null() {
                let bytes = unsafe { std::slice::from_raw_parts(pointer, 4) };
                let value = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                unsafe { GlobalUnlock(handle) };
                if value == 0 {
                    return Some(true);
                }
            }
        }
    }

    Some(false)
}

#[cfg(not(windows))]
fn clipboard_marked_private() -> Option<bool> {
    Some(false)
}

#[cfg(windows)]
fn dib_u32(data: &[u8], offset: usize) -> Option<u32> {
    data.get(offset..offset + 4)
        .map(|slice| u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[cfg(windows)]
fn dib_i32(data: &[u8], offset: usize) -> Option<i32> {
    dib_u32(data, offset).map(|value| value as i32)
}

#[cfg(windows)]
fn dib_u16(data: &[u8], offset: usize) -> Option<u16> {
    data.get(offset..offset + 2)
        .map(|slice| u16::from_le_bytes([slice[0], slice[1]]))
}

/// Extract one channel from a packed pixel using its BI_BITFIELDS mask, scaled to 8 bits.
#[cfg(windows)]
fn channel_from_mask(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = (mask >> shift).count_ones();
    let value = (pixel & mask) >> shift;
    if bits >= 8 {
        return (value >> (bits - 8)) as u8;
    }
    let max = (1u32 << bits) - 1;
    ((value * 255 + max / 2) / max) as u8
}

/// Decode a packed DIB (BITMAPINFOHEADER / V4 / V5 followed by pixels) into top-down RGBA.
///
/// Only the 24- and 32-bit uncompressed layouts real clipboard producers use are handled;
/// anything else returns `None` and is left to arboard.
#[cfg(windows)]
fn decode_dib(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let header_size = dib_u32(data, 0)? as usize;
    if header_size < 40 || header_size > data.len() {
        return None;
    }
    let width_raw = dib_i32(data, 4)?;
    let height_raw = dib_i32(data, 8)?;
    let bit_count = dib_u16(data, 14)?;
    let compression = dib_u32(data, 16)?;
    let colors_used = dib_u32(data, 32)?;

    if width_raw <= 0 || height_raw == 0 || (bit_count != 24 && bit_count != 32) {
        return None;
    }
    let width = u32::try_from(width_raw).ok()?;
    // A negative height means the rows are already stored top-to-bottom.
    let top_down = height_raw < 0;
    let height = height_raw.unsigned_abs();
    if width == 0 || height == 0 || width > DIB_MAX_EDGE || height > DIB_MAX_EDGE {
        return None;
    }

    let (masks, extra_mask_bytes) = match compression {
        BI_BITFIELDS => {
            if header_size >= 108 {
                // A V4/V5 header carries the masks inside itself, with nothing between the
                // header and the pixels. (Mis-handling exactly this is what makes the
                // `image` crate's BMP decoder — and therefore arboard — fail here.)
                (
                    Some([
                        dib_u32(data, 40)?,
                        dib_u32(data, 44)?,
                        dib_u32(data, 48)?,
                        dib_u32(data, 52)?,
                    ]),
                    0usize,
                )
            } else {
                // A plain BITMAPINFOHEADER keeps them in the 12 bytes that follow it.
                (
                    Some([
                        dib_u32(data, header_size)?,
                        dib_u32(data, header_size + 4)?,
                        dib_u32(data, header_size + 8)?,
                        0,
                    ]),
                    12usize,
                )
            }
        }
        BI_RGB => (None, 0usize),
        // RLE, or a JPEG/PNG smuggled inside a DIB.
        _ => return None,
    };

    let palette_bytes = (colors_used as usize).saturating_mul(4);
    let pixel_offset = header_size
        .checked_add(extra_mask_bytes)?
        .checked_add(palette_bytes)?;
    let stride = (width as usize)
        .checked_mul(bit_count as usize)?
        .checked_add(31)?
        / 32
        * 4;
    let needed = stride.checked_mul(height as usize)?;
    if data.len() < pixel_offset.checked_add(needed)? {
        return None;
    }
    let pixels = &data[pixel_offset..pixel_offset + needed];

    let mut rgba = vec![0u8; (width as usize).checked_mul(height as usize)?.checked_mul(4)?];
    let mut any_alpha = false;
    for row in 0..height as usize {
        let source_row = if top_down {
            row
        } else {
            height as usize - 1 - row
        };
        let source = &pixels[source_row * stride..source_row * stride + stride];
        for column in 0..width as usize {
            let destination = (row * width as usize + column) * 4;
            if bit_count == 24 {
                let offset = column * 3;
                rgba[destination] = source[offset + 2];
                rgba[destination + 1] = source[offset + 1];
                rgba[destination + 2] = source[offset];
                rgba[destination + 3] = 255;
                continue;
            }
            let offset = column * 4;
            let (red, green, blue, alpha) = match masks {
                Some([red_mask, green_mask, blue_mask, alpha_mask]) => {
                    let packed = u32::from_le_bytes([
                        source[offset],
                        source[offset + 1],
                        source[offset + 2],
                        source[offset + 3],
                    ]);
                    (
                        channel_from_mask(packed, red_mask),
                        channel_from_mask(packed, green_mask),
                        channel_from_mask(packed, blue_mask),
                        channel_from_mask(packed, alpha_mask),
                    )
                }
                // BI_RGB documents the top byte as unused, but every browser-class producer
                // puts real transparency there, so read it and let the all-zero check below
                // sort out the ones that meant it as padding.
                None => (
                    source[offset + 2],
                    source[offset + 1],
                    source[offset],
                    source[offset + 3],
                ),
            };
            rgba[destination] = red;
            rgba[destination + 1] = green;
            rgba[destination + 2] = blue;
            rgba[destination + 3] = alpha;
            if alpha != 0 {
                any_alpha = true;
            }
        }
    }

    // A 32-bit DIB whose alpha plane is entirely zero came from a producer that never filled
    // the byte in. Taking it literally would store a fully invisible image, so treat it as
    // opaque — a genuinely all-transparent image carries no information to lose either way.
    if bit_count == 32 && !any_alpha {
        for pixel in rgba.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
    }
    Some((width, height, rgba))
}

/// Read the clipboard's bitmap straight from CF_DIBV5/CF_DIB.
///
/// This exists because arboard decodes CF_DIBV5 through the `image` crate's BMP decoder,
/// which — for a V4/V5 header using BI_BITFIELDS — seeks 12 bytes past the header looking for
/// a repeated RGB mask triple that is only present after a plain BITMAPINFOHEADER. The pixel
/// data is then read out of alignment and the decode fails. That header shape is exactly what
/// browsers and screenshot tools publish for an image carrying an alpha channel, and arboard's
/// error for it is indistinguishable from "no image here", so such copies were silently
/// dropped instead of entering the history.
///
/// `Err` means the bitmap is there and could not be had, so it is worth another try.
#[cfg(windows)]
fn read_clipboard_dib() -> Result<Option<(u32, u32, Vec<u8>)>, ()> {
    let _session = ClipboardSession::open().ok_or(())?;
    for format in [CF_DIBV5, CF_DIB] {
        if unsafe { IsClipboardFormatAvailable(format) } == 0 {
            continue;
        }
        let handle = unsafe { GetClipboardData(format) };
        if handle.is_null() {
            return Err(());
        }
        let size = unsafe { GlobalSize(handle) };
        if size < 40 {
            continue;
        }
        let pointer = unsafe { GlobalLock(handle) } as *const u8;
        if pointer.is_null() {
            continue;
        }
        let decoded = decode_dib(unsafe { std::slice::from_raw_parts(pointer, size) });
        unsafe { GlobalUnlock(handle) };
        if decoded.is_some() {
            return Ok(decoded);
        }
    }
    Ok(None)
}

#[cfg(not(windows))]
fn read_clipboard_dib() -> Result<Option<(u32, u32, Vec<u8>)>, ()> {
    Ok(None)
}

/// Whether the clipboard says it holds text. Needs no access to it, so it answers even while
/// another program has it open.
#[cfg(windows)]
fn clipboard_offers_text() -> bool {
    const CF_UNICODETEXT: u32 = 13;
    unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) != 0 }
}

#[cfg(not(windows))]
fn clipboard_offers_text() -> bool {
    false
}

fn read_clipboard_raw(app: &AppHandle, sequence: u32) -> ClipboardRead {
    // Before anything is read: does the producer say this revision must not be recorded?
    match clipboard_marked_private() {
        // Marked private. The revision is genuinely finished with — `Nothing`, not
        // `Unreadable`, so the recheck timer does not come back and capture it anyway.
        Some(true) => return ClipboardRead::Nothing,
        Some(false) => {}
        // The clipboard was locked, so the markers could not be inspected. Never fall through
        // to a capture on an unknown answer; let the caller retry the revision.
        None => return ClipboardRead::Unreadable,
    }

    let Ok(mut clipboard) = Clipboard::new() else {
        return ClipboardRead::Unreadable;
    };
    let created_at = now_ms();
    // Set whenever a read failed because another process had the clipboard open, so the
    // caller can tell "nothing to capture" apart from "come back and try again".
    let mut occupied = false;

    match clipboard.get_image() {
        Ok(image) => {
            return ClipboardRead::Item(Box::new(RawClipboardItem::Image {
                sequence,
                created_at,
                width: image.width,
                height: image.height,
                bytes: image.bytes.into_owned(),
            }))
        }
        // No bitmap at all — the common case for text; nothing to fall back to.
        Err(arboard::Error::ContentNotAvailable) => {}
        Err(arboard::Error::ClipboardOccupied) => occupied = true,
        // A bitmap IS there and arboard could not turn it into an image. Decode it ourselves
        // rather than losing the copy.
        Err(_) => match read_clipboard_dib() {
            Ok(Some((width, height, bytes))) => {
                return ClipboardRead::Item(Box::new(RawClipboardItem::Image {
                    sequence,
                    created_at,
                    width: width as usize,
                    height: height as usize,
                    bytes,
                }));
            }
            Ok(None) => {}
            Err(()) => occupied = true,
        },
    }

    match clipboard.get().file_list() {
        Ok(paths) => {
            if let Some(item) = raw_file_image_from_paths(app, paths, sequence) {
                return ClipboardRead::Item(Box::new(item));
            }
        }
        Err(arboard::Error::ClipboardOccupied) => occupied = true,
        Err(_) => {}
    }

    match clipboard.get_text() {
        Ok(text) => {
            // Capped here, at the one point text enters the app, so nothing downstream has to
            // remember to do it — and so it is applied exactly once (`text_item` runs again on
            // the way out of the worker and would otherwise append a second marker).
            let text = truncate_clipboard_text(text);
            if !text.is_empty() {
                return ClipboardRead::Item(Box::new(RawClipboardItem::Text {
                    sequence,
                    created_at,
                    text,
                }));
            }
        }
        Err(arboard::Error::ClipboardOccupied) => occupied = true,
        // arboard says "no text" for text it failed to get, too. Opening the clipboard without a
        // window, as it does, keeps nobody else out: another program that does the same can close
        // it in the middle of this read.
        Err(_) => occupied |= clipboard_offers_text(),
    }

    if occupied {
        ClipboardRead::Unreadable
    } else {
        ClipboardRead::Nothing
    }
}

fn raw_to_clipboard_item(app: &AppHandle, raw: RawClipboardItem) -> Option<ClipboardItem> {
    match raw {
        RawClipboardItem::Image {
            sequence,
            created_at,
            width,
            height,
            bytes,
        } => image_item_from_rgba_with_timestamp(app, sequence, created_at, width, height, bytes)
            .ok(),
        RawClipboardItem::Text {
            sequence,
            created_at,
            text,
        } => text_item(sequence, created_at, text),
        RawClipboardItem::FileImage(item) => Some(item),
    }
}

fn push_pending_item(app: &AppHandle, item: ClipboardItem) {
    let state = app.state::<AppState>();
    if let Ok(mut pending) = state.pending_items.lock() {
        pending.push_back(item);
        while pending.len() > 96 {
            pending.pop_front();
        }
    };
    trim_history_cache(app);
    on_main_thread(|app| {
        let _ = app.emit("clipboard-items-ready", ());
    });
}

/// Clipboard sequence numbers that stand for our own copy: as it was written, and as it was read
/// back (the same, unless reading moved it on).
struct OwnCopy {
    written: u32,
    checked: u32,
}

fn remember_own_copy(state: &AppState, copy: &OwnCopy) {
    if let Ok(mut ignored) = state.ignored_sequences.lock() {
        for sequence in [copy.written, copy.checked] {
            if sequence != 0 && !ignored.contains(&sequence) {
                ignored.push_back(sequence);
            }
        }
        while ignored.len() > 16 {
            ignored.pop_front();
        }
    };
}

fn take_ignored_clipboard_sequence(app: &AppHandle, sequence: u32) -> bool {
    let state = app.state::<AppState>();
    let Ok(mut ignored) = state.ignored_sequences.lock() else {
        return false;
    };
    if let Some(index) = ignored.iter().position(|value| *value == sequence) {
        ignored.remove(index);
        return true;
    }
    false
}

fn process_raw_clipboard_items(app: AppHandle, receiver: Receiver<CapturedItem>) {
    for (raw, source_app) in receiver {
        if let Some(mut item) = raw_to_clipboard_item(&app, raw) {
            item.source_app = source_app;
            push_pending_item(&app, item);
        } else {
            app.state::<AppState>().known_sequence.store(0, Ordering::SeqCst);
        }
    }
}

fn start_clipboard_watcher(app: AppHandle) {
    let (sender, receiver) = mpsc::channel::<CapturedItem>();
    let worker_app = app.clone();

    thread::spawn(move || process_raw_clipboard_items(worker_app, receiver));
    thread::spawn(move || clipboard_watch_loop(app, sender));
}

/// Read the current clipboard revision once and forward it, retrying briefly through transient
/// read failures (another process can still hold the clipboard open right after it changed).
/// `last_sequence` is updated so the same revision is never captured twice.
///
/// Returns the revision when it is still unread, because the clipboard stayed locked or this app
/// is busy writing to it. The caller must then arrange to come back to it — `last_sequence` is
/// deliberately left alone in that case, so nothing marks the revision as dealt with.
fn capture_clipboard_revision(
    app: &AppHandle,
    sender: &mpsc::Sender<CapturedItem>,
    last_sequence: &mut u32,
) -> Option<u32> {
    let sequence = clipboard_sequence();
    if sequence == 0 || sequence == *last_sequence {
        return None;
    }

    let state = app.state::<AppState>();
    // Most likely our own copy, but another program's can land in the same moment, and writing
    // off whatever arrives meanwhile lost that one. Once the write is over its number is known.
    if state.own_clipboard_write_active.load(Ordering::SeqCst) {
        return Some(sequence);
    }
    if take_ignored_clipboard_sequence(app, sequence) {
        *last_sequence = sequence;
        return None;
    }

    // Before the read, which can take a while for a large picture.
    let moment = source_app::Moment::now();
    for attempt in 1..=CLIPBOARD_READ_ATTEMPTS {
        let last_attempt = attempt == CLIPBOARD_READ_ATTEMPTS;
        let revision = clipboard_sequence();
        let read = read_clipboard_raw(app, revision);
        // Moved on by a program that renders its data on request (once: the next attempt finds it
        // rendered) or by a new copy. The "do not record" mark was looked for before the read, so
        // after a new copy it says nothing about what was read: that is how a password copied
        // right after something else got into the history.
        let now = clipboard_sequence();
        let settled = now == revision || (last_attempt && clipboard_marked_private() == Some(false));
        match read {
            ClipboardRead::Item(item) if settled => {
                state.known_sequence.store(now, Ordering::SeqCst);
                let source = if *last_sequence == 0 {
                    moment.owner_only()
                } else if let RawClipboardItem::Image { width, height, .. } = *item {
                    moment.source(Some((width, height)))
                } else {
                    moment.source(None)
                };
                let _ = sender.send((*item, source));
                *last_sequence = revision;
                return None;
            }
            ClipboardRead::Nothing if settled => {
                *last_sequence = revision;
                return None;
            }
            _ if last_attempt => return Some(revision),
            _ => thread::sleep(CLIPBOARD_READ_RETRY_DELAY),
        }
    }
    Some(sequence)
}

#[cfg(windows)]
/// State the listener window carries between messages.
///
/// The fields are `Cell`s and every entry point takes `&self` rather than `&mut self`. The
/// context lives behind a raw pointer in `GWLP_USERDATA`, so it stays reachable for the whole
/// time a handler runs: taking a `&mut` to it would be a second live mutable alias the moment
/// anything re-entered the window procedure, which is undefined behaviour even though nothing
/// on the current call path pumps messages. Interior mutability removes the hazard rather than
/// relying on that staying true.
struct ClipboardListenerContext {
    app: AppHandle,
    sender: mpsc::Sender<CapturedItem>,
    last_sequence: Cell<u32>,
    /// The revision a read is outstanding for, and how many times in a row it was rescheduled.
    unread_sequence: Cell<u32>,
    recheck_rounds: Cell<u32>,
}

/// Run a capture and, if the clipboard was locked throughout, arrange to come back to it.
///
/// The listener is purely event-driven, so a revision that is dropped here is dropped for
/// good: no later notification arrives for content that is already on the clipboard. A
/// one-shot timer on the listener window is what keeps that from happening, and it is only
/// ever armed while a read is outstanding, so an idle app still costs nothing.
#[cfg(windows)]
fn capture_or_reschedule(hwnd: HWND, context: &ClipboardListenerContext) {
    // Read out, hand a plain `&mut` to the capture, write back. `capture_clipboard_revision`
    // deliberately leaves the sequence alone when a revision is still unread, and storing
    // whatever it left preserves exactly that.
    let mut last_sequence = context.last_sequence.get();
    let unread = capture_clipboard_revision(&context.app, &context.sender, &mut last_sequence);
    context.last_sequence.set(last_sequence);

    let Some(unread) = unread else {
        context.recheck_rounds.set(0);
        unsafe { KillTimer(hwnd, CLIPBOARD_RECHECK_TIMER_ID) };
        return;
    };
    if context.unread_sequence.replace(unread) != unread {
        context.recheck_rounds.set(0);
    }
    if context.recheck_rounds.get() >= CLIPBOARD_RECHECK_MAX_ROUNDS {
        // Whoever holds the clipboard is not letting go. Stop retrying so the listener
        // thread is free for the next real change. Only this revision is given up: the current
        // one may already be newer, with its notification still on the way.
        context.recheck_rounds.set(0);
        context.last_sequence.set(unread);
        unsafe { KillTimer(hwnd, CLIPBOARD_RECHECK_TIMER_ID) };
        return;
    }
    context.recheck_rounds.set(context.recheck_rounds.get() + 1);
    unsafe {
        SetTimer(
            hwnd,
            CLIPBOARD_RECHECK_TIMER_ID,
            CLIPBOARD_RECHECK_DELAY_MS,
            None,
        )
    };
}

/// Event-driven clipboard capture: a hidden message-only window subscribes via
/// `AddClipboardFormatListener` and wakes only on `WM_CLIPBOARDUPDATE`. This replaces the old
/// fixed-interval poll so the app uses no CPU while the clipboard is idle — important for a
/// passive, always-on app.
#[cfg(windows)]
fn clipboard_watch_loop(app: AppHandle, sender: mpsc::Sender<CapturedItem>) {
    let class_name: Vec<u16> = "ClipboardManagerClipboardListener\0"
        .encode_utf16()
        .collect();

    unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null());

        let mut wnd_class: WNDCLASSW = std::mem::zeroed();
        wnd_class.lpfnWndProc = Some(clipboard_wndproc);
        wnd_class.hInstance = hinstance;
        wnd_class.lpszClassName = class_name.as_ptr();
        RegisterClassW(&wnd_class);

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }

        let context = Box::new(ClipboardListenerContext {
            app,
            sender,
            last_sequence: Cell::new(0),
            unread_sequence: Cell::new(0),
            recheck_rounds: Cell::new(0),
        });
        let context = Box::into_raw(context);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, context as isize);

        if AddClipboardFormatListener(hwnd) == 0 {
            // Could not subscribe; drop the context and bail. The window stays inert.
            drop(Box::from_raw(context));
            return;
        }

        // Capture whatever is already on the clipboard at launch (no update event fires for it).
        capture_or_reschedule(hwnd, &*context);

        let mut message: MSG = std::mem::zeroed();
        while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }

        // The pump only ends on WM_QUIT, which this app never posts; reclaim the context anyway.
        drop(Box::from_raw(context));
    }
}

#[cfg(windows)]
unsafe extern "system" fn clipboard_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            let context =
                GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ClipboardListenerContext;
            if let Some(context) = context.as_ref() {
                capture_or_reschedule(hwnd, context);
            }
            0
        }
        // Only ever armed by `capture_or_reschedule` after a read found the clipboard locked.
        WM_TIMER if wparam == CLIPBOARD_RECHECK_TIMER_ID => {
            KillTimer(hwnd, CLIPBOARD_RECHECK_TIMER_ID);
            let context =
                GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ClipboardListenerContext;
            if let Some(context) = context.as_ref() {
                capture_or_reschedule(hwnd, context);
            }
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(not(windows))]
fn clipboard_watch_loop(_app: AppHandle, _sender: mpsc::Sender<CapturedItem>) {
    // Clipboard capture is Windows-only (it relies on the Win32 clipboard sequence number and
    // change notifications). On other platforms the watcher is inert.
}

fn clipboard_retry_delay() {
    thread::sleep(CLIPBOARD_COPY_RETRY_DELAY);
}

/// Put something on the clipboard and read it back, again if it did not take.
fn copy_and_check(
    mut write: impl FnMut(&mut Clipboard) -> Result<(), String>,
    mut is_there: impl FnMut() -> Result<bool, String>,
) -> Result<OwnCopy, String> {
    let mut last_error = String::new();
    for _ in 0..CLIPBOARD_COPY_ATTEMPTS {
        let result = Clipboard::new()
            .map_err(|error| format!("Failed to access clipboard: {error}"))
            .and_then(|mut clipboard| write(&mut clipboard));
        match result {
            Ok(()) => {
                let written = clipboard_sequence();
                clipboard_retry_delay();
                let there = is_there();
                let checked = clipboard_sequence();
                if there == Ok(true) {
                    return Ok(OwnCopy { written, checked });
                }
                // It did take, and somebody copied something else since. Writing again would put
                // the older item over theirs.
                if checked != written {
                    return Ok(OwnCopy { written, checked: written });
                }
                last_error = there
                    .err()
                    .unwrap_or_else(|| "Clipboard did not contain the copied item.".to_string());
            }
            Err(error) => last_error = error,
        }
        clipboard_retry_delay();
    }
    Err(last_error)
}

fn copy_text_to_clipboard(text: &str) -> Result<OwnCopy, String> {
    copy_and_check(
        |clipboard| {
            clipboard.set_text(text).map_err(|error| format!("Failed to copy text: {error}"))
        },
        || {
            Clipboard::new()
                .and_then(|mut clipboard| clipboard.get_text())
                .map(|current| current == text)
                .map_err(|error| format!("Failed to verify copied text: {error}"))
        },
    )
}

fn copied_image_matches(width: usize, height: usize, bytes: &[u8]) -> Result<bool, String> {
    let mut clipboard =
        Clipboard::new().map_err(|error| format!("Failed to access clipboard: {error}"))?;
    let image = clipboard
        .get_image()
        .map_err(|error| format!("Failed to verify copied image: {error}"))?;

    Ok(image.width == width && image.height == height && image.bytes.as_ref() == bytes)
}

fn copy_image_to_clipboard(file_path: &Path) -> Result<OwnCopy, String> {
    let image = ImageReader::open(file_path)
        .map_err(|error| format!("Failed to open image: {error}"))?
        .with_guessed_format()
        .map_err(|error| format!("Failed to detect image format: {error}"))?
        .decode()
        .map_err(|error| format!("Failed to decode image: {error}"))?
        .to_rgba8();

    let width = usize::try_from(image.width()).map_err(|_| "Image is too wide.".to_string())?;
    let height = usize::try_from(image.height()).map_err(|_| "Image is too tall.".to_string())?;
    let bytes = image.into_raw();
    copy_and_check(
        |clipboard| {
            let data = ImageData { width, height, bytes: Cow::Borrowed(bytes.as_slice()) };
            clipboard.set_image(data).map_err(|error| format!("Failed to copy image: {error}"))
        },
        || copied_image_matches(width, height, &bytes),
    )
}

fn current_logical_window_state(window: &WebviewWindow) -> Result<WindowState, String> {
    let scale = window
        .scale_factor()
        .map_err(|error| format!("Failed to read window scale factor: {error}"))?;
    let position = window
        .outer_position()
        .map_err(|error| format!("Failed to read window position: {error}"))?;
    let size = window
        .inner_size()
        .map_err(|error| format!("Failed to read window size: {error}"))?;
    Ok(WindowState {
        x: (f64::from(position.x) / scale).round() as i32,
        y: (f64::from(position.y) / scale).round() as i32,
        width: (f64::from(size.width) / scale).round() as u32,
        height: (f64::from(size.height) / scale).round() as u32,
    })
}

fn window_bounds_from_state(state: &WindowState) -> WindowBounds {
    WindowBounds {
        x: state.x,
        y: state.y,
        width: state.width,
        height: state.height,
    }
}

/// Relax (or restore) the native minimum window width to match whether the displayers column
/// is showing. This only changes the *constraint*; it never resizes the window itself, so
/// disabling displayers makes a smaller window possible without forcing one.
fn apply_window_min_size(window: &WebviewWindow, displayers_enabled: bool) -> Result<(), String> {
    let width = if displayers_enabled {
        MIN_WINDOW_WIDTH_WITH_DISPLAYERS
    } else {
        MIN_WINDOW_WIDTH_WITHOUT_DISPLAYERS
    };
    window
        .set_min_size(Some(Size::Logical(LogicalSize {
            width,
            height: MIN_WINDOW_HEIGHT,
        })))
        .map_err(|error| format!("Failed to set window minimum size: {error}"))
}

#[cfg(windows)]
fn set_window_corner_preference(window: &WebviewWindow, preference: u32) {
    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd.0 as _,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&preference as *const u32).cast(),
            std::mem::size_of_val(&preference) as u32,
        );
    }
}

#[cfg(windows)]
fn square_window_corners(window: &WebviewWindow) {
    set_window_corner_preference(window, DWMWCP_DONOTROUND);
}

#[cfg(not(windows))]
fn square_window_corners(_window: &WebviewWindow) {}

/// `#rrggbb` as the `0x00BBGGRR` Windows wants.
fn colorref(hex: &str) -> Option<u32> {
    let digits = hex.strip_prefix('#').filter(|d| d.len() == 6)?;
    let rgb = u32::from_str_radix(digits, 16).ok()?;
    Some((rgb & 0xff) << 16 | (rgb & 0xff00) | rgb >> 16)
}

/// Paint Windows' 1px window outline, or hand it back to Windows (`None`).
#[cfg(windows)]
fn paint_window_frame(window: &WebviewWindow, border: Option<u32>) {
    const DWMWA_COLOR_DEFAULT: u32 = 0xFFFF_FFFF;
    let value = border.unwrap_or(DWMWA_COLOR_DEFAULT);
    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd.0 as _,
            DWMWA_BORDER_COLOR as u32,
            (&value as *const u32).cast(),
            std::mem::size_of_val(&value) as u32,
        );
    }
}

#[cfg(not(windows))]
fn paint_window_frame(_window: &WebviewWindow, _border: Option<u32>) {}

/// Sent by the main window: its page colour, or `None` when the setting is off.
#[tauri::command]
fn set_window_frame(app: AppHandle, state: tauri::State<'_, AppState>, colour: Option<String>) {
    let border = colour.as_deref().and_then(colorref);
    if let Ok(mut current) = state.window_border.lock() {
        *current = border;
    }
    for window in app.webview_windows().values() {
        paint_window_frame(window, border);
    }
}

/// True when the window is filling a region of the screen rather than floating freely —
/// maximized, or snapped by drag-to-edge / Win+Arrow / Snap Layouts.
///
/// This is measured geometrically, against the monitor's work area, because Windows exposes no
/// "is snapped" flag. The tempting proxy — a `WINDOWPLACEMENT.rcNormalPosition` that still
/// holds the pre-snap size — does not work: measured on this machine, snapping updates the
/// restore rect to match the snapped rect, so it never diverges. What every snap layout does
/// share is that the window sits flush against the work-area edges on two or more sides while
/// covering a large share of it, and that is what is tested here.
#[cfg(windows)]
fn is_window_snapped(hwnd: HWND) -> bool {
    unsafe {
        if IsZoomed(hwnd) != 0 {
            return true;
        }
        let mut frame: RECT = std::mem::zeroed();
        let has_frame_bounds = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut frame as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        ) == 0;
        if !has_frame_bounds && GetWindowRect(hwnd, &mut frame) == 0 {
            return false;
        }

        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if monitor.is_null() {
            return false;
        }
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(monitor, &mut info) == 0 {
            return false;
        }
        let work = info.rcWork;

        let flush_edges = [
            frame.left - work.left,
            frame.top - work.top,
            frame.right - work.right,
            frame.bottom - work.bottom,
        ]
        .iter()
        .filter(|delta| delta.abs() <= SNAP_EDGE_TOLERANCE)
        .count();
        if flush_edges < 2 {
            return false;
        }

        let spans_width =
            (frame.right - frame.left) * 100 >= (work.right - work.left) * SNAP_SPAN_PERCENT;
        let spans_height =
            (frame.bottom - frame.top) * 100 >= (work.bottom - work.top) * SNAP_SPAN_PERCENT;
        spans_width || spans_height
    }
}

/// Floating image windows get Windows 11 rounded corners while they float free, and square
/// corners the moment they are snapped — so snapped images tile flush against each other and
/// the screen edges instead of leaving rounded notches.
///
/// `last_preference` caches what was last handed to DWM (0 = nothing yet) so the per-pixel
/// `Moved` events of a window drag don't turn into a stream of redundant DWM calls.
#[cfg(windows)]
fn apply_floating_image_corners(window: &WebviewWindow, last_preference: &AtomicU32) {
    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    let hwnd = hwnd.0 as HWND;
    // A minimized window reports a placeholder rect that would read as snapped; leave the
    // current preference alone and re-evaluate when it is restored.
    if unsafe { IsIconic(hwnd) } != 0 {
        return;
    }
    let preference = if is_window_snapped(hwnd) {
        DWMWCP_DONOTROUND
    } else {
        DWMWCP_ROUND
    };
    if last_preference.swap(preference, Ordering::Relaxed) == preference {
        return;
    }
    set_window_corner_preference(window, preference);
}

#[cfg(not(windows))]
fn apply_floating_image_corners(_window: &WebviewWindow, _last_preference: &AtomicU32) {}

fn expand_borderless_edges(bounds: &WindowState) -> WindowState {
    let expand = u32::try_from(BORDERLESS_EDGE_EXPAND).unwrap_or(0);
    WindowState {
        x: bounds.x.saturating_sub(BORDERLESS_EDGE_EXPAND),
        y: bounds.y.saturating_sub(BORDERLESS_EDGE_EXPAND),
        width: bounds.width.saturating_add(expand.saturating_mul(2)),
        height: bounds.height.saturating_add(expand.saturating_mul(2)),
    }
}

fn shrink_borderless_edges(bounds: &WindowState) -> WindowState {
    let shrink = u32::try_from(BORDERLESS_EDGE_EXPAND).unwrap_or(0);
    WindowState {
        x: bounds.x.saturating_add(BORDERLESS_EDGE_EXPAND),
        y: bounds.y.saturating_add(BORDERLESS_EDGE_EXPAND),
        width: bounds.width.saturating_sub(shrink.saturating_mul(2)).max(1),
        height: bounds
            .height
            .saturating_sub(shrink.saturating_mul(2))
            .max(1),
    }
}

fn set_window_bounds(
    window: &WebviewWindow,
    bounds: &WindowState,
    expand_edges: bool,
) -> Result<(), String> {
    if bounds.width == 0 || bounds.height == 0 {
        return Ok(());
    }
    let adjusted;
    let bounds = if expand_edges {
        adjusted = expand_borderless_edges(bounds);
        &adjusted
    } else {
        bounds
    };
    // Set position first so the window lands on its target monitor, then size (resolved at
    // that monitor's scale factor), then position again to finalize — applying the size can
    // nudge the window. This is what keeps restore correct across mixed-DPI monitors.
    window
        .set_position(Position::Logical(LogicalPosition {
            x: f64::from(bounds.x),
            y: f64::from(bounds.y),
        }))
        .map_err(|error| format!("Failed to restore window position: {error}"))?;
    window
        .set_size(Size::Logical(LogicalSize {
            width: f64::from(bounds.width),
            height: f64::from(bounds.height),
        }))
        .map_err(|error| format!("Failed to restore window size: {error}"))?;
    window
        .set_position(Position::Logical(LogicalPosition {
            x: f64::from(bounds.x),
            y: f64::from(bounds.y),
        }))
        .map_err(|error| format!("Failed to restore final window position: {error}"))
}

#[tauri::command]
fn load_settings(app: AppHandle) -> Result<Settings, String> {
    read_settings(&app)
}

/// What happened to the settings file, told once. The main window asks when it has opened, and
/// again on the "settings-notice" event.
#[tauri::command]
fn take_settings_notice(state: tauri::State<'_, AppState>) -> Option<String> {
    state.settings_notice.lock().ok()?.take()
}

#[tauri::command]
fn save_settings(app: AppHandle, settings: Settings) -> Result<Settings, String> {
    // The home has exactly one writer (`save_default_window_state`). The frontend round-trips
    // the whole settings object on every toggle, so carry the stored value over whatever it
    // sent — otherwise a settings load that fell back to defaults would quietly null the home
    // out on the next checkbox click, which is the same class of bug this key exists to fix.
    //
    // The last-left record is backend-owned for the same reason: its writers are
    // `persist_window_state_inner` (drag end, close, the explicit commands) and nothing in the
    // frontend. The renderer loads `settings.window` once at startup and never refreshes it, so
    // taking it from the payload wrote the STARTUP position back over every later drag on any
    // settings save — 33 call sites, plus the `beforeunload` save that lands just after the
    // close-time persist. Measured 2026-12-08: a window dragged to the secondary monitor
    // relaunched on the primary, where it had started.
    //
    // `image_windows_always_on_top` is toggled only from image windows
    // (`toggle_image_windows_always_on_top`), so the main window's startup copy of it is just as
    // stale as its `window`.
    update_settings(&app, |stored| {
        *stored = Settings {
            window_default: stored.window_default,
            window: stored.window,
            image_windows_always_on_top: stored.image_windows_always_on_top,
            ..settings
        };
    })
}

/// Measure the window's current logical shape and write it into `window` — and, only when
/// `also_default` is set, into `window_default` as well. The flag is what keeps the two
/// records apart: the automatic saves (drag end, close) pass `false`, so nothing but the
/// explicit stamp can move the home.
fn persist_window_state_inner(
    app: &AppHandle,
    window: &WebviewWindow,
    also_default: bool,
) -> Result<Option<WindowBounds>, String> {
    // Skip while hidden or minimized: inner_size() can report a transient/tiny size that
    // would otherwise shrink the window on the next launch.
    if window.is_minimized().unwrap_or(false) || !window.is_visible().unwrap_or(true) {
        return Ok(None);
    }
    let stand_in = &app.state::<AppState>().stand_in_place;
    if also_default {
        stand_in.store(false, Ordering::SeqCst);
    } else if stand_in.load(Ordering::SeqCst) {
        return Ok(None);
    }
    let mut state = current_logical_window_state(window)?;
    if state.width == 0 || state.height == 0 {
        return Ok(None);
    }
    update_settings(app, |settings| {
        if settings.expand_borderless_edges {
            state = shrink_borderless_edges(&state);
        }
        settings.window = Some(state);
        if also_default {
            settings.window_default = Some(state);
        }
    })?;
    Ok(Some(window_bounds_from_state(&state)))
}

fn persist_window_state(
    app: &AppHandle,
    window: &WebviewWindow,
) -> Result<Option<WindowBounds>, String> {
    persist_window_state_inner(app, window, false)
}

#[tauri::command]
fn save_window_state(
    app: AppHandle,
    window: WebviewWindow,
) -> Result<Option<WindowBounds>, String> {
    persist_window_state(&app, &window)
}

/// The explicit "Save as default position" stamp. Writes the home (`window_default`) and the
/// last-left record (`window`) together, so the app also *opens* where the user just declared
/// it belongs instead of waiting for the next drag to agree.
#[tauri::command]
fn save_default_window_state(
    app: AppHandle,
    window: WebviewWindow,
) -> Result<Option<WindowBounds>, String> {
    persist_window_state_inner(&app, &window, true)
}

// ---------- recording a placement: the END of a gesture, never a move ----------
//
// A window the user drags runs inside Windows' modal size/move loop and gets
// WM_ENTERSIZEMOVE / WM_EXITSIZEMOVE around it. A window *Windows* relocates --
// shoved off a display that vanished, or clamped to a work area that changed --
// is moved by fiat and enters no loop at all. Keying the save on the end of the
// loop makes an OS relocation structurally unrecordable rather than merely
// guarded.
//
// This replaces the frontend's `blur` + `resize` listeners. Neither is a
// placement signal: a display topology change blurs every window on the desktop
// at once, and measured 2026-08-29 that made three sibling apps write the swept
// position into their own records within 245 ms of each other, losing where they
// belonged with no way back. This app escaped only because its record happened
// not to be rewritten; the defect was identical.

#[cfg(target_os = "windows")]
static SHAPE_APP: std::sync::OnceLock<AppHandle> = std::sync::OnceLock::new();
#[cfg(target_os = "windows")]
static SHAPE_SAVE_WAITING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Debounce to the end of a gesture: one waiter per drag, not one per message.
#[cfg(target_os = "windows")]
fn schedule_shape_save() {
    if SHAPE_SAVE_WAITING.swap(true, Ordering::SeqCst) {
        return;
    }
    if SHAPE_APP.get().is_none() {
        SHAPE_SAVE_WAITING.store(false, Ordering::SeqCst);
        return;
    }
    thread::spawn(|| {
        thread::sleep(Duration::from_millis(250));
        SHAPE_SAVE_WAITING.store(false, Ordering::SeqCst);
        on_main_thread(|app| {
            if let Some(w) = app.get_webview_window("main") {
                app.state::<AppState>().stand_in_place.store(false, Ordering::SeqCst);
                let _ = persist_window_state(app, &w);
            }
        });
    });
}

#[cfg(target_os = "windows")]
mod drag_watch {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use tauri::WebviewWindow;

    type Hwnd = *mut c_void;
    type WndProc = unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize;

    #[link(name = "user32")]
    extern "system" {
        fn SetWindowLongPtrW(hwnd: Hwnd, index: i32, value: isize) -> isize;
        fn CallWindowProcW(prev: WndProc, hwnd: Hwnd, msg: u32, w: usize, l: isize) -> isize;
        fn DefWindowProcW(hwnd: Hwnd, msg: u32, w: usize, l: isize) -> isize;
    }

    const GWLP_WNDPROC: i32 = -4;
    const WM_EXITSIZEMOVE: u32 = 0x0232;

    static OLD_WNDPROC: AtomicIsize = AtomicIsize::new(0);

    unsafe extern "system" fn wndproc(hwnd: Hwnd, msg: u32, w: usize, l: isize) -> isize {
        if msg == WM_EXITSIZEMOVE {
            super::schedule_shape_save();
        }
        let prev = OLD_WNDPROC.load(Ordering::Relaxed);
        if prev == 0 {
            return DefWindowProcW(hwnd, msg, w, l);
        }
        CallWindowProcW(std::mem::transmute::<isize, WndProc>(prev), hwnd, msg, w, l)
    }

    /// Chain onto the window's proc. Observing only -- every message is passed on.
    pub fn install(window: &WebviewWindow) {
        let Ok(handle) = window.hwnd() else {
            return;
        };
        let hwnd = handle.0 as Hwnd;
        unsafe {
            let prev = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, wndproc as *const () as isize);
            OLD_WNDPROC.store(prev, Ordering::Relaxed);
        }
    }
}

#[tauri::command]
fn window_show(window: WebviewWindow, state: tauri::State<'_, AppState>) -> Result<(), String> {
    state.window_shown.store(true, Ordering::SeqCst);
    window.show().map_err(|error| error.to_string())
}

#[tauri::command]
fn set_displayers_enabled_window_constraint(
    window: WebviewWindow,
    enabled: bool,
) -> Result<(), String> {
    apply_window_min_size(&window, enabled)
}

#[tauri::command]
fn adjust_window_borderless_edges(window: WebviewWindow, expand: bool) -> Result<(), String> {
    let bounds = current_logical_window_state(&window)?;
    let adjusted = if expand {
        expand_borderless_edges(&bounds)
    } else {
        shrink_borderless_edges(&bounds)
    };

    set_window_bounds(&window, &adjusted, false)
}

#[tauri::command]
fn drain_clipboard_items(state: tauri::State<'_, AppState>) -> Vec<ClipboardItem> {
    let Ok(mut pending) = state.pending_items.lock() else {
        return Vec::new();
    };
    pending.drain(..).collect()
}

/// The main window's report of the cached files it has on show, after every change to the grid.
#[tauri::command]
fn set_shown_files(state: tauri::State<'_, AppState>, paths: Vec<PathBuf>) {
    if let Ok(mut shown) = state.shown_files.lock() {
        *shown = paths.into_iter().collect();
    }
}

#[tauri::command]
fn clear_history(app: AppHandle, state: tauri::State<'_, AppState>) {
    if let Ok(mut pending) = state.pending_items.lock() {
        pending.clear();
    }
    clean_history_cache(&app);
    if let Ok(path) = hidden_history_path(&app) {
        let _ = fs::remove_file(path);
    }
}

#[tauri::command]
fn save_hidden_history(app: AppHandle, items: Vec<ClipboardItem>) -> Result<(), String> {
    let path = hidden_history_path(&app)?;
    let data = serde_json::to_string_pretty(&items)
        .map_err(|error| format!("Failed to serialize hidden history: {error}"))?;
    settings_file::write_whole(&path, data.as_bytes())
        .map_err(|error| format!("Failed to save hidden history: {error}"))
}

/// Whether a saved history entry is still worth restoring.
///
/// An image entry points at a file in the clipboard cache, and that cache is wiped at startup
/// and trimmed while running, so a saved entry easily outlives the file it names. Restoring one
/// of those puts a tile in the grid that can never render and can never be copied back, so they
/// are dropped on the way in.
///
/// A text entry has no backing file, so nothing bounded its lifetime at all — this is the only
/// place in the app where clipboard *text* survives a restart, and it survived indefinitely.
/// It now expires, so a password that happened to be pushed out of the visible grid does not
/// sit in the roaming profile for weeks.
fn hidden_history_item_retained(item: &ClipboardItem, now: u128) -> bool {
    match item.file_path.as_deref() {
        Some(path) => Path::new(path).is_file(),
        None => now.saturating_sub(item.created_at) < HIDDEN_HISTORY_TEXT_TTL_MS,
    }
}

#[tauri::command]
fn load_hidden_history(app: AppHandle) -> Result<Vec<ClipboardItem>, String> {
    let path = hidden_history_path(&app)?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let data = fs::read_to_string(path)
        .map_err(|error| format!("Failed to read hidden history: {error}"))?;
    let items = serde_json::from_str::<Vec<ClipboardItem>>(&data)
        .map_err(|error| format!("Failed to parse hidden history: {error}"))?;
    let now = now_ms();
    Ok(items
        .into_iter()
        .filter(|item| hidden_history_item_retained(item, now))
        .collect())
}

/// Drop saved hidden-history entries whose cached images are gone, and text entries past their
/// expiry. Called right after the startup cache wipe, which is what orphans the image ones in
/// the first place — and it also rewrites the file, so an expired text entry is removed from
/// disk rather than merely filtered out on the way in.
fn prune_hidden_history(app: &AppHandle) {
    let Ok(path) = hidden_history_path(app) else {
        return;
    };
    if !path.exists() {
        return;
    }
    let Ok(data) = fs::read_to_string(&path) else {
        return;
    };
    let Ok(items) = serde_json::from_str::<Vec<ClipboardItem>>(&data) else {
        let _ = fs::remove_file(&path);
        return;
    };
    let total = items.len();
    let now = now_ms();
    let kept: Vec<ClipboardItem> = items
        .into_iter()
        .filter(|item| hidden_history_item_retained(item, now))
        .collect();
    if kept.len() == total {
        return;
    }
    if kept.is_empty() {
        let _ = fs::remove_file(&path);
        return;
    }
    if let Ok(data) = serde_json::to_string_pretty(&kept) {
        let _ = settings_file::write_whole(&path, data.as_bytes());
    }
}

/// Returns whether the clipboard still held the last item the main window knows of, untouched
/// by any other program, just before this copy.
#[tauri::command]
fn copy_item_to_clipboard(
    app: AppHandle,
    window: WebviewWindow,
    kind: String,
    text: Option<String>,
    file_path: Option<String>,
) -> Result<bool, String> {
    let state = app.state::<AppState>();
    let before = clipboard_sequence();
    let untouched = before != 0 && before == state.known_sequence.load(Ordering::SeqCst);
    state
        .own_clipboard_write_active
        .store(true, Ordering::SeqCst);
    let result = match kind.as_str() {
        "text" => match text {
            Some(text) => copy_text_to_clipboard(&text),
            None => Err("No text content was supplied.".to_string()),
        },
        "image" => match file_path {
            Some(file_path) => {
                let path = PathBuf::from(&file_path);
                if renderer_path_allowed(&app, &path) {
                    copy_image_to_clipboard(&path)
                } else {
                    Err("Refusing to read an image outside the app's own directories.".to_string())
                }
            }
            None => Err("No image path was supplied.".to_string()),
        },
        _ => Err("Unsupported clipboard item type.".to_string()),
    };
    // Record our own write's sequence number *before* clearing the in-progress flag, so the
    // listener can never observe a window where the flag is down but the sequence isn't yet
    // ignored — which would make it re-capture the item we just copied.
    if let Ok(copy) = &result {
        remember_own_copy(&state, copy);
        // The main window is not told what an image window copies.
        let known = if window.label() == "main" { copy.checked } else { 0 };
        state.known_sequence.store(known, Ordering::SeqCst);
    }
    state
        .own_clipboard_write_active
        .store(false, Ordering::SeqCst);
    result.map(|_| untouched)
}

#[tauri::command]
fn save_image_as_default(app: AppHandle, file_path: String) -> Result<String, String> {
    let source = PathBuf::from(file_path);
    // Only ever called with the path of an item already in the grid, so it never legitimately
    // names anything outside the app's own directories.
    if !renderer_path_allowed(&app, &source) {
        return Err("Refusing to read an image outside the app's own directories.".to_string());
    }
    let image = open_bounded_image(&source)?
        .decode()
        .map_err(|error| format!("Failed to decode image: {error}"))?
        .to_rgba8();

    let dir = default_images_dir(&app)?;
    fs::create_dir_all(&dir)
        .map_err(|error| format!("Failed to create default image directory: {error}"))?;
    let path = dir.join(format!("default-{}.png", now_ms()));
    image
        .save_with_format(&path, ImageFormat::Png)
        .map_err(|error| format!("Failed to save default image: {error}"))?;
    Ok(path.to_string_lossy().to_string())
}

fn path_is_within(dir: &Path, candidate: &Path) -> bool {
    match (dir.canonicalize(), candidate.canonicalize()) {
        (Ok(dir), Ok(candidate)) => candidate.starts_with(dir),
        _ => false,
    }
}

/// Paths of every image in the shared default-image pool, newest first.
#[tauri::command]
fn list_default_images(app: AppHandle) -> Result<Vec<String>, String> {
    let dir = default_images_dir(&app)?;
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut entries: Vec<(u128, String)> = fs::read_dir(&dir)
        .map_err(|error| format!("Failed to read default images: {error}"))?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_file() || !is_image_path(&path) {
                return None;
            }
            let modified = entry
                .metadata()
                .ok()
                .and_then(|meta| meta.modified().ok())
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_millis())
                .unwrap_or_default();
            Some((modified, path.to_string_lossy().to_string()))
        })
        .collect();
    entries.sort_by(|a, b| b.0.cmp(&a.0));
    Ok(entries.into_iter().map(|(_, path)| path).collect())
}

/// Copy a chosen image into the shared pool verbatim (preserving its format).
#[tauri::command]
fn add_default_image(app: AppHandle, file_path: String) -> Result<String, String> {
    let source = PathBuf::from(&file_path);
    if !source.is_file() || !is_image_path(&source) {
        return Err("Selected file is not a supported image.".to_string());
    }
    // This one does legitimately take a path from outside the app — it is what the file dialog
    // returns — so instead of a location check it gets a size ceiling and a header check.
    // Reading the dimensions decodes no pixels, so an oversized or malformed file is rejected
    // before it is copied into a directory the app then enumerates and renders.
    let size = fs::metadata(&source)
        .map_err(|error| format!("Failed to read image: {error}"))?
        .len();
    if size > MAX_POOL_IMAGE_BYTES {
        return Err("Selected image is too large.".to_string());
    }
    open_bounded_image(&source)?
        .into_dimensions()
        .map_err(|error| format!("Failed to read image dimensions: {error}"))?;
    let dir = default_images_dir(&app)?;
    fs::create_dir_all(&dir)
        .map_err(|error| format!("Failed to create default image directory: {error}"))?;
    let ext = source
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("png")
        .to_lowercase();
    let dest = dir.join(format!("default-{}.{ext}", now_ms()));
    copy_contents(&source, &dest)
        .map_err(|error| format!("Failed to add default image: {error}"))?;
    Ok(dest.to_string_lossy().to_string())
}

/// Delete an image from the shared pool. Refuses paths outside the pool directory.
#[tauri::command]
fn remove_default_image(app: AppHandle, file_path: String) -> Result<(), String> {
    let dir = default_images_dir(&app)?;
    let target = PathBuf::from(&file_path);
    if !path_is_within(&dir, &target) {
        return Err("Refusing to delete a file outside the default image pool.".to_string());
    }
    fs::remove_file(&target).map_err(|error| format!("Failed to remove default image: {error}"))
}

/// Save whatever image is currently on the clipboard (raw bitmap or a copied image file)
/// into the shared pool. Returns the new path, or `None` if the clipboard holds no image.
#[tauri::command]
fn paste_default_image(app: AppHandle) -> Result<Option<String>, String> {
    let dir = default_images_dir(&app)?;
    fs::create_dir_all(&dir)
        .map_err(|error| format!("Failed to create default image directory: {error}"))?;

    let mut clipboard =
        Clipboard::new().map_err(|error| format!("Failed to access clipboard: {error}"))?;

    // A raw bitmap (e.g. a screenshot or a copied image region). Transparent ones from a browser
    // are beyond arboard; see `read_clipboard_dib`.
    let bitmap = match clipboard.get_image() {
        Ok(image) => Some(image),
        Err(arboard::Error::ContentNotAvailable) => None,
        Err(_) => read_clipboard_dib().ok().flatten().map(|(width, height, bytes)| ImageData {
            width: width as usize,
            height: height as usize,
            bytes: Cow::Owned(bytes),
        }),
    };
    if let Some(image) = bitmap {
        let (raw_width, raw_height) = (image.width, image.height);
        let width =
            u32::try_from(raw_width).map_err(|_| "Clipboard image is too wide.".to_string())?;
        let height =
            u32::try_from(raw_height).map_err(|_| "Clipboard image is too tall.".to_string())?;
        let bytes = image.bytes.into_owned();
        if bytes.len() == raw_width.saturating_mul(raw_height).saturating_mul(4) {
            let path = dir.join(format!("default-{}.png", now_ms()));
            let file = File::create(&path)
                .map_err(|error| format!("Failed to create default image file: {error}"))?;
            let encoder =
                PngEncoder::new_with_quality(file, CompressionType::Fast, FilterType::NoFilter);
            encoder
                .write_image(&bytes, width, height, ColorType::Rgba8.into())
                .map_err(|error| format!("Failed to save pasted image: {error}"))?;
            return Ok(Some(path.to_string_lossy().to_string()));
        }
    }

    // A copied image file on disk.
    if let Ok(paths) = clipboard.get().file_list() {
        if let Some(source) = paths
            .into_iter()
            .find(|path| path.is_file() && is_image_path(path))
        {
            let ext = source
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or("png")
                .to_lowercase();
            let dest = dir.join(format!("default-{}.{ext}", now_ms()));
            copy_contents(&source, &dest)
                .map_err(|error| format!("Failed to add pasted image: {error}"))?;
            return Ok(Some(dest.to_string_lossy().to_string()));
        }
    }

    Ok(None)
}

#[tauri::command]
fn window_minimize(window: WebviewWindow) -> Result<(), String> {
    window.minimize().map_err(|error| error.to_string())
}

/// Minimize every floating image window (labels `image-*`). They are not skip-taskbar, so each
/// one stays reachable from the taskbar afterwards.
#[tauri::command]
fn minimize_all_image_windows(app: AppHandle) -> Result<(), String> {
    for (label, window) in app.webview_windows() {
        if label.starts_with("image-") {
            let _ = window.minimize();
        }
    }
    Ok(())
}

/// Flip the app-wide "image windows always on top" choice, persist it, and apply it to every
/// open floating image window (labels `image-*`). Returns the new state.
#[tauri::command]
fn toggle_image_windows_always_on_top(app: AppHandle) -> Result<bool, String> {
    let on_top = update_settings(&app, |settings| {
        settings.image_windows_always_on_top = !settings.image_windows_always_on_top;
    })?
    .image_windows_always_on_top;
    for (label, window) in app.webview_windows() {
        if label.starts_with("image-") {
            let _ = window.set_always_on_top(on_top);
        }
    }
    Ok(on_top)
}

#[tauri::command]
fn get_image_windows_always_on_top(app: AppHandle) -> bool {
    read_settings(&app).unwrap_or_default().image_windows_always_on_top
}

#[tauri::command]
fn window_close(window: WebviewWindow) -> Result<(), String> {
    window.close().map_err(|error| error.to_string())
}

#[tauri::command]
fn window_start_drag(window: WebviewWindow) -> Result<(), String> {
    window.start_dragging().map_err(|error| error.to_string())
}

/// Close every floating image window owned by `owner_label` when that owner window is
/// destroyed, so viewers never outlive the window that spawned them.
fn register_owner_cascade_close(app: &AppHandle, owner_label: &str) {
    let app = app.clone();
    let owner_label = owner_label.to_string();
    if let Some(window) = app.get_webview_window(&owner_label) {
        window.on_window_event(move |event| {
            if !matches!(event, WindowEvent::Destroyed) {
                return;
            }
            let state = app.state::<AppState>();
            let owned: Vec<String> = state
                .image_owners
                .lock()
                .map(|owners| {
                    owners
                        .iter()
                        .filter(|(_, owner)| owner.as_str() == owner_label)
                        .map(|(label, _)| label.clone())
                        .collect()
                })
                .unwrap_or_default();
            for label in owned {
                if let Some(image_window) = app.get_webview_window(&label) {
                    let _ = image_window.close();
                }
            }
        });
    }
}

/// A rectangle in logical screen coordinates, used to place floating image windows.
#[derive(Clone, Copy, Debug)]
struct FloatRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl FloatRect {
    fn right(&self) -> f64 {
        self.x + self.w
    }

    fn bottom(&self) -> f64 {
        self.y + self.h
    }

    fn intersects(&self, other: &FloatRect) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    /// Gap between two rectangles (0 when they touch or overlap).
    fn distance_to(&self, other: &FloatRect) -> f64 {
        let dx = (other.x - self.right()).max(self.x - other.right()).max(0.0);
        let dy = (other.y - self.bottom()).max(self.y - other.bottom()).max(0.0);
        dx.hypot(dy)
    }
}

/// The monitor's work area (minus the taskbar) in logical coordinates.
fn monitor_work_rect(monitor: &tauri::Monitor) -> FloatRect {
    let scale = monitor.scale_factor();
    let work = monitor.work_area();
    FloatRect {
        x: f64::from(work.position.x) / scale,
        y: f64::from(work.position.y) / scale,
        w: f64::from(work.size.width) / scale,
        h: f64::from(work.size.height) / scale,
    }
}

/// Whether the user could see and grab a window opened at `bounds`. Every monitor is a work area
/// in physical pixels and its scale: the stored numbers are logical, and mean a place on a
/// monitor only at that monitor's scale.
fn is_reachable(bounds: &WindowState, monitors: &[(FloatRect, f64)]) -> bool {
    // The strip along the top is what a window is dragged by.
    const STRIP: f64 = 40.0;
    const ENOUGH_ACROSS: f64 = 80.0;
    const ENOUGH_DOWN: f64 = 16.0;
    monitors.iter().any(|(work, scale)| {
        let (x, y) = (f64::from(bounds.x) * scale, f64::from(bounds.y) * scale);
        let across = work.right().min(x + f64::from(bounds.width) * scale) - work.x.max(x);
        let down = work.bottom().min(y + STRIP * scale) - work.y.max(y);
        across >= ENOUGH_ACROSS * scale && down >= ENOUGH_DOWN * scale
    })
}

/// Where the window opens: where it was left, else its home, else the middle of the primary
/// monitor. The first is by far the usual one; the rest are for a monitor that has been
/// unplugged since. The flag says the place is a stand-in.
fn opening_place(
    last_left: WindowState,
    home: Option<WindowState>,
    monitors: &[(FloatRect, f64)],
    primary: Option<(FloatRect, f64)>,
) -> (WindowState, bool) {
    if monitors.is_empty() || is_reachable(&last_left, monitors) {
        return (last_left, false);
    }
    if let Some(home) = home.filter(|home| is_reachable(home, monitors)) {
        return (home, true);
    }
    let Some((work, scale)) = primary.or_else(|| monitors.first().copied()) else {
        return (last_left, false);
    };
    let width = f64::from(last_left.width).min(work.w / scale);
    let height = f64::from(last_left.height).min(work.h / scale);
    let middle = WindowState {
        x: (work.x / scale + (work.w / scale - width) / 2.0).round() as i32,
        y: (work.y / scale + (work.h / scale - height) / 2.0).round() as i32,
        width: width.round() as u32,
        height: height.round() as u32,
    };
    (middle, true)
}

/// The monitor's work area in physical pixels, and its scale.
fn monitor_physical(monitor: &tauri::Monitor) -> (FloatRect, f64) {
    let work = monitor.work_area();
    let area = FloatRect {
        x: f64::from(work.position.x),
        y: f64::from(work.position.y),
        w: f64::from(work.size.width),
        h: f64::from(work.size.height),
    };
    (area, monitor.scale_factor())
}

/// Where to put a `width`×`height` image window inside `work` without covering `owner`.
/// Tries the strips right of, left of, below and above the owner, takes the one that shows
/// the image largest (shrinking it, aspect kept, when the strip is too small), and on a tie
/// the side nearest the cursor. Returns the fit (1.0 = unshrunk) and the window's position
/// and (possibly shrunk) size.
fn place_outside_owner(
    owner: &FloatRect,
    work: &FloatRect,
    cursor_x: f64,
    cursor_y: f64,
    width: f64,
    height: f64,
) -> Option<(f64, FloatRect)> {
    // Space between the owner and the new window, and the undecorated window's invisible
    // resize frame (outer size exceeds the inner size we set by ~18x10 physical px).
    const GAP: f64 = 8.0;
    const FRAME_W: f64 = 16.0;
    const FRAME_H: f64 = 10.0;

    if !owner.intersects(work) {
        // The owner is on another monitor: this whole work area is free.
        let fit = ((work.w - FRAME_W) / width)
            .min((work.h - FRAME_H) / height)
            .min(1.0);
        if fit <= 0.0 {
            return None;
        }
        let (w, h) = (width * fit, height * fit);
        return Some((
            fit,
            FloatRect {
                x: work.x + (work.w - w) / 2.0,
                y: work.y + (work.h - h) / 2.0,
                w,
                h,
            },
        ));
    }

    #[derive(Clone, Copy)]
    enum Side {
        Right,
        Left,
        Below,
        Above,
    }
    let strips = [
        (Side::Right, owner.right() + GAP, work.right(), (cursor_x - owner.right()).abs()),
        (Side::Left, work.x, owner.x - GAP, (cursor_x - owner.x).abs()),
        (Side::Below, owner.bottom() + GAP, work.bottom(), (cursor_y - owner.bottom()).abs()),
        (Side::Above, work.y, owner.y - GAP, (cursor_y - owner.y).abs()),
    ];

    let mut best: Option<(f64, f64, FloatRect)> = None;
    for (side, start, end, cursor_distance) in strips {
        let (strip_w, strip_h) = match side {
            Side::Right | Side::Left => (end - start, work.h),
            Side::Below | Side::Above => (work.w, end - start),
        };
        let fit = ((strip_w - FRAME_W) / width)
            .min((strip_h - FRAME_H) / height)
            .min(1.0);
        if fit <= 0.0 {
            continue;
        }
        let (w, h) = (width * fit, height * fit);
        let footprint_w = w + FRAME_W;
        let footprint_h = h + FRAME_H;
        let rect = match side {
            Side::Right | Side::Left => FloatRect {
                x: if matches!(side, Side::Right) { start } else { end - footprint_w },
                y: (cursor_y - h / 2.0).max(work.y).min(work.bottom() - footprint_h),
                w,
                h,
            },
            Side::Below | Side::Above => FloatRect {
                x: (cursor_x - w / 2.0).max(work.x).min(work.right() - footprint_w),
                y: if matches!(side, Side::Below) { start } else { end - footprint_h },
                w,
                h,
            },
        };
        let better = match best {
            None => true,
            Some((best_fit, best_distance, _)) => {
                fit > best_fit + 1e-6
                    || ((fit - best_fit).abs() <= 1e-6 && cursor_distance < best_distance)
            }
        };
        if better {
            best = Some((fit, cursor_distance, rect));
        }
    }
    best.map(|(fit, _, rect)| (fit, rect))
}

/// The factor a floating image window opens at, relative to the image's natural size.
/// `mode` is `opened_image_size` (0 = fit `default_fit`, never upscaled; else percent of true
/// size, shrunk to fit `avail`). `screen_cap` then bounds each dimension to that percent of the
/// monitor, whatever the mode. All sizes are logical pixels, given as (width, height).
fn opened_image_scale(
    mode: i32,
    screen_cap: u32,
    monitor: (f64, f64),
    default_fit: (f64, f64),
    avail: (f64, f64),
    natural: (f64, f64),
) -> f64 {
    let (nat_w, nat_h) = (natural.0.max(1.0), natural.1.max(1.0));
    let base = if mode == OPENED_IMAGE_SIZE_DEFAULT {
        (default_fit.0 / nat_w).min(default_fit.1 / nat_h).min(1.0)
    } else {
        let desired = f64::from(mode) / 100.0;
        desired.min(avail.0 / nat_w).min(avail.1 / nat_h)
    };
    let cap = f64::from(screen_cap.clamp(OPENED_IMAGE_SCREEN_CAP_MIN, OPENED_IMAGE_SCREEN_CAP_MAX))
        / 100.0;
    base.min(monitor.0 * cap / nat_w).min(monitor.1 * cap / nat_h)
}

/// Open a clipboard image in its own borderless floating window, sized to fit the image
/// within the monitor and placed beside (not on top of) the window it was opened from.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn open_image_window(
    app: AppHandle,
    window: WebviewWindow,
    path: String,
    cursor_x: f64,
    cursor_y: f64,
    natural_w: f64,
    natural_h: f64,
) -> Result<(), String> {
    // The new window renders this path through the asset protocol, so check it before any of
    // the geometry work below.
    if !renderer_path_allowed(&app, Path::new(&path)) {
        return Err("Refusing to open an image outside the app's own directories.".to_string());
    }

    let scale = window
        .scale_factor()
        .map_err(|error| format!("Failed to read scale factor: {error}"))?;
    let owner_position = window
        .outer_position()
        .map_err(|error| format!("Failed to read window position: {error}"))?;
    let owner_x = f64::from(owner_position.x) / scale;
    let owner_y = f64::from(owner_position.y) / scale;
    let cursor_screen_x = owner_x + cursor_x;
    let cursor_screen_y = owner_y + cursor_y;

    let monitor = window
        .current_monitor()
        .map_err(|error| format!("Failed to read current monitor: {error}"))?
        .ok_or_else(|| "No monitor found for window.".to_string())?;
    let monitor_scale = monitor.scale_factor();
    let monitor_x = f64::from(monitor.position().x) / monitor_scale;
    let monitor_y = f64::from(monitor.position().y) / monitor_scale;
    let monitor_w = f64::from(monitor.size().width) / monitor_scale;
    let monitor_h = f64::from(monitor.size().height) / monitor_scale;

    const MIN_WIDTH: f64 = 200.0;
    const MIN_HEIGHT: f64 = 150.0;
    const CURSOR_GAP: f64 = 12.0;
    // "Default" mode fits the image into this comfortable share of the monitor (never upscaling
    // past native) — previously it was capped to the small clipboard window, which made images
    // open tiny.
    const DEFAULT_MONITOR_FRACTION: f64 = 0.72;
    // Keep a little clearance around any opened window so it never sits flush to the monitor
    // edges, even at "True size".
    const SCREEN_MARGIN: f64 = 96.0;

    let settings = read_settings(&app).unwrap_or_default();
    let avail_w = (monitor_w - SCREEN_MARGIN).max(MIN_WIDTH);
    let avail_h = (monitor_h - SCREEN_MARGIN).max(MIN_HEIGHT);
    let nat_w = natural_w.max(1.0);
    let nat_h = natural_h.max(1.0);

    let size_scale = opened_image_scale(
        settings.opened_image_size,
        settings.opened_image_screen_cap,
        (monitor_w, monitor_h),
        (avail_w * DEFAULT_MONITOR_FRACTION, avail_h * DEFAULT_MONITOR_FRACTION),
        (avail_w, avail_h),
        (nat_w, nat_h),
    );

    let mut width = (nat_w * size_scale).max(MIN_WIDTH.min(avail_w));
    let mut height = (nat_h * size_scale).max(MIN_HEIGHT.min(avail_h));

    // Open OUTSIDE the clipboard manager, so its grid stays clickable for the next item.
    let owner_size = window
        .outer_size()
        .map_err(|error| format!("Failed to read window size: {error}"))?;
    let owner_rect = FloatRect {
        x: owner_x,
        y: owner_y,
        w: f64::from(owner_size.width) / scale,
        h: f64::from(owner_size.height) / scale,
    };
    let current_work = monitor_work_rect(&monitor);
    let mut other_works: Vec<FloatRect> = window
        .available_monitors()
        .unwrap_or_default()
        .iter()
        .filter(|other| other.position() != monitor.position())
        .map(monitor_work_rect)
        .collect();
    // Nearest monitor first, should the current one have no room beside the owner.
    other_works.sort_by(|a, b| {
        a.distance_to(&owner_rect)
            .partial_cmp(&b.distance_to(&owner_rect))
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    // Stay on the owner's monitor unless the room beside it would shrink the image below
    // half size; then take whichever monitor shows it largest (nearest wins a tie).
    const STAY_ON_MONITOR_FIT: f64 = 0.5;
    let candidates: Vec<(f64, FloatRect)> = std::iter::once(current_work)
        .chain(other_works)
        .filter_map(|work| {
            place_outside_owner(&owner_rect, &work, cursor_screen_x, cursor_screen_y, width, height)
                .filter(|(_, p)| p.w >= MIN_WIDTH.min(width) && p.h >= MIN_HEIGHT.min(height))
        })
        .collect();
    let placement = match candidates.first() {
        Some(&(fit, rect)) if fit >= STAY_ON_MONITOR_FIT => Some(rect),
        _ => candidates
            .iter()
            .fold(None::<(f64, FloatRect)>, |best, &(fit, rect)| match best {
                Some((best_fit, _)) if best_fit >= fit - 1e-6 => best,
                _ => Some((fit, rect)),
            })
            .map(|(_, rect)| rect),
    };

    let (target_x, target_y) = if let Some(placement) = placement {
        width = placement.w;
        height = placement.h;
        (placement.x, placement.y)
    } else {
        // No room anywhere outside the owner (e.g. it is maximized on the only monitor): fall
        // back to opening at the cursor. The left edge sits slightly left of the pointer so it
        // lands inside the draggable edge band; vertically centered; clamped to the monitor.
        (
            (cursor_screen_x - CURSOR_GAP)
                .max(monitor_x)
                .min(monitor_x + monitor_w - width),
            (cursor_screen_y - height / 2.0)
                .max(monitor_y)
                .min(monitor_y + monitor_h - height),
        )
    };

    let state = app.state::<AppState>();
    let window_id = state.image_window_counter.fetch_add(1, Ordering::Relaxed) + 1;
    let label = format!("image-{window_id}");

    if let Ok(mut paths) = state.image_paths.lock() {
        paths.insert(label.clone(), path);
    }
    if let Ok(mut owners) = state.image_owners.lock() {
        owners.insert(label.clone(), window.label().to_string());
    }

    let image_window = WebviewWindowBuilder::new(
        &app,
        label.clone(),
        WebviewUrl::App("image-view.html".into()),
    )
    .title("Image")
    .decorations(false)
    .resizable(true)
    .shadow(true)
    // Shown once it is in place; it used to flash up on the primary monitor first.
    .visible(false)
    .always_on_top(settings.image_windows_always_on_top)
    .background_color(Color(17, 17, 17, 255)) // Onyx +2, as in tauri.conf.json
    // Must match the main window's `additionalBrowserArgs` (see tauri.conf.json):
    // WebView2 shares one environment per unique arg set across the whole process, so
    // a second webview with different args fails to initialize and comes up blank.
    .additional_browser_args("--disable-features=msWebOOUI,msPdfOOUI --disable-gpu")
    .build()
    .map_err(|error| format!("Failed to build image window: {error}"))?;

    let border = state.window_border.lock().ok().and_then(|b| *b);
    paint_window_frame(&image_window, border);

    let corner_preference = Arc::new(AtomicU32::new(0));
    apply_floating_image_corners(&image_window, &corner_preference);
    let _ = set_window_bounds(
        &image_window,
        &WindowState {
            x: target_x.round() as i32,
            y: target_y.round() as i32,
            width: width.round() as u32,
            height: height.round() as u32,
        },
        false,
    );
    let _ = image_window.show();
    let _ = image_window.set_focus();

    let app_for_cleanup = app.clone();
    let label_for_cleanup = label.clone();
    image_window.on_window_event(move |event| match event {
        // Snapping the window changes its size and position, so re-decide rounded vs square
        // corners on every geometry change.
        WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
            if let Some(window) = app_for_cleanup.get_webview_window(&label_for_cleanup) {
                apply_floating_image_corners(&window, &corner_preference);
            }
        }
        WindowEvent::Destroyed => {
            if let Ok(mut paths) = app_for_cleanup.state::<AppState>().image_paths.lock() {
                paths.remove(&label_for_cleanup);
            }
            if let Ok(mut owners) = app_for_cleanup.state::<AppState>().image_owners.lock() {
                owners.remove(&label_for_cleanup);
            }
        }
        _ => {}
    });

    Ok(())
}

#[tauri::command]
fn get_assigned_image_path(window: WebviewWindow, state: tauri::State<AppState>) -> Option<String> {
    state.image_paths.lock().ok()?.get(window.label()).cloned()
}

/// The saved file an enlarged image stands for, or `None` when nothing on disk outlives the
/// clipboard cache. Reads and decodes files, so never on the main thread.
fn saved_original(
    copy: &Path,
    copied: Option<SystemTime>,
    source: Option<PathBuf>,
    pool: Option<PathBuf>,
) -> Option<PathBuf> {
    if source.is_some() {
        return source;
    }
    // Pool images are the user's own saved files already.
    if pool.is_some_and(|pool| path_is_within(&pool, copy)) {
        return Some(copy.to_path_buf());
    }
    originals::find_screenshot(copy, copied, &originals::screenshot_root()?)
}

/// Called by a floating image window once its picture has loaded: start timing how long it is
/// visible (view_log.rs). Only plain values go to the worker thread, never a Tauri handle.
#[tauri::command]
fn view_log_show(app: AppHandle, window: WebviewWindow, state: tauri::State<AppState>) {
    #[cfg(windows)]
    {
        let at = Instant::now();
        let label = window.label().to_string();
        let Ok(hwnd) = window.hwnd() else { return };
        let hwnd = hwnd.0 as isize;
        let Some(copy) = state
            .image_paths
            .lock()
            .ok()
            .and_then(|paths| paths.get(&label).map(PathBuf::from))
        else {
            return;
        };
        let source = state
            .image_sources
            .lock()
            .ok()
            .and_then(|sources| sources.get(&copy).cloned());
        let copied = state
            .repeat_copies
            .lock()
            .ok()
            .and_then(|repeats| repeats.get(&copy).copied());
        let pool = default_images_dir(&app).ok();
        thread::spawn(move || {
            let known = source.is_some();
            if let Some(original) = saved_original(&copy, copied, source, pool) {
                // Enlarging the same image again need not compare pixels again.
                if let Some(app) = APP.get().filter(|_| !known) {
                    if let Ok(mut sources) = app.state::<AppState>().image_sources.lock() {
                        sources.insert(copy, original.clone());
                    }
                }
                view_log::show_since(&label, hwnd, Some(original), "open", at);
            }
        });
    }
    #[cfg(not(windows))]
    let _ = (app, window, state);
}

/// The saved file a history image stands for. The renderer names only its own cached copy, and
/// is told the file's name, never its path. Borrows the static app handle: see `APP`.
fn original_of_history_image(file_path: &str) -> Option<PathBuf> {
    let app = APP.get()?;
    let copy = PathBuf::from(file_path);
    if !renderer_path_allowed(app, &copy) {
        return None;
    }
    let state = app.state::<AppState>();
    let known = state.image_sources.lock().ok()?.get(&copy).cloned();
    if let Some(known) = known.filter(|path| path.is_file()) {
        return Some(known);
    }
    let copied = state.repeat_copies.lock().ok()?.get(&copy).copied();
    let found = originals::find_screenshot(&copy, copied, &originals::screenshot_root()?)?;
    state.image_sources.lock().ok()?.insert(copy, found.clone());
    Some(found)
}

/// Async because finding a screenshot compares pixels, which must not hold up the main thread.
#[tauri::command]
async fn original_file_name(file_path: String) -> Option<String> {
    let original = original_of_history_image(&file_path)?;
    Some(original.file_name()?.to_string_lossy().into_owned())
}

/// Open File Explorer on the saved file's folder, with the file selected.
#[tauri::command]
async fn show_original_in_explorer(file_path: String) -> Result<(), String> {
    let original = original_of_history_image(&file_path)
        .ok_or_else(|| "The saved file is gone.".to_string())?;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("explorer.exe")
            .raw_arg(explorer_select_argument(&original))
            .spawn()
            .map_err(|error| format!("Failed to open File Explorer: {error}"))?;
    }
    #[cfg(not(windows))]
    let _ = original;
    Ok(())
}

/// Explorer wants backslashes (screenshot-tool's folder is configured with forward ones) and
/// its own quoting; given anything else it silently opens Documents instead.
fn explorer_select_argument(path: &Path) -> String {
    format!("/select,\"{}\"", path.to_string_lossy().replace('/', "\\"))
}

#[tauri::command]
fn view_log_zoomed(window: WebviewWindow) {
    view_log::zoomed(window.label());
}

/// Write a text clipboard item out to a temp `.txt` file and open it in the system's
/// default text editor (the default handler for `.txt`) in its own new window.
#[tauri::command]
fn open_text_in_editor(text: String) -> Result<(), String> {
    if text.is_empty() {
        return Err("No text to open.".to_string());
    }
    let path = write_text_copy(&text_editor_temp_dir(), &text)
        .map_err(|error| format!("Failed to write temp file: {error}"))?;
    open_path_in_default_app(&path)
}

/// Open a filesystem path with the OS's default handler (for a `.txt` file, that's the
/// user's default text editor), in its own window/process.
#[cfg(windows)]
fn open_path_in_default_app(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let verb: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
    let file: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // ShellExecuteW returns an HINSTANCE-shaped handle; any value <= 32 signals failure.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if (result as isize) <= 32 {
        return Err(format!(
            "Failed to open default editor (code {})",
            result as isize
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
fn open_path_in_default_app(_path: &Path) -> Result<(), String> {
    Err("Opening the default text editor is only supported on Windows.".to_string())
}

/// Grant the webview asset-protocol access to exactly the two directories this app owns.
///
/// The config ships an empty scope; this is the whole allowlist. It replaces a `"**"` scope,
/// which let the webview fetch any file the user could read and so contributed nothing. Naming
/// the directories in Rust rather than as `$APPCACHE`-style patterns in the config keeps the
/// scope and the code that writes into these directories reading from one source.
///
/// The `create_dir_all` calls are load-bearing, not tidiness: `allow_directory` also records
/// the *canonicalized* form of the pattern, and a directory that does not exist canonicalizes
/// to nothing — while every scope check canonicalizes the path it is given. A missing directory
/// here means no pattern to match and every image silently failing to render. `clean_history_cache`
/// has just deleted the cache directory, which is exactly the case in point.
fn allow_asset_directories(app: &AppHandle) {
    for dir in [cache_dir(app), default_images_dir(app)].into_iter().flatten() {
        let _ = fs::create_dir_all(&dir);
        let _ = app.asset_protocol_scope().allow_directory(&dir, true);
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Before the builder: a page can call in while windows are still being created.
    view_log::start("clipboard-manager");

    tauri::Builder::default()
        .manage(AppState::default())
        // Must be registered first. Without it a second launch (a re-clicked shortcut, a
        // startup entry firing while the app is already up) starts a rival process that
        // wipes the running instance's image cache in `setup` below — every preview in the
        // live window goes blank and those items can no longer be copied back — and then
        // sits there as a windowless process, because WebView2 will not hand a second
        // process the same user-data folder. The second launch now hands over and exits
        // before any of that runs.
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            // Do NOT build a window here. This callback runs synchronously inside the
            // WM_COPYDATA window procedure while the launching process is blocked in
            // SendMessageW, and building a webview starts a nested message pump inside it
            // that deadlocks both processes. Surfacing the window that already exists is
            // all that is wanted, and it is moved off this thread so the launcher is
            // released immediately.
            let _ = app;
            thread::spawn(|| {
                on_main_thread(|app| {
                    if let Some(window) = app.get_webview_window("main") {
                        let _ = window.unminimize();
                        let _ = window.show();
                        let _ = window.set_focus();
                    }
                })
            });
        }))
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            // Cloned here, on the main thread, and never dropped.
            let _ = APP.set(app.handle().clone());
            clean_history_cache(app.handle());
            allow_asset_directories(app.handle());
            prune_hidden_history(app.handle());
            start_clipboard_watcher(app.handle().clone());
            if let Some(window) = app.get_webview_window("main") {
                square_window_corners(&window);
                if let Some(folder) = settings_path(app.handle()).ok().as_deref().and_then(Path::parent) {
                    settings_file::sweep_drafts(folder);
                }
                // One-time migration to the two-record model. Before `windowDefault` existed,
                // `window` carried both meanings, so on the first launch after this change it
                // still holds the home the user last stamped — seed from it so that home is
                // not lost. Only ever seeds an ABSENT key: an existing `windowDefault` belongs
                // to the explicit stamp and is never overwritten here.
                //
                // Saving at every launch also means there is a backup from the first one on.
                let settings = update_settings(app.handle(), |stored| {
                    stored.window_default = stored.window_default.or(stored.window);
                })
                .or_else(|_| read_settings(app.handle()))
                .unwrap_or_default();
                let _ = apply_window_min_size(&window, settings.displayers_enabled);
                if settings.hide_window_border {
                    // tauri.conf.json's backgroundColor; the page sends its theme colour.
                    let border = colorref("#111111");
                    if let Ok(mut current) = app.state::<AppState>().window_border.lock() {
                        *current = border;
                    }
                    paint_window_frame(&window, border);
                }
                if settings.remember_window_position {
                    if let Some(bounds) = settings.window {
                        let monitors: Vec<_> = window
                            .available_monitors()
                            .unwrap_or_default()
                            .iter()
                            .map(monitor_physical)
                            .collect();
                        let primary =
                            window.primary_monitor().ok().flatten().as_ref().map(monitor_physical);
                        let (bounds, stand_in) =
                            opening_place(bounds, settings.window_default, &monitors, primary);
                        app.state::<AppState>().stand_in_place.store(stand_in, Ordering::SeqCst);
                        let _ =
                            set_window_bounds(&window, &bounds, settings.expand_borderless_edges);
                    }
                }
                // Record placements from the end of the user's own gesture.
                // `persist_window_state` re-reads the settings on every call, so
                // this is safe to install regardless of the current preference.
                #[cfg(target_os = "windows")]
                {
                    let _ = SHAPE_APP.set(app.handle().clone());
                    drag_watch::install(&window);
                }
            }

            // Floating image windows must not outlive the main window that spawned them.
            register_owner_cascade_close(app.handle(), "main");

            // The window starts hidden (visible: false) and the frontend reveals it once it
            // has rendered. If the frontend never gets that far (e.g. a webview that failed to
            // come up at early boot), show it anyway after a short delay so the user is never
            // left staring at a black frame.
            thread::spawn(|| {
                thread::sleep(Duration::from_secs(5));
                on_main_thread(|app| {
                    if !app.state::<AppState>().window_shown.load(Ordering::SeqCst) {
                        if let Some(window) = app.get_webview_window("main") {
                            let _ = window.show();
                        }
                    }
                });
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            // This applies only to the main app window, not floating image viewers.
            if window.label() != "main" {
                return;
            }
            // Persist geometry from the backend so the final size/position survives even when
            // the window is closed via the OS (alt-f4 / taskbar), where the frontend's async
            // save during unload can be killed before it completes.
            if let tauri::WindowEvent::CloseRequested { .. } = event {
                if let Some(webview) = window.get_webview_window("main") {
                    let _ = persist_window_state(window.app_handle(), &webview);
                }
            }
        })
        .plugin(shared_style::init())
        .invoke_handler(tauri::generate_handler![
            shared_style::shared_style_pick,
            add_default_image,
            adjust_window_borderless_edges,
            clear_history,
            copy_item_to_clipboard,
            drain_clipboard_items,
            get_assigned_image_path,
            list_default_images,
            load_hidden_history,
            load_settings,
            get_image_windows_always_on_top,
            minimize_all_image_windows,
            open_image_window,
            view_log_show,
            view_log_zoomed,
            open_text_in_editor,
            original_file_name,
            show_original_in_explorer,
            paste_default_image,
            remove_default_image,
            save_default_window_state,
            save_image_as_default,
            save_hidden_history,
            save_settings,
            save_window_state,
            set_shown_files,
            take_settings_notice,
            set_displayers_enabled_window_constraint,
            set_window_frame,
            toggle_image_windows_always_on_top,
            window_close,
            window_minimize,
            window_show,
            window_start_drag
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|_app, event| {
            // Backstop against outliving our own window. Nothing here holds a runtime handle
            // past teardown today (both long-lived threads use raw Win32 or non-blocking
            // event emission), but a future one that blocked on the event loop would leave a
            // windowless process pinning its own exe — and the next `tauri build` failing
            // with "os error 5".
            if let tauri::RunEvent::Exit = event {
                view_log::finish();
                std::process::exit(0);
            }
        });
}

#[cfg(test)]
mod repeat_copy_tests {
    use super::{remember_first_copy, AppState};
    use std::path::Path;

    #[test]
    fn a_repeated_picture_keeps_the_time_of_its_first_copy() {
        let state = AppState::default();
        let (first, second) = (Path::new("a.png"), Path::new("b.png"));
        remember_first_copy(&state, "image:1x1:7", first);
        std::thread::sleep(std::time::Duration::from_millis(20));
        remember_first_copy(&state, "image:1x1:7", second);
        remember_first_copy(&state, "image:1x1:8", Path::new("c.png"));
        let repeats = state.repeat_copies.lock().unwrap();
        assert_eq!(repeats.len(), 1);
        assert_eq!(repeats[second], state.first_copied.lock().unwrap()["image:1x1:7"]);
    }
}

#[cfg(test)]
mod cache_tests {
    use super::{copy_contents, files_to_trim, remove_text_copies, write_text_copy};
    use std::{
        collections::HashSet,
        fs,
        path::PathBuf,
        time::{Duration, SystemTime},
    };

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("clipboard-cache-{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn trimming_spares_what_is_on_show_however_old_it_is() {
        let start = SystemTime::UNIX_EPOCH;
        let file = |n: u64| (start + Duration::from_secs(n), PathBuf::from(format!("{n}.png")));
        let in_use = HashSet::from([PathBuf::from("0.png")]);
        let mut gone = files_to_trim((0..10).map(file).collect(), 7, &in_use);
        gone.sort();
        assert_eq!(gone, [PathBuf::from("1.png"), PathBuf::from("2.png")]);
    }

    #[test]
    fn a_cached_copy_is_as_new_as_the_copying() {
        let dir = scratch("date");
        let (photo, copy) = (dir.join("photo.png"), dir.join("copy.png"));
        fs::write(&photo, "pixels").unwrap();
        let taken = SystemTime::now() - Duration::from_secs(300_000_000);
        fs::File::options().write(true).open(&photo).unwrap().set_modified(taken).unwrap();
        copy_contents(&photo, &copy).unwrap();
        assert_eq!(fs::read(&copy).unwrap(), b"pixels");
        assert!(fs::metadata(&copy).unwrap().modified().unwrap().elapsed().unwrap().as_secs() < 60);
        assert!(copy_contents(&dir.join("none.png"), &copy).is_err());
    }

    #[test]
    fn text_edited_in_the_editor_is_neither_written_over_nor_deleted() {
        let dir = scratch("text");
        let (plain, edited) =
            (write_text_copy(&dir, "plain").unwrap(), write_text_copy(&dir, "draft").unwrap());
        fs::write(&edited, "draft, finished").unwrap();
        assert_eq!(write_text_copy(&dir, "draft").unwrap(), edited);
        remove_text_copies(&dir);
        assert!(!plain.exists());
        assert_eq!(fs::read_to_string(&edited).unwrap(), "draft, finished");
        fs::write(&edited, "draft").unwrap();
        remove_text_copies(&dir);
        assert!(!dir.exists(), "nothing left to keep");
    }
}

#[cfg(test)]
mod opening_place_tests {
    use super::{opening_place, FloatRect, WindowState};

    // The desk on 2026-12-30, in physical pixels: 125%, and 100% on the left.
    const PRIMARY: (FloatRect, f64) = (FloatRect { x: 0.0, y: 0.0, w: 3840.0, h: 2160.0 }, 1.25);
    const LEFT: (FloatRect, f64) = (FloatRect { x: -1920.0, y: 509.0, w: 1920.0, h: 1080.0 }, 1.0);
    const RIGHT: (FloatRect, f64) = (FloatRect { x: 3840.0, y: 0.0, w: 1440.0, h: 2560.0 }, 1.25);

    fn at(x: i32, y: i32) -> WindowState {
        WindowState { x, y, width: 473, height: 575 }
    }

    fn place(last: WindowState, home: WindowState, monitors: &[(FloatRect, f64)]) -> (i32, i32, bool) {
        let (found, stand_in) = opening_place(last, Some(home), monitors, Some(PRIMARY));
        (found.x, found.y, stand_in)
    }

    #[test]
    fn a_place_a_monitor_shows_is_used_as_it_is() {
        let all = [PRIMARY, LEFT, RIGHT];
        // Flush left on the left monitor: 7 px of invisible frame hang over its edge.
        assert_eq!(place(at(-1927, 509), at(0, 0), &all), (-1927, 509, false));
        assert_eq!(place(at(3300, 900), at(0, 0), &all), (3300, 900, false));
        assert_eq!(place(at(2900, -7), at(0, 0), &all), (2900, -7, false));
        assert_eq!(place(at(-9000, 0), at(0, 0), &[]), (-9000, 0, false), "monitors unknown");
    }

    #[test]
    fn without_its_monitor_the_window_goes_home_or_to_the_middle() {
        let without_left = [PRIMARY, RIGHT];
        assert_eq!(place(at(-1927, 509), at(200, 100), &without_left), (200, 100, true));
        let (x, y, stand_in) = place(at(-1927, 509), at(-1927, 509), &without_left);
        assert!(stand_in);
        assert_eq!((x, y), ((3072 - 473) / 2 + 1, (1728 - 575) / 2 + 1));
        // Its top is above the screen: visible, but nothing to drag it by.
        assert!(place(at(300, -300), at(200, 100), &without_left).2);
    }
}

#[cfg(test)]
mod placement_tests {
    use super::{place_outside_owner, FloatRect};

    const WORK: FloatRect = FloatRect { x: 0.0, y: 0.0, w: 1536.0, h: 824.0 };

    fn clear_of(owner: &FloatRect, placed: &FloatRect) -> bool {
        // The window's real footprint includes the invisible resize frame.
        let footprint = FloatRect { x: placed.x, y: placed.y, w: placed.w + 16.0, h: placed.h + 10.0 };
        !owner.intersects(&footprint)
    }

    fn inside(work: &FloatRect, placed: &FloatRect) -> bool {
        placed.x >= work.x
            && placed.y >= work.y
            && placed.x + placed.w + 16.0 <= work.right() + 1e-6
            && placed.y + placed.h + 10.0 <= work.bottom() + 1e-6
    }

    #[test]
    fn opens_on_the_roomier_side_unshrunk() {
        let owner = FloatRect { x: 100.0, y: 100.0, w: 500.0, h: 600.0 };
        let (fit, placed) = place_outside_owner(&owner, &WORK, 300.0, 300.0, 600.0, 400.0).unwrap();
        assert_eq!(fit, 1.0);
        assert!(placed.x >= owner.right(), "expected right side, got {placed:?}");
        assert!(clear_of(&owner, &placed) && inside(&WORK, &placed));
    }

    #[test]
    fn owner_on_the_right_opens_left() {
        let owner = FloatRect { x: 900.0, y: 50.0, w: 600.0, h: 700.0 };
        let (fit, placed) = place_outside_owner(&owner, &WORK, 1000.0, 400.0, 500.0, 300.0).unwrap();
        assert_eq!(fit, 1.0);
        assert!(placed.x + placed.w <= owner.x, "expected left side, got {placed:?}");
        assert!(clear_of(&owner, &placed) && inside(&WORK, &placed));
    }

    #[test]
    fn shrinks_to_fit_beside_a_centered_owner() {
        let owner = FloatRect { x: 500.0, y: 100.0, w: 536.0, h: 600.0 };
        let (fit, placed) = place_outside_owner(&owner, &WORK, 700.0, 400.0, 1000.0, 700.0).unwrap();
        assert!(fit < 1.0);
        assert!((placed.w / placed.h - 1000.0 / 700.0).abs() < 1e-9, "aspect kept");
        assert!(clear_of(&owner, &placed) && inside(&WORK, &placed));
    }

    #[test]
    fn maximized_owner_leaves_no_room() {
        assert!(place_outside_owner(&WORK, &WORK, 500.0, 500.0, 400.0, 300.0).is_none());
    }

    #[test]
    fn other_monitor_is_wholly_free() {
        let other = FloatRect { x: -1920.0, y: 0.0, w: 1920.0, h: 1040.0 };
        let owner = FloatRect { x: 0.0, y: 0.0, w: 1536.0, h: 824.0 };
        let (fit, placed) = place_outside_owner(&owner, &other, 500.0, 500.0, 800.0, 600.0).unwrap();
        assert_eq!(fit, 1.0);
        assert!(inside(&other, &placed));
    }
}

#[cfg(test)]
mod opened_size_tests {
    use super::{opened_image_scale, OPENED_IMAGE_SIZE_DEFAULT};

    // A 1080p monitor at 125%: 1536x864 logical; 96 px margin; 72% default fit.
    const MONITOR: (f64, f64) = (1536.0, 864.0);
    const AVAIL: (f64, f64) = (1440.0, 768.0);
    const FIT: (f64, f64) = (1440.0 * 0.72, 768.0 * 0.72);
    const FULL_HD: (f64, f64) = (1920.0, 1080.0);

    #[test]
    fn cap_bounds_a_full_hd_image_to_the_screen_share() {
        let scale = opened_image_scale(OPENED_IMAGE_SIZE_DEFAULT, 45, MONITOR, FIT, AVAIL, FULL_HD);
        assert!(FULL_HD.0 * scale <= MONITOR.0 * 0.45 + 1e-6);
        assert!(FULL_HD.1 * scale <= MONITOR.1 * 0.45 + 1e-6);
        // Height is the binding side for 16:9 on 16:9: exactly 45% of the monitor height.
        assert!((FULL_HD.1 * scale - MONITOR.1 * 0.45).abs() < 1e-6);
    }

    #[test]
    fn cap_of_100_leaves_the_old_sizing_alone() {
        let capped = opened_image_scale(OPENED_IMAGE_SIZE_DEFAULT, 100, MONITOR, FIT, AVAIL, FULL_HD);
        let old = (FIT.0 / FULL_HD.0).min(FIT.1 / FULL_HD.1).min(1.0);
        assert!((capped - old).abs() < 1e-9);
    }

    #[test]
    fn small_images_are_not_upscaled_by_the_cap() {
        let scale = opened_image_scale(OPENED_IMAGE_SIZE_DEFAULT, 45, MONITOR, FIT, AVAIL, (300.0, 200.0));
        assert_eq!(scale, 1.0);
    }

    #[test]
    fn cap_also_applies_to_true_size_mode() {
        let scale = opened_image_scale(100, 30, MONITOR, FIT, AVAIL, FULL_HD);
        assert!(FULL_HD.0 * scale <= MONITOR.0 * 0.30 + 1e-6);
        assert!(FULL_HD.1 * scale <= MONITOR.1 * 0.30 + 1e-6);
    }

    #[test]
    fn out_of_range_cap_is_clamped() {
        let low = opened_image_scale(OPENED_IMAGE_SIZE_DEFAULT, 0, MONITOR, FIT, AVAIL, FULL_HD);
        let min = opened_image_scale(OPENED_IMAGE_SIZE_DEFAULT, 20, MONITOR, FIT, AVAIL, FULL_HD);
        assert_eq!(low, min);
    }
}

#[cfg(test)]
mod explorer_tests {
    #[test]
    fn selects_a_file_with_backslashes_and_quotes() {
        let path = std::path::Path::new("D:/My shots/a, b.png");
        assert_eq!(super::explorer_select_argument(path), r#"/select,"D:\My shots\a, b.png""#);
    }
}

#[cfg(test)]
mod thumbnail_tests {
    use super::thumbnail_dimensions;

    #[test]
    fn short_side_keeps_enough_pixels_to_fill_a_tile() {
        assert_eq!(thumbnail_dimensions(1920, 1080), Some((640, 360)));
        assert_eq!(thumbnail_dimensions(1080, 1920), Some((360, 640)));
    }

    #[test]
    fn small_images_need_no_thumbnail_and_long_ones_are_capped() {
        assert_eq!(thumbnail_dimensions(800, 300), None);
        assert_eq!(thumbnail_dimensions(1200, 24_000), Some((120, 2400)));
    }
}
