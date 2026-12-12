# SwiftGet

**A free, open-source download manager for Windows** built in Rust + native Win32 UI with a classic IDM-style layout, BitTorrent/magnet support, and a browser extension for Chrome, Edge and Brave.

- **Faster downloads:** up to 32 connections per file. When one connection finishes, it takes half of the biggest remaining piece, so all connections stay busy to the end.
- **Torrents & magnet links:** open `.torrent` files, `.torrent` URLs, or `magnet:` links (supports HTTP/UDP trackers, Mainline DHT, Peer Exchange, and SHA-1 verification).
- **Pause and resume:** survives closing the app, crashes and restarts. Dropped connections are retried automatically.
- **Familiar layout:** toolbar, category tree (Compressed, Documents, Music, Programs, Video), download list, progress window with a live per-connection map.
- **Queue and limits:** downloads-at-once limit, global speed limiter, "Download later" queue.
- **Everyday comforts:** system tray, clipboard link watcher, "download complete" popup, start with Windows, many links at once.
- **Browser extension:** takes over browser downloads (with your cookies, so logged-in downloads work) and adds "Download with SwiftGet" to the right-click menu.
- **Tiny and free:** one self-contained ~3.4 MB `.exe` (all Rust & native Win32 UI code compiled in), no installer, no runtime to install, no ads, no tracking, ~2.5 MB idle RAM. MIT license.

## Download

Go to the **[Releases](../../releases)** page and download `SwiftGet.exe`. Double-click it.
Windows may show "Windows protected your PC" because the exe is not code-signed (that costs money). Click **More info**, then **Run anyway**.

## Build it yourself

1. Install the free Rust toolchain once: `winget install Rustlang.Rustup` (requires Visual Studio C++ build tools on Windows).
2. Double-click **`build.bat`** (or run `cargo build --release`). Your app appears in `dist\SwiftGet.exe`.

No installs at all? Fork this repo on GitHub and open the **Actions** tab. Every push builds `SwiftGet.exe` for you (look under *Artifacts*).

## Browser extension

1. Start SwiftGet once.
2. In SwiftGet open **Tasks > Browser extension setup...** and click **Prepare extension**.
3. In your browser open `chrome://extensions` (or `edge://extensions`), turn on **Developer mode**, click **Load unpacked**, and pick the folder that opened.

If SwiftGet can't be reached, the browser simply keeps the download, so nothing is ever lost.

## For developers and AI coding agents

| Read this | To learn |
|---|---|
| [`AGENTS.md`](AGENTS.md) | Rules, commands and project map (also used by `CLAUDE.md` / `GEMINI.md`) |
| [`docs/SPEC.md`](docs/SPEC.md) | Exactly how everything works (engine, UI, browser link, file formats) |
| [`docs/ROADMAP.md`](docs/ROADMAP.md) | What to build next, with "done when" checks |
| [`docs/TESTING.md`](docs/TESTING.md) | Automatic tests and the manual checklist |
| [`docs/AI_AGENT_PROMPTS.md`](docs/AI_AGENT_PROMPTS.md) | Ready-to-paste prompts for your coding agent |

Run the engine tests: `cargo test --test engine_smoke -- --nocapture`

## Project layout

```
src/engine/    async HTTP & BitTorrent download engine (Tokio + reqwest + rustls)
src/ui/        native Win32 windows, dialogs, segment map, tray icon (windows-sys)
src/           main entry, single-instance named pipe IPC, Chrome native host
extension/     Chrome/Edge extension (embedded inside the exe at build time)
tests/         self-contained offline HTTP & BitTorrent integration tests
.github/       automatic build, test and release
```

## Releasing a new version

```
git tag v2.0.0
git push origin v2.0.0
```
GitHub then builds `SwiftGet.exe` and attaches it to a new Release automatically.

## License

[MIT](LICENSE). SwiftGet is an independent project and is not affiliated with Internet Download Manager.
