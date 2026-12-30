# Clipboard Manager Tauri

A compact dark Tauri clipboard manager for Windows-focused desktop workflows. It keeps recent text and image clipboard items visible in a grid, provides large visual displayers for inspecting copied content, and includes persistent "attention anchors" for lightweight work direction when there is no immediate task.

## What It Does

- Watches the system clipboard for copied text, bitmap images, and image files.
- Keeps the 30 newest clipboard items in a dense, edge-to-edge grid of 1-5 columns. Six rows show at a time, filled column by column from the newest; scroll, or use the arrow keys, Page Up/Down and Home/End, for the rest.
- Shows an item's age while the pointer is on it, and its size, age, source app and saved file in the right-click menu. Clicking the file shows it in File Explorer.
- Opens image items in floating always-on-top viewer windows.
- Provides one or two large displayers for the selected clipboard item, a default image, or a sticky item.
- Supports zooming, panning, checker backgrounds, default image pools, and pasted default images.
- Includes a toggleable attention-anchor column that reserves one clipboard column and shows up to six configurable work anchors.
- Lets each attention anchor use a title, emoji, image, abstract generated shape pattern, or any combination.
- Persists settings, window state, image pool selections, anchor configuration, and generated anchor patterns across sessions.
- Supports mirrored UI layout and optional startup top-bar hiding for compact desktop placement.
- Opens at its default position, or in the middle of the primary monitor, when the monitor it was last on is gone.

## Settings Files

In `%APPDATA%\app.clipboard-manager-tauri`:

- `settings.json` - the settings.
- `settings.backup.json` - the same, written after every save. A damaged or missing `settings.json` is restored from it at once, and the app says so. A single unusable value is put back on its own.
- `settings.damaged.json` - the last file that could not be used, as it was found.

To start over with the defaults, close the app and delete both `settings.json` and `settings.backup.json`.

## Attention Anchors

Attention anchors are meant as low-friction cognitive scaffolding: persistent small prompts such as "review one rough edge" or "ship a tiny fix" that remain visible beside clipboard history. They can be enabled or disabled from Settings.

When enabled, the anchor column takes the place of one clipboard column. The items it displaces stay reachable by scrolling.

Each anchor can be configured with:

- active/inactive state
- emoji
- title
- image selected from disk
- image pasted from the clipboard
- generated abstract shape pattern

## Development

Requirements:

- Node.js and npm
- Rust toolchain
- Tauri v2 prerequisites for your platform

Install dependencies:

```powershell
npm install
```

Run checks:

```powershell
npm run check
cd src-tauri
cargo check
```

Run the app in development:

```powershell
npm run dev
```

Build installers:

```powershell
npm run build
```

## Project Structure

- `src/` - frontend HTML, CSS, and JavaScript.
- `src/api.js` - small Tauri bridge wrapper.
- `src/renderer.js` - main clipboard manager UI and state logic.
- `src/image-view.js` - floating image viewer UI logic.
- `src-tauri/src/lib.rs` - Tauri backend, clipboard watcher, image cache, and window behavior.
- `src-tauri/src/settings_file.rs` - reading, writing and repairing the settings files.
- `src-tauri/capabilities/` - Tauri permissions.
- `src-tauri/icons/` - application icons.

## Repository Notes

Generated folders and build outputs are intentionally ignored:

- `node_modules/`
- `src-tauri/target/`
- `src-tauri/gen/`
- packaged installers and release executables

The repository includes lockfiles so other agents and humans can reproduce dependency resolution.
