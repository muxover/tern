# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.0] - RELEASE-DATE

### Added

- Transfers survive closing Tern, a crash or a restart, and continue on the next start.
- Big downloads come in parallel ranges.
- Thumbnails in the file list, and Quick Look for images, PDFs and video.
- A choice of Replace, Keep Both or Skip when an upload's name is taken by a different file.
- A tray icon while transferring with the window closed, and a notification when a long transfer ends.
- A Settings page: download folder, files at once, upload speed, closing, notifications and theme.
- A light and a dark theme that can be set apart from Windows.
- Updates installed from inside the app, with their signature checked first.

### Changed

- Folder downloads fetch more than one file at once.
- Double-clicking an image, PDF or video opens Quick Look instead of downloading it.
- Opening Tern again brings its running window forward instead of starting a second one.
- The daily update check reads the release feed on `github.com` instead of `api.github.com`.

### Fixed

- Uploads failing with "need verify" (error 4000023) until Tern was reopened. Tern now reloads its tokens and tries again, and stops the batch with a clear message if TeraBox still asks.
- Uploads failing with error 31233 are tried again by themselves.
- Cancelling a paused download left its `.tern-part` file behind.
- Clear Finished also removed paused transfers.

## [0.1.0] - 2026-12-04

### Added

- Sign in on TeraBox's own page, including Google and the other providers.
- Browse folders with sorting, a folder filter and search across all files.
- Upload files and folders, by picker or drag and drop, skipping files already there.
- Download files and folders without overwriting different files of the same name.
- Pause, resume, cancel and retry for every transfer, and an upload speed limit.
- New Folder, Rename, Move To, Copy To, and Cut, Copy and Paste.
- Trash with Restore, Delete Forever and Empty Trash.
- Connection Check with a copyable report.
- A sidebar status card for transfers, offline state and new versions.
- A daily check for new Tern versions on GitHub.

[Unreleased]: https://github.com/muxover/tern/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/muxover/tern/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/muxover/tern/releases/tag/v0.1.0
