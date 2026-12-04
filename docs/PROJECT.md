# Tern project

Tern is an unofficial, ad-free Windows client for TeraBox. It is for people who keep files on TeraBox and want a plain desktop app for them: no ads, no upsell screens, nothing running in the background. The [README](../README.md) covers installing and using it.

## What it's for

Tern does the everyday work with a TeraBox drive well: browse, upload, download, organize, and recover from the Trash. Every feature has to pass three tests:

- It never risks a file. Nothing on your PC is overwritten, and nothing on TeraBox is deleted without going through the Trash or a clear warning.
- It says what is happening. Progress, failures and the reason for them are shown in plain words, never as raw error codes alone.
- It stays out of the way. It runs only while its window is open and sends nothing except what you ask it to do.

What Tern will never do: show ads, collect analytics, store your password, or upload anything you did not choose.

## How it works

TeraBox has no public API. Tern speaks the same HTTP calls as TeraBox's website, documented in [PROTOCOL.md](PROTOCOL.md) as far as they are known.

- **Sign-in.** You sign in on TeraBox's own page inside a Tern window. Tern reads the resulting cookies from that window and loads the two page tokens TeraBox's API needs. The cookies stay in the WebView2 profile, encrypted by Windows.
- **Sessions.** When TeraBox answers as if the session were gone, Tern first reconnects with the cookies it has and only shows the sign-in page if TeraBox confirms you are signed out.
- **Uploads.** Each file is hashed in 4 MB blocks, announced to TeraBox, sent block by block (three at a time, two files at a time), then committed. A block that fails is retried; a file whose content TeraBox already has is added without sending it.
- **Downloads.** Each file is written to a `.tern-part` file named after the TeraBox file id, then renamed when complete. A resumed download is only appended when the server continues exactly where the part ends.
- **Safety of names.** A download never replaces a different file. A same-size file under the name, or under a numbered copy from an earlier run, counts as already downloaded.

## What it does

- Sign in, including Google and the other providers TeraBox offers.
- Browse folders with natural sorting, a filter for the open folder, and search across all files.
- Upload files and folders, by picker or drag and drop, skipping files already there.
- Download files and folders.
- Pause, resume, cancel and retry transfers, and limit upload speed.
- New Folder, Rename, Move To, Copy To, and Cut, Copy and Paste.
- Trash with Restore, Delete Forever and Empty Trash.
- Connection Check with a copyable report.
- A status card for transfers, offline state and new versions, and a daily check for new releases.

## Privacy

Tern contacts two places: TeraBox's servers, to do what you ask, and `api.github.com` once a day, to see whether a newer Tern exists. The update check sends no account or file information. There is no telemetry. Sign-in cookies live in the WebView2 profile at `%LOCALAPPDATA%\com.muxover.tern`, and Sign Out clears it.

## How it's built

- **Rust** for everything that talks to TeraBox or touches files: `tern-core` is the protocol client, tested against a local mock server; `tern-app` holds the session, the transfer queue and the commands.
- **Tauri 2 with WebView2** for the window, because it gives a small installer (under 4 MB) and uses the browser engine Windows already ships, which is also what TeraBox's sign-in page needs.
- **Plain HTML, CSS and JavaScript** for the interface, with no framework and no build step.
- **NSIS** for a per-user installer that needs no administrator rights.

## Releases

| Version | Date | Notes |
|---------|------|-------|
| v0.1.0 | RELEASE_DATE | [First flight](../release-notes/v0.1.0.md) |

The full history is in the [CHANGELOG](../CHANGELOG.md).

## Roadmap

### v0.2.0

- Transfers that survive closing the app and resume on the next start.
- Faster downloads in parallel ranges.
- Image thumbnails and a quick look for images, PDFs and video.
- A choice when an upload's name is taken: skip, keep both or replace.
- A tray icon while transferring, and a notification when a big job ends.
- A small Settings page, a light theme, and automatic updates.

### v0.3.0

- Folder backup: pick local folders and upload only what is new or changed, on demand or on a schedule.
- Share links: create, copy and revoke.
- A content check after each download, and folder downloads that resume across restarts.
- Smooth scrolling in folders with tens of thousands of items.
- Screen reader and high-contrast support, and correct layout at every Windows scaling level.

After v0.3.0, work follows TeraBox's changes and what people ask for.

## Contributing

See [CONTRIBUTING.md](../CONTRIBUTING.md) to build and test, and [SECURITY.md](../SECURITY.md) to report a vulnerability. A good bug report names the Tern and Windows versions, the steps, and, for anything TeraBox-related, the Check Connection report.
