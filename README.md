# Tern

<div align="center">

[![CI](https://github.com/muxover/tern/actions/workflows/ci.yml/badge.svg)](https://github.com/muxover/tern/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Release](https://img.shields.io/github/v/release/muxover/tern)](https://github.com/muxover/tern/releases/latest)

**An unofficial, ad-free Windows client for TeraBox.**

</div>

---

Tern is a small Windows app for your TeraBox storage. You sign in on TeraBox's own page, then browse, upload and download in a plain window with no ads. It runs only while its window is open or a transfer is finishing.

---

## Features

- Browse folders with sorting, a filter for the open folder, and search across all your files.
- Upload files and whole folders, or drop them on the window.
- Files already on TeraBox with the same name and size are skipped.
- Download files and folders without ever overwriting a different file on your PC.
- A download whose name is already taken is saved as `name (1).ext`.
- Pause, resume, cancel and retry transfers.
- A paused download continues inside the file it stopped in.
- Transfers survive closing Tern, a crash or a restart, and continue the next time it opens.
- Big downloads come over several connections at once.
- Quick Look for images, PDFs and video with Space or a double-click, and thumbnails in the list.
- When a different file has an upload's name, Tern asks: Replace, Keep Both or Skip.
- Replace moves the old file to Trash only after the new one has arrived.
- Close the window during a transfer and it finishes in the tray, then Tern closes itself.
- A notification says when a long transfer ends.
- Upload speed limit, so a big upload leaves room for browsing and calls on a slow line.
- New Folder, Rename, Move To, Copy To, and Cut, Copy and Paste between folders.
- Trash: deleted items stay restorable for 10 days, with Restore, Delete Forever and Empty Trash.
- Connection Check that tests each step of talking to TeraBox and copies a report.
- Keyboard shortcuts for files: Space quick look, F2 rename, Delete, Ctrl+X/C/V, Ctrl+A.
- Keyboard shortcuts for folders: F5, Alt+arrows, Ctrl+Shift+N.
- Settings for downloads, files at once, upload speed, closing, notifications and theme.
- Updates from inside the app, checked against a signing key before they are installed.
- Follows the Windows accent color, with Mica on Windows 11.
- Layouts adapt down to a 720 by 480 window.

---

## Installation

Download `Tern_0.2.0_x64-setup.exe` from the [latest release](https://github.com/muxover/tern/releases/latest) and run it. It installs for your user only, so it needs no administrator rights.

The installer is not code-signed yet, so Windows SmartScreen may show "Windows protected your PC". Choose **More info**, then **Run anyway**.

Tern needs Windows 10 or 11 with the Microsoft Edge WebView2 runtime, which Windows 11 already has.

---

## Privacy

- You sign in on TeraBox's real sign-in page inside a Tern window.
- Tern never sees or stores your password.
- The sign-in cookies stay in Tern's WebView2 profile, encrypted by Windows as Edge's are.
- Tern keeps no other copy of the cookies.
- Tern talks to TeraBox's servers to do what you ask.
- Tern asks `github.com` once a day whether there is a new version.
- The update check sends nothing about you, your account or your files.
- A new version is downloaded from `github.com` when you choose Install.
- There is no telemetry, no analytics and no ads.
- The profile, your settings and the transfer list are in `%LOCALAPPDATA%\com.muxover.tern`.
- The transfer list holds file names and folder paths, never cookies or passwords.
- Tern loads thumbnails and Quick Look from TeraBox and does not save them as its own files.
- Sign Out deletes the whole browser profile and the transfer list, but not your settings.

---

## Limitations

- Tern is not made by TeraBox and is not affiliated with it.
- TeraBox has no public API, so Tern uses its website's calls, which can change any time.
- When something stops working, see [docs/PROTOCOL.md](docs/PROTOCOL.md) and open an issue.
- A paused or interrupted upload restarts the file it was on, and finished files stay done.
- Quick Look plays MP4, WebM and most MOV files, not MKV or AVI.
- Windows only.

---

## Project Layout

```text
tern/
├── crates/
│   ├── tern-core/            # TeraBox client: sign-in tokens, files, uploads, downloads
│   │   └── tests/            # Protocol tests against a local mock server
│   └── tern-app/             # Windows app (Tauri 2): session, transfer queue, commands
│       ├── src/
│       ├── icons/            # App icon and its SVG source
│       └── tauri.conf.json   # Window and installer settings
├── ui/                       # The window: HTML, CSS and plain JavaScript
├── scripts/check-ui.mjs      # Opens every screen in Edge and checks its layout
├── docs/PROTOCOL.md          # How TeraBox's web calls work, as far as known
├── release-notes/            # One file per release
└── docs/PROJECT.md           # Project page
```

---

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).

---

## License

Licensed under the [MIT](LICENSE) license.

---

## Links

- Repository: https://github.com/muxover/tern
- Issues: https://github.com/muxover/tern/issues
- Changelog: [CHANGELOG.md](CHANGELOG.md)

---

<p align="center">Made with ❤️ by Jax (@muxover)</p>
