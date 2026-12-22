// Which saved file is a clipboard image a copy of?
//
// The clipboard hands over pixels, and the cache file made from them is deleted at the next
// launch, so the viewing log cannot point at it. Files copied in Explorer bring their own
// path (kept in AppState::image_sources). A screenshot does not: screenshot-tool saves a PNG
// and puts the same pixels on the clipboard, with nothing to connect the two. This finds that
// PNG again, by time first and then by exact pixels.
//
// Measured 2026-12-22 on the live cache: 45 of 49 clipboard images were a screenshot saved
// within 20 s, all 45 pixel for pixel. Run only when an image is enlarged, never on capture.

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

/// A screenshot is copied right after its save is queued; compressing can finish later.
const WINDOW: Duration = Duration::from_secs(20);

/// screenshot-tool's save folder, from its own config.
pub fn screenshot_root() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE")?;
    let text = fs::read_to_string(Path::new(&home).join(".screenshot-tool/config.json")).ok()?;
    let config: serde_json::Value =
        serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    Some(PathBuf::from(config["save_folder"].as_str()?))
}

/// The screenshot under `root` (or one folder down, one per month) that `clip` is a copy of.
/// `copied` is when the picture was first copied, if that was before `clip` was written.
pub fn find_screenshot(clip: &Path, copied: Option<SystemTime>, root: &Path) -> Option<PathBuf> {
    let copied = match copied {
        Some(time) => time,
        None => fs::metadata(clip).ok()?.modified().ok()?,
    };
    let mut candidates = nearby(root, copied);
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by_key(|(distance, _)| *distance);
    let size = image::image_dimensions(clip).ok()?;
    let mut pixels = None;
    candidates
        .into_iter()
        .map(|(_, path)| path)
        .filter(|path| image::image_dimensions(path).ok() == Some(size))
        .find(|path| {
            if pixels.is_none() {
                pixels = image::open(clip).ok().map(|image| image.to_rgb8());
            }
            let saved = image::open(path).ok().map(|image| image.to_rgb8());
            saved.is_some() && saved == pixels
        })
}

fn distance(a: SystemTime, b: SystemTime) -> Duration {
    a.duration_since(b)
        .unwrap_or_else(|error| error.duration())
}

fn nearby(root: &Path, copied: SystemTime) -> Vec<(Duration, PathBuf)> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    let mut depth = 0;
    while let Some(folder) = folders.pop() {
        let top = depth == 0;
        depth += 1;
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            let Ok(modified) = meta.modified() else { continue };
            if meta.is_dir() {
                // Adding a file touches its folder, so one untouched since well before the
                // copy cannot hold the screenshot. Skips the thousands of older ones.
                if top && modified + WINDOW >= copied {
                    folders.push(entry.path());
                }
                continue;
            }
            let path = entry.path();
            let png = path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("png"));
            let distance = distance(modified, copied);
            if png && distance <= WINDOW {
                found.push((distance, path));
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage, Rgba, RgbaImage};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("clipboard-originals-{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("Screenshots 12-2026")).unwrap();
        dir
    }

    fn shot(path: &Path, shade: u8) {
        RgbImage::from_pixel(40, 30, Rgb([shade, 20, 30])).save(path).unwrap();
    }

    fn clip(dir: &Path, shade: u8) -> PathBuf {
        let path = dir.join("clip-1-1.png");
        RgbaImage::from_pixel(40, 30, Rgba([shade, 20, 30, 255])).save(&path).unwrap();
        path
    }

    #[test]
    fn finds_the_screenshot_with_the_same_pixels_among_neighbours() {
        let (root, cache) = (scratch("match"), scratch("match-cache"));
        let month = root.join("Screenshots 12-2026");
        shot(&month.join("a.png"), 10);
        shot(&month.join("b.png"), 11);
        shot(&root.join("c.png"), 12);
        assert_eq!(find_screenshot(&clip(&cache, 11), None, &root), Some(month.join("b.png")));
        assert_eq!(find_screenshot(&clip(&cache, 12), None, &root), Some(root.join("c.png")));
        assert_eq!(find_screenshot(&clip(&cache, 13), None, &root), None, "never saved");
    }

    #[test]
    fn an_older_file_with_the_same_pixels_is_not_the_original() {
        let (root, cache) = (scratch("old"), scratch("old-cache"));
        let path = root.join("Screenshots 12-2026").join("a.png");
        shot(&path, 10);
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(600)).unwrap();
        drop(file);
        assert_eq!(find_screenshot(&clip(&cache, 10), None, &root), None);
        // Unless this copy is a repeat of one made back then.
        let first = SystemTime::now() - Duration::from_secs(601);
        assert_eq!(find_screenshot(&clip(&cache, 10), Some(first), &root), Some(path));
    }

    /// `cargo test --release live_cache -- --ignored --nocapture`: against the real cache.
    #[test]
    #[ignore]
    fn live_cache() {
        let cache = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap())
            .join("app.clipboard-manager-tauri/clipboard-history");
        let root = screenshot_root().unwrap();
        let (mut total, mut matched, mut slowest) = (0, 0, Duration::ZERO);
        for entry in fs::read_dir(cache).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.contains("thumb") || !name.ends_with(".png") {
                continue;
            }
            let started = std::time::Instant::now();
            total += 1;
            matched += usize::from(find_screenshot(&entry.path(), None, &root).is_some());
            slowest = slowest.max(started.elapsed());
        }
        println!("{matched} of {total} matched, slowest {slowest:?}");
    }
}
