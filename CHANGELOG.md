# Changelog

All notable changes to `rusty-tidal-rpc` are documented in this file.

## [3.0.0] - Unreleased

### Fork & Architecture
- Renamed package, executable (`rusty-tidal-rpc.exe`), and Windows identifiers (`Local\rusty-tidal-rpc-single-instance`, `HKCU\Software\rusty-tidal-rpc`, `RustyTidalRpc`) with automatic fallback read from legacy `HKCU\Software\tidal-rpc-rust` and `HKCU\Software\tidal-discord-rpc`.
- Reorganized codebase into an acyclic 5-layer module architecture (`model`/`config` -> `platform` -> `media`/`artwork`/`discord` -> `tray`/`ui` -> `app`/`main`).
- Reduced dependency footprint to 5 direct runtime crates (`anyhow`, `lru`, `serde`, `serde_json`, `windows`) with MSRV `1.88`, strict Clippy lints (`#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]`), `deny.toml`, and `.gitattributes`.

### Reliability & 24/7 Operation
- Replaced `discord-rich-presence` with native Windows `FILE_FLAG_OVERLAPPED` named-pipe IPC (`src/discord/ipc.rs`) with 1.5s I/O timeouts, `CancelIoEx` cancellation, and non-blocking reply draining.
- Replaced `reqwest` (and its Tokio/Rustls transitive dependency tree) with native cancellable WinHTTP HTTPS requests (`WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP`, 1 MiB response cap).
- Replaced `tray-icon` with native `Shell_NotifyIconW` tray hosting supporting `TaskbarCreated` Explorer-restart recovery, cursor-position fallback positioning, dynamic status indicator badges, and a native right-click context menu.
- Event-driven WinRT SMTC playback tracking with transition grace period (`1.8s`), SMTC reconnect on consecutive errors, and `WM_POWERBROADCAST` / `WM_WTSSESSION_CHANGE` recovery.
- Fixed shutdown synchronization by joining worker threads cleanly before releasing the single-instance mutex.
- Added in-memory diagnostic ringbuffer, panic hook, and opt-in rotating diagnostic file logging (`%LOCALAPPDATA%\rusty-tidal-rpc\diagnostics.log`).

### Rich Presence & Flyout UI
- Added TIDAL `1280x1280` artwork resolution, direct `tidal.com/browse/track/{id}` button URLs, same-album cover reuse, bounded 7-day disk cache (`artwork-cache.json`), and `1.5s` distinct-track skip cooldown.
- Extended `AppConfig` with 3-state `PauseBehavior` (`ShowPausedTimestamp`, `ClearAfterDelay`, `ClearOnPause`), `show_timestamps`, optional custom `discord_app_id`, and `diagnostic_logging`.
- Updated the Direct2D/DirectWrite flyout with live playback/IPC status capsule telemetry, DirectWrite caret positioning, DPI work-area clamping, full keyboard navigation (`Tab`, `Shift+Tab`, `Enter`, `Space`, `Esc`), and an understated frosted footer *Quit* button.
