# Contributing

## Getting started

You need Windows, Rust (stable), Node.js and the WebView2 runtime.

```powershell
git clone https://github.com/muxover/tern
cd tern
npm install
cd crates/tern-app
npx tauri dev
```

The installer is built with `npx tauri build` from `crates/tern-app`.

## Running tests

```powershell
cargo test --workspace
npm run test:ui
```

The protocol tests run against a local mock server and never contact TeraBox. `test:ui` opens every screen in Edge with sample data.

## Code style

```powershell
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
```

The UI is plain JavaScript with no build step. Keep labels in Title Case.

## Submitting changes

Open an issue first for anything bigger than a small fix. Branch from `main`, keep one change per pull request, and say how you tested it.

## Reporting bugs

Include your Tern version, your Windows version, what you did, and what happened. If TeraBox calls are failing, run **Check Connection** and paste its report. The report holds no password or cookie.
