# Agent Notes

This is a small Tauri v2 app with a static frontend. Prefer scoped changes and avoid committing generated artifacts.

## Useful Commands

```powershell
npm run check
cd src-tauri
cargo check
npm run build
```

## Important Files

- `src/renderer.js` owns the main clipboard manager UI, settings interactions, attention anchors, and clipboard history rendering.
- `src/styles.css` owns all visual layout, including mirrored mode and anchor/history column placement.
- `src/api.js` is the frontend command bridge to Tauri.
- `src-tauri/src/lib.rs` owns the clipboard watcher, image cache/default-image persistence, window state, and image viewer windows.
- `src-tauri/src/settings_file.rs` owns `settings.json`, its backup and its repair. Change settings only through `update_settings`; never write the file from a default.
- `src-tauri/src/view_log.rs` records how long an enlarged image is visible (`%USERPROFILE%\media-views`). Copied unchanged from `image-viewer-tauri`; set `MEDIA_VIEW_LOG_DIR` in tests.
- `src-tauri/src/source_app.rs` names the app a clipboard item came from.
- `src-tauri/src/originals.rs` finds the saved screenshot a clipboard image is a copy of.

## Hygiene

- Do not commit `node_modules/`, `src-tauri/target/`, `src-tauri/gen/`, installers, or release executables.
- Keep user-specific paths, local app data, cache files, and generated bundles out of commits.
- Run `npm run check` and `cargo check` after behavior changes.
