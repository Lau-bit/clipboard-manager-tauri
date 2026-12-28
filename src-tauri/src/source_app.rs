// Which app did the clipboard's content come from?
//
// Windows knows the window that owns the clipboard, and that is the answer when there is one.
// Some programs copy without naming a window: screenshot-tool is one, and most pictures here come
// from it. It captures the window under the POINTER, whatever has focus, so an unowned picture
// is looked up there (`shot_of`), and only unowned text goes by the app in front. Only the app's
// name is kept, not the window title.

/// Left, top, right, bottom in screen pixels.
type Edges = [i32; 4];

/// What has to be read the moment the clipboard changes, before the (slow) read of a picture.
pub struct Moment {
    #[cfg(windows)]
    owner: Option<String>,
    #[cfg(windows)]
    pointer: (i32, i32),
}

#[cfg(not(windows))]
impl Moment {
    pub fn now() -> Self {
        Self {}
    }
    pub fn source(self, _picture: Option<(usize, usize)>) -> Option<String> {
        None
    }
    pub fn owner_only(self) -> Option<String> {
        None
    }
}

#[cfg(windows)]
impl Moment {
    pub fn now() -> Self {
        Self { owner: win::owner(), pointer: win::pointer() }
    }

    /// `picture`: its size, when the clipboard held one.
    pub fn source(self, picture: Option<(usize, usize)>) -> Option<String> {
        self.owner.or_else(|| match picture {
            Some(size) => win::shot(self.pointer, size),
            None => win::front_app(),
        })
    }

    /// For what was on the clipboard already at launch: nothing on screen now says where from.
    pub fn owner_only(self) -> Option<String> {
        self.owner
    }
}

/// The app in a screenshot of `size`, given the windows on screen from the top down. `name` is
/// `None` for a window that cannot be the one captured, such as the screenshot tool's own.
fn shot_of(
    windows: &[Edges],
    (x, y): (i32, i32),
    size: (usize, usize),
    name: impl Fn(usize) -> Option<String>,
) -> Option<String> {
    let fits = |[left, top, right, bottom]: Edges| {
        (right - left) as usize == size.0 && (bottom - top) as usize == size.1
    };
    let under = windows
        .iter()
        .enumerate()
        .filter(|(_, [left, top, right, bottom])| x >= *left && x < *right && y >= *top && y < *bottom)
        .find_map(|(index, edges)| Some((*edges, name(index)?)));
    if let Some((edges, app)) = &under {
        if fits(*edges) {
            return Some(app.clone());
        }
    }
    // The pointer may have moved on since the click. A shot of a whole window has that window's
    // size, so if only one app has such a window, that is the one.
    let mut same_size =
        windows.iter().enumerate().filter(|(_, edges)| fits(**edges)).filter_map(|(index, _)| name(index));
    if let Some(app) = same_size.next() {
        if same_size.all(|other| other == app) {
            return Some(app);
        }
    }
    under.map(|(_, app)| app)
}

#[cfg(windows)]
mod win {
    use std::path::{Path, PathBuf};
    use super::Edges;
    use windows_sys::Win32::Foundation::{CloseHandle, HWND, POINT, RECT};
    use windows_sys::Win32::Graphics::Dwm::{
        DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
    };
    use windows_sys::Win32::System::DataExchange::GetClipboardOwner;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetCursorPos, GetForegroundWindow, GetTopWindow, GetWindow,
        GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
        IsWindowVisible, GWL_EXSTYLE, GW_HWNDNEXT, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    };

    pub fn owner() -> Option<String> {
        let owner = unsafe { GetClipboardOwner() };
        if is_ours(owner) { None } else { app_name(owner) }
    }

    pub fn pointer() -> (i32, i32) {
        let mut point = POINT { x: 0, y: 0 };
        unsafe { GetCursorPos(&mut point) };
        (point.x, point.y)
    }

    pub fn shot(pointer: (i32, i32), size: (usize, usize)) -> Option<String> {
        let (handles, edges): (Vec<HWND>, Vec<Edges>) = windows_on_screen().into_iter().unzip();
        super::shot_of(&edges, pointer, size, |index| captured_name(handles[index]))
    }

    /// Top-level windows a click could land on, topmost first: the same rules as screenshot-tool's
    /// own `window_from_point_skip_many`.
    fn windows_on_screen() -> Vec<(HWND, Edges)> {
        let mut found = Vec::new();
        let mut hwnd = unsafe { GetTopWindow(std::ptr::null_mut()) };
        // Bounded because the order can change while it is being walked.
        for _ in 0..5000 {
            if hwnd.is_null() {
                break;
            }
            let click_through = extended_style(hwnd) & WS_EX_TRANSPARENT != 0;
            let shown = unsafe { IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 };
            if shown && !click_through && !is_cloaked(hwnd) && !is_desktop(hwnd) {
                if let Some(edges) = visible_edges(hwnd) {
                    found.push((hwnd, edges));
                }
            }
            hwnd = unsafe { GetWindow(hwnd, GW_HWNDNEXT) };
        }
        found
    }

    /// A script's window is known by its title, except one kept on top: that is screenshot-tool's
    /// toolbar or overlay, and the captured window is behind it.
    fn captured_name(hwnd: HWND) -> Option<String> {
        app_name(hwnd).or_else(|| {
            if extended_style(hwnd) & WS_EX_TOPMOST != 0 { None } else { window_title(hwnd) }
        })
    }

    fn extended_style(hwnd: HWND) -> u32 {
        unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 }
    }

    /// Without the invisible resize border and shadow, which a capture leaves out too.
    fn visible_edges(hwnd: HWND) -> Option<Edges> {
        let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        let size = std::mem::size_of::<RECT>() as u32;
        let attribute = DWMWA_EXTENDED_FRAME_BOUNDS as u32;
        let result =
            unsafe { DwmGetWindowAttribute(hwnd, attribute, (&mut rect as *mut RECT).cast(), size) };
        (result == 0).then_some([rect.left, rect.top, rect.right, rect.bottom])
    }

    /// On another virtual desktop, or a suspended store app: "visible" but not on screen.
    fn is_cloaked(hwnd: HWND) -> bool {
        let mut cloaked = 0u32;
        let result = unsafe {
            DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED as u32, (&mut cloaked as *mut u32).cast(), 4)
        };
        result == 0 && cloaked != 0
    }

    fn is_desktop(hwnd: HWND) -> bool {
        let mut buffer = [0u16; 64];
        let length = unsafe { GetClassNameW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
        let class = String::from_utf16_lossy(&buffer[..length.max(0) as usize]);
        class == "Progman" || class == "WorkerW"
    }

    fn is_ours(hwnd: HWND) -> bool {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        pid == std::process::id()
    }

    /// The app in front, looking past this app and past a script's own window.
    pub fn front_app() -> Option<String> {
        let mut hwnd = unsafe { GetForegroundWindow() };
        for _ in 0..200 {
            if hwnd.is_null() {
                return None;
            }
            let shown = unsafe {
                IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 && GetWindowTextLengthW(hwnd) > 0
            };
            if shown && !is_ours(hwnd) {
                if let Some(name) = app_name(hwnd) {
                    return Some(name);
                }
            }
            hwnd = unsafe { GetWindow(hwnd, GW_HWNDNEXT) };
        }
        None
    }

    fn app_name(hwnd: HWND) -> Option<String> {
        if hwnd.is_null() {
            return None;
        }
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid == 0 {
            return None;
        }
        let exe = process_path(pid)?;
        let stem = exe.file_stem()?.to_string_lossy().into_owned();
        match stem.to_ascii_lowercase().as_str() {
            // A script host's name says nothing about the script.
            "python" | "pythonw" => None,
            // Store apps all run inside this one; their window title is the app's name.
            "applicationframehost" => window_title(hwnd),
            _ => file_description(&exe).or(Some(stem)),
        }
    }

    fn window_title(hwnd: HWND) -> Option<String> {
        let mut buffer = [0u16; 256];
        let length = unsafe { GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
        let title = String::from_utf16_lossy(&buffer[..length.max(0) as usize]);
        (!title.trim().is_empty()).then_some(title)
    }

    fn process_path(pid: u32) -> Option<PathBuf> {
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return None;
        }
        let mut buffer = [0u16; 1024];
        let mut length = buffer.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut length) };
        unsafe { CloseHandle(process) };
        (ok != 0).then(|| PathBuf::from(String::from_utf16_lossy(&buffer[..length as usize])))
    }

    /// The name Task Manager shows, such as "Google Chrome" for chrome.exe.
    pub fn file_description(exe: &Path) -> Option<String> {
        let path = wide(&exe.to_string_lossy());
        unsafe {
            let size = GetFileVersionInfoSizeW(path.as_ptr(), std::ptr::null_mut());
            if size == 0 {
                return None;
            }
            let mut data = vec![0u8; size as usize];
            if GetFileVersionInfoW(path.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
                return None;
            }
            let query = |key: &str| {
                let mut value = std::ptr::null_mut();
                let mut length = 0u32;
                let found =
                    VerQueryValueW(data.as_ptr().cast(), wide(key).as_ptr(), &mut value, &mut length);
                (found != 0 && !value.is_null() && length > 0)
                    .then_some((value.cast::<u16>().cast_const(), length as usize))
            };
            // Language and code page of the first translation; the length here is in bytes.
            let (translation, bytes) = query("\\VarFileInfo\\Translation")?;
            if bytes < 4 {
                return None;
            }
            let (language, page) =
                (translation.read_unaligned(), translation.add(1).read_unaligned());
            let (text, length) =
                query(&format!("\\StringFileInfo\\{language:04x}{page:04x}\\FileDescription"))?;
            let text: Vec<u16> = (0..length).map(|i| text.add(i).read_unaligned()).collect();
            let text = String::from_utf16_lossy(&text);
            let text = text.trim_matches(|c: char| c == '\0' || c.is_whitespace());
            (!text.is_empty()).then(|| text.to_string())
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::{shot_of, win::file_description};
    use std::path::Path;

    #[test]
    fn reads_an_apps_own_name_and_survives_files_without_one() {
        assert!(file_description(Path::new(r"C:\Windows\explorer.exe")).is_some());
        assert_eq!(file_description(Path::new(r"C:\Windows\win.ini")), None);
        assert_eq!(file_description(Path::new(r"C:\no\such.exe")), None);
    }

    // Topmost first: the tool's toolbar (no name), a browser over an editor, a widget elsewhere.
    const WINDOWS: [[i32; 4]; 4] =
        [[90, 90, 120, 120], [0, 0, 800, 600], [0, 0, 1920, 1080], [-500, 0, -100, 300]];

    fn shot(pointer: (i32, i32), size: (usize, usize)) -> Option<String> {
        let names = [None, Some("Browser"), Some("Editor"), Some("Widget")];
        shot_of(&WINDOWS, pointer, size, |index| names[index].map(String::from))
    }

    #[test]
    fn a_shot_belongs_to_the_window_under_the_pointer() {
        assert_eq!(shot((100, 100), (800, 600)).as_deref(), Some("Browser"));
        assert_eq!(shot((100, 100), (250, 90)).as_deref(), Some("Browser"), "a dragged area");
        assert_eq!(shot((1000, 700), (250, 90)).as_deref(), Some("Editor"));
        assert_eq!(shot((-900, 5), (250, 90)), None, "bare desktop");
    }

    #[test]
    fn a_whole_window_is_recognised_by_size_after_the_pointer_moved_on() {
        assert_eq!(shot((100, 100), (400, 300)).as_deref(), Some("Widget"));
        assert_eq!(shot((-300, 100), (800, 600)).as_deref(), Some("Browser"));
    }
}
