// settings.json, read and written so that a damaged file never costs the user their settings.
//
// Until 2026-12-30 a file that did not parse (a write cut short, a hand edit with a stray comma,
// even a byte-order mark) was read as the defaults, and the next save of anything at all wrote
// those over every anchor, both window positions and the rest. Now there are three files:
//
//   settings.json          the settings
//   settings.backup.json   the same again, written after every save
//   settings.damaged.json  a file that could not be used, as it was found
//
// A file that cannot be READ right now is not damaged: that is an error, and nothing is written.

use super::{normalize_settings, Settings};
use serde_json::{Map, Value};
use std::{
    fs::{self, File},
    io::{self, ErrorKind, Write},
    path::Path,
    sync::Mutex,
    thread,
    time::Duration,
};

const BACKUP_FILE: &str = "settings.backup.json";
const DAMAGED_FILE: &str = "settings.damaged.json";

/// A virus scanner or an indexer can hold a file for a moment.
const TRIES: usize = 6;
const TRY_AGAIN_AFTER: Duration = Duration::from_millis(30);

/// Held across every read-change-write, each of which writes the whole file.
static IO: Mutex<()> = Mutex::new(());

pub struct Loaded {
    pub settings: Settings,
    /// What to tell the user, when the file had to be repaired.
    pub notice: Option<String>,
}

pub fn load(path: &Path) -> Result<Loaded, String> {
    let _io = IO.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    load_or_repair(path)
}

/// Change the settings on disk. Whatever `change` leaves alone stays as it is there.
pub fn update(path: &Path, change: impl FnOnce(&mut Settings)) -> Result<Loaded, String> {
    let _io = IO.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let Loaded { mut settings, notice } = load_or_repair(path)?;
    change(&mut settings);
    let settings = normalize_settings(settings);
    store(path, &settings)?;
    Ok(Loaded { settings, notice })
}

/// Drafts left by a save that was killed halfway. Only at startup: one instance, no save running.
pub fn sweep_drafts(folder: &Path) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("settings") && name.ends_with(".tmp") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

enum Parsed {
    Whole(Settings),
    /// JSON, but some value in it is not what it should be.
    Partly(Map<String, Value>),
    Nothing,
}

fn parse(bytes: &[u8]) -> Parsed {
    // Notepad and PowerShell can put a mark in front that JSON does not allow.
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let Ok(Value::Object(values)) = serde_json::from_slice(bytes) else {
        return Parsed::Nothing;
    };
    match serde_json::from_value(Value::Object(values.clone())) {
        Ok(settings) => Parsed::Whole(settings),
        Err(_) => Parsed::Partly(values),
    }
}

/// `base` with every one of `values` that makes sense laid over it.
fn overlay(base: &Settings, values: Map<String, Value>) -> Settings {
    let Ok(Value::Object(mut all)) = serde_json::to_value(base) else {
        return base.clone();
    };
    for (key, value) in values {
        let before = all.insert(key.clone(), value);
        if serde_json::from_value::<Settings>(Value::Object(all.clone())).is_err() {
            match before {
                Some(before) => all.insert(key, before),
                None => all.remove(&key),
            };
        }
    }
    serde_json::from_value(Value::Object(all)).unwrap_or_else(|_| base.clone())
}

fn load_or_repair(path: &Path) -> Result<Loaded, String> {
    let found = match patiently(|| fs::read(path)) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(format!("settings.json cannot be read ({error})")),
    };
    let backup = || {
        let bytes = fs::read(path.with_file_name(BACKUP_FILE)).ok()?;
        match parse(&bytes) {
            Parsed::Whole(settings) => Some(settings),
            _ => None,
        }
    };

    let (settings, notice) = match found.as_deref().map(parse) {
        Some(Parsed::Whole(settings)) => {
            return Ok(Loaded { settings: normalize_settings(settings), notice: None });
        }
        Some(Parsed::Partly(values)) => (
            overlay(&backup().unwrap_or_default(), values),
            "A setting in settings.json was unusable and has been put back. The rest is unchanged.",
        ),
        Some(Parsed::Nothing) => match backup() {
            Some(settings) => (
                settings,
                "The settings file was damaged. Your settings were restored from the backup.",
            ),
            None => (
                Settings::default(),
                "The settings file was damaged and there was no backup, so the defaults are in use. \
                 The old file is kept as settings.damaged.json.",
            ),
        },
        None => match backup() {
            Some(settings) => (
                settings,
                "The settings file was missing. Your settings were restored from the backup.",
            ),
            // The first launch.
            None => return Ok(Loaded { settings: Settings::default(), notice: None }),
        },
    };

    if let Some(bytes) = found {
        // Not kept, then not written over either.
        write_whole(&path.with_file_name(DAMAGED_FILE), &bytes)
            .map_err(|error| format!("The damaged settings.json cannot be kept ({error})"))?;
    }
    let settings = normalize_settings(settings);
    // Should this fail, the next load finds the same file and comes to the same result.
    let _ = store(path, &settings);
    Ok(Loaded { settings, notice: Some(notice.to_string()) })
}

fn store(path: &Path, settings: &Settings) -> Result<(), String> {
    let text = serde_json::to_string_pretty(settings).map_err(|error| error.to_string())?;
    write_whole(path, text.as_bytes()).map_err(|error| error.to_string())?;
    // The settings themselves are saved by now, so a backup that fails is not an error.
    let _ = write_whole(&path.with_file_name(BACKUP_FILE), text.as_bytes());
    Ok(())
}

/// Whole or not at all: written beside the file, then moved over it. Flushed first, or a power cut
/// can leave the moved file full of zeros.
pub fn write_whole(path: &Path, contents: &[u8]) -> io::Result<()> {
    if fs::read(path).is_ok_and(|now| now == contents) {
        return Ok(());
    }
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let draft = path.with_extension(format!("{}.tmp", std::process::id()));
    let written = File::create(&draft)
        .and_then(|mut file| file.write_all(contents).and_then(|()| file.sync_all()))
        .and_then(|()| patiently(|| fs::rename(&draft, path)));
    if written.is_err() {
        let _ = fs::remove_file(&draft);
    }
    written
}

fn patiently<T>(attempt: impl Fn() -> io::Result<T>) -> io::Result<T> {
    let mut tries = 1;
    loop {
        match attempt() {
            Err(error) if error.kind() != ErrorKind::NotFound && tries < TRIES => {
                tries += 1;
                thread::sleep(TRY_AGAIN_AFTER);
            }
            done => return done,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WindowState;
    use std::path::PathBuf;

    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("clipboard-settings-{name}"));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder.join("settings.json")
    }

    fn mine() -> Settings {
        let mut settings = Settings::default();
        settings.history_columns = 2;
        settings.attention_anchors[0].title = "Mine".into();
        settings.window_default = Some(WindowState { x: -1927, y: 509, width: 473, height: 575 });
        settings
    }

    fn is_mine(settings: &Settings) -> bool {
        settings.history_columns == 2
            && settings.attention_anchors[0].title == "Mine"
            && settings.window_default.is_some_and(|home| home.x == -1927)
    }

    fn text_of(settings: &Settings) -> String {
        serde_json::to_string_pretty(settings).unwrap()
    }

    #[test]
    fn a_damaged_file_comes_back_from_the_backup_and_is_kept() {
        let whole = text_of(&mine());
        let cut = &whole.as_bytes()[..whole.len() / 2];
        let zeros = vec![0; whole.len()];
        let not_text = [b"\xff\xfe{".as_slice(), whole.as_bytes()].concat();
        for (name, damaged) in [("cut", cut), ("zeros", &zeros), ("bytes", &not_text), ("empty", b"")] {
            let path = scratch(name);
            update(&path, |settings| *settings = mine()).unwrap();
            fs::write(&path, damaged).unwrap();
            // The save that used to write the defaults over everything.
            let after = update(&path, |settings| settings.mirror_ui = true).unwrap();
            assert!(is_mine(&after.settings) && after.settings.mirror_ui, "{name}");
            assert!(after.notice.unwrap().contains("restored"), "{name}");
            assert_eq!(fs::read(path.with_file_name(DAMAGED_FILE)).unwrap(), damaged, "{name}");
            let again = load(&path).unwrap();
            assert!(is_mine(&again.settings) && again.notice.is_none(), "{name}: repaired on disk");
        }
    }

    #[test]
    fn without_a_backup_the_damaged_file_is_still_kept_and_the_user_told() {
        let path = scratch("no-backup");
        fs::write(&path, "{ \"historyColumns\": 2, ").unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.settings.history_columns, Settings::default().history_columns);
        assert!(loaded.notice.unwrap().contains("settings.damaged.json"));
        let kept = fs::read_to_string(path.with_file_name(DAMAGED_FILE)).unwrap();
        assert_eq!(kept, "{ \"historyColumns\": 2, ");
    }

    #[test]
    fn a_byte_order_mark_or_a_missing_key_is_not_damage() {
        let path = scratch("mark");
        fs::write(&path, format!("\u{feff}{}", text_of(&mine()))).unwrap();
        let loaded = load(&path).unwrap();
        assert!(is_mine(&loaded.settings) && loaded.notice.is_none());

        let mut values = serde_json::to_value(mine()).unwrap();
        for key in ["dualDisplayers", "maxHistory", "displayers", "mirrorUi"] {
            values.as_object_mut().unwrap().remove(key);
        }
        fs::write(&path, values.to_string()).unwrap();
        let loaded = load(&path).unwrap();
        assert!(is_mine(&loaded.settings) && loaded.notice.is_none());
        assert_eq!(loaded.settings.displayers.len(), 2);
    }

    #[test]
    fn one_unusable_value_costs_that_value_only() {
        for backup in [false, true] {
            let path = scratch("one-value");
            if backup {
                update(&path, |settings| *settings = mine()).unwrap();
            }
            let mut edited = serde_json::to_value(mine()).unwrap();
            edited["historyColumns"] = "two".into();
            edited["mirrorUi"] = true.into();
            fs::write(&path, edited.to_string()).unwrap();
            let loaded = load(&path).unwrap();
            assert_eq!(loaded.settings.attention_anchors[0].title, "Mine");
            assert!(loaded.settings.mirror_ui, "the good half of the edit counts");
            assert_eq!(loaded.settings.history_columns, if backup { 2 } else { 3 });
            assert!(loaded.notice.is_some());
        }
    }

    #[test]
    fn a_missing_file_comes_back_too_but_a_first_launch_is_quiet() {
        let path = scratch("missing");
        assert!(load(&path).unwrap().notice.is_none());
        assert!(!path.exists(), "reading writes nothing");
        update(&path, |settings| *settings = mine()).unwrap();
        fs::remove_file(&path).unwrap();
        let loaded = load(&path).unwrap();
        assert!(is_mine(&loaded.settings) && loaded.notice.is_some() && path.exists());
    }

    #[cfg(windows)]
    #[test]
    fn a_file_another_program_holds_is_an_error_and_stays_as_it_is() {
        use std::os::windows::fs::OpenOptionsExt;
        let path = scratch("held");
        update(&path, |settings| *settings = mine()).unwrap();
        let before = fs::read(&path).unwrap();
        let held = File::options().read(true).share_mode(0).open(&path).unwrap();
        assert!(load(&path).is_err());
        assert!(update(&path, |settings| settings.history_columns = 5).is_err());
        drop(held);
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(!path.with_file_name(DAMAGED_FILE).exists());

        // Let go in time, and it is as if nothing happened.
        let held = File::options().read(true).share_mode(0).open(&path).unwrap();
        let other = thread::spawn(move || {
            thread::sleep(TRY_AGAIN_AFTER * 2);
            drop(held);
        });
        assert!(is_mine(&load(&path).unwrap().settings));
        other.join().unwrap();
    }

    #[test]
    fn a_save_leaves_no_draft_and_a_killed_one_is_swept() {
        let path = scratch("drafts");
        update(&path, |settings| *settings = mine()).unwrap();
        let folder = path.parent().unwrap();
        fs::write(folder.join("settings.4242.tmp"), "half").unwrap();
        sweep_drafts(folder);
        let mut names: Vec<_> =
            fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, [BACKUP_FILE, "settings.json"]);
    }
}
