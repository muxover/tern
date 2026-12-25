# Tern project

Tern is an unofficial, ad-free Windows client for TeraBox. It is for people who keep files on TeraBox and want a plain desktop app for them: no ads, no upsell screens, nothing left running when the work is done. The [README](../README.md) covers installing and using it.

## What it's for

Tern does the everyday work with a TeraBox drive well: browse, upload, download, organize, and recover from the Trash. Every feature has to pass three tests:

- It never risks a file.
  - Nothing on your PC is overwritten.
  - Nothing on TeraBox is deleted without going through the Trash or a clear warning.
- It says what is happening.
  - Progress, failures and their reasons are shown in plain words.
  - A raw error code never stands alone.
- It stays out of the way.
  - It runs only while its window is open or a transfer is finishing.
  - It sends nothing except what you ask it to do.

What Tern will never do: show ads, collect analytics, store your password, or upload anything you did not choose.

## How it works

TeraBox has no public API. Tern speaks the same HTTP calls as TeraBox's website, documented in [PROTOCOL.md](PROTOCOL.md) as far as they are known.

### Sign-in

- You sign in on TeraBox's own page inside a Tern window.
- Tern reads the cookies from that window, then loads the two page tokens TeraBox's API needs.
- The cookies stay in the WebView2 profile, encrypted by Windows.

### Sessions

- When TeraBox answers as if the session were gone, Tern reconnects with the cookies it has.
- The sign-in page shows only if TeraBox confirms you are signed out.

### Uploads

- Each file is hashed in 4 MB blocks and announced to TeraBox.
- The blocks are sent three at a time, with two files at a time, and then committed.
- A block that fails is retried.
- A file whose content TeraBox already has is added without sending it.

### Downloads

- Each file is written to a `.tern-part` file named after the TeraBox file id.
- The part is renamed when it is complete.
- A resumed download is only appended when the server continues exactly where the part ends.

### Big downloads

- A file of 16 MB or more is fetched in 8 MB ranges, four at a time.
- A small `-map` file beside the part records bytes only after they are on disk.
- A server that ignores ranges gets one plain request instead.

### The queue

- Unfinished transfers are saved to `queue.json` whenever one changes state.
- Saved transfers start again once the saved session connects.
- After a fresh sign-in, transfers wait for Resume, because the account may be a different one.

### Replace

- The new file is uploaded under a spare name first.
- Once it has arrived, the old file goes to the Trash and the new one takes its name.

### "Need verify"

- TeraBox answers this (error 4000023) for a stale token and for a pending captcha.
- Tern reloads the tokens and tries once more, then stops the whole batch with a message.

### Quick Look

The window reads a file through Tern in small pieces, so a video plays without being downloaded first.

### Safety of names

- A download never replaces a different file.
- A same-size file under that name, or a numbered copy of it, counts as already downloaded.

## What it does

- Sign in, including Google and the other providers TeraBox offers.
- Browse folders with natural sorting, a filter for the open folder, and search across all files.
- Upload files and folders, by picker or drag and drop, skipping files already there.
- Download files and folders.
- Pause, resume, cancel and retry transfers, and limit upload speed.
- Continue transfers after closing, a crash or a restart.
- Thumbnails, and Quick Look for images, PDFs and video.
- Replace, Keep Both or Skip when an upload's name is taken.
- A tray icon while transferring with the window closed.
- A notification when a long transfer ends.
- Settings: download folder, files at once, upload speed, closing, notifications and theme.
- New Folder, Rename, Move To, Copy To, and Cut, Copy and Paste.
- Trash with Restore, Delete Forever and Empty Trash.
- Connection Check with a copyable report.
- A status card for transfers, offline state and new versions.
- A daily check for new releases, installed from inside the app.

## Privacy

Tern contacts two places: TeraBox's servers, to do what you ask, and `github.com` once a day, to see whether a newer Tern exists, and again to download it when you choose Install. The update check sends no account or file information, and an update is installed only if its signature matches the key built into Tern. There is no telemetry. Sign-in cookies live in the WebView2 profile at `%LOCALAPPDATA%\com.muxover.tern`, and Sign Out clears it. The same folder holds `settings.json` and `queue.json`, the list of unfinished transfers with their file names and paths; Sign Out empties the list.

## How it's built

- **Rust** for everything that talks to TeraBox or touches files.
  - `tern-core` is the protocol client, tested against a local mock server.
  - `tern-app` holds the session, the transfer queue and the commands.
- **Tauri 2 with WebView2** for the window.
  - It gives a small installer (under 5 MB).
  - It uses the browser engine Windows already ships, which TeraBox's sign-in page also needs.
- **Plain HTML, CSS and JavaScript** for the interface, with no framework and no build step.
- **NSIS** for a per-user installer that needs no administrator rights.

## Releases

| Version | Date | Notes |
|---------|------|-------|
| v0.2.0 | 2026-12-25 | [It remembers](../release-notes/v0.2.0.md) |
| v0.1.0 | 2026-12-04 | [First flight](../release-notes/v0.1.0.md) |

The full history is in the [CHANGELOG](../CHANGELOG.md).

## Roadmap

### v0.3.0

- Folder backup: upload what is new or changed in chosen folders, on demand or on a schedule.
- Share links: create, copy and revoke.
- A content check after each download, and folder downloads that resume across restarts.
- Smooth scrolling in folders with tens of thousands of items.
- Screen reader and high-contrast support, and correct layout at every Windows scaling level.

After v0.3.0, work follows TeraBox's changes and what people ask for.

## Contributing

See [CONTRIBUTING.md](../CONTRIBUTING.md) to build and test, and [SECURITY.md](../SECURITY.md) to report a vulnerability. A good bug report names the Tern and Windows versions, the steps, and, for anything TeraBox-related, the Check Connection report.
