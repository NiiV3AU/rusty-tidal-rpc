# Changelog

All notable changes to `rusty-tidal-rpc` are documented in this file.

## [3.0.0] - Unreleased

First release of this project. Versions 1.x are by Stavros Avramidis, version 2.0.0 is the Rust rewrite by Kaiddd.

### Fork & Architecture
- Renamed package, executable (`rusty-tidal-rpc.exe`), and Windows identifiers (`Local\rusty-tidal-rpc-single-instance`, `HKCU\Software\rusty-tidal-rpc`, `RustyTidalRpc`) with automatic fallback read from legacy `HKCU\Software\tidal-rpc-rust` and `HKCU\Software\tidal-discord-rpc`.
- Reorganized codebase into layered modules (`platform` -> `config`/`model` -> `media`/`artwork`/`discord` -> `tray`/`ui` -> `app`/`main`).
- Reduced dependency footprint to 7 direct runtime crates (`anyhow`, `lru`, `serde`, `serde_json`, `windows`, `windows-future`, `windows-numerics`) with MSRV `1.88`, strict Clippy lints (`#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]`), `deny.toml`, and `.gitattributes`.

### Reliability & 24/7 Operation
- Replaced `discord-rich-presence` with native Windows `FILE_FLAG_OVERLAPPED` named-pipe IPC (`src/discord/ipc.rs`) with 1.5s I/O timeouts, `CancelIoEx` cancellation, and non-blocking reply draining.
- Replaced `reqwest` (and its Tokio/Rustls transitive dependency tree) with native cancellable, asynchronous WinHTTP HTTPS requests (`WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP`, 1 MiB response cap).
- Replaced `tray-icon` with native `Shell_NotifyIconW` tray hosting supporting `TaskbarCreated` Explorer-restart recovery, cursor-position fallback positioning, dynamic status indicator badges, and a native right-click context menu.
- Event-driven WinRT SMTC playback tracking with transition grace period (`1.8s`), SMTC reconnect on consecutive errors, and `WM_POWERBROADCAST` / `WM_WTSSESSION_CHANGE` recovery.
- Fixed shutdown synchronization by joining worker threads cleanly before releasing the single-instance mutex.
- Cover lookups survive unrelated setting changes, remember misses for 6 hours, and retry failed lookups with growing delays.
- Discord connection tries all pipe slots, notices Discord restarts during a pause, backs off reconnects (2s to 15s), answers pings, and logs rejected activities instead of reconnecting.
- `WM_CLOSE` (for example `taskkill` without `/F`) quits cleanly, and shutdown takes at most 4 seconds.
- The tray icon is retried when the taskbar is not ready at startup, and a stopped background worker is shown in the tray and flyout.
- Direct2D resources are released while the flyout is hidden.
- Added in-memory diagnostic ringbuffer, panic hook, and opt-in rotating diagnostic file logging (`%LOCALAPPDATA%\rusty-tidal-rpc\diagnostics.log`).

### Rich Presence & Flyout UI
- The settings open on the first start and when the app is started again. Starting a different copy, such as a newer version, replaces the running one.
- **Start with Windows** follows the file that was started last, so it survives updates that change the file name or folder.
- Settings written by a newer version stay readable: unknown values fall back to their default without resetting the others.
- Setting names and hints use plain language, whole rows react to clicks and hovering, the tray tooltip shows the current song or problem, and the flyout shrinks on screens that are too small for it.
- The built-in Discord Application ID now belongs to this project (`1587273421790908549`) instead of the original upstream project.
- TIDAL covers and track links now come from the official TIDAL API with your own Client ID and Client Secret, set in the flyout and stored encrypted. TIDAL no longer accepts catalog searches with the previous web client token. Without credentials, the TIDAL provider is skipped.
- Text fields in the flyout accept `Ctrl+V`, and the status capsule shows why an artwork lookup failed.
- Added TIDAL artwork resolution up to `1280x1280`, direct track button URLs, same-album cover reuse, bounded 7-day disk cache (`artwork-cache.json`), and `1.5s` distinct-track skip cooldown.
- Extended `AppConfig` with 3-state `PauseBehavior` (`ShowPausedTimestamp`, `ClearAfterDelay`, `ClearOnPause`), `show_timestamps`, optional custom `discord_app_id`, and `diagnostic_logging`.
- Updated the Direct2D/DirectWrite flyout with live playback/IPC status capsule telemetry, DirectWrite caret positioning, DPI work-area clamping, full keyboard navigation (`Tab`, `Shift+Tab`, `Enter`, `Space`, `Esc`), and an understated frosted footer *Quit* button.
