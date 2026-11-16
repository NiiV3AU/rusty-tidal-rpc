# TIDAL RPC (Rust)

A lightweight, native Win32 & Direct2D Discord Rich Presence tray utility for the TIDAL Desktop app on Windows.

---

## Key Highlights

- **0% Idle CPU (Event-Driven SMTC)**: Driven by Windows Runtime System Media Transport Controls (`SessionsChanged`, `PlaybackInfoChanged`, `MediaPropertiesChanged`, `TimelinePropertiesChanged`), `WM_POWERBROADCAST` suspend/resume events, and `WM_WTSSESSION_CHANGE` unlock events.
- **Pure Native Windows Stack (5 Direct Dependencies)**:
  - **WinHTTP (`Win32_Networking_WinHttp`)**: Native TLS/HTTPS artwork resolution using Windows' OS certificate store and immediate request cancellation on rapid skips or shutdown.
  - **Overlapped Discord Named-Pipe IPC (`src/discord/ipc.rs`)**: Non-hanging Win32 `FILE_FLAG_OVERLAPPED` named-pipe transport (`\\?\pipe\discord-ipc-*`) with 1.5s I/O timeouts and `CancelIoEx` protection.
  - **Native Win32 System Tray (`Shell_NotifyIconW`)**: Dynamic status indicator badges (Playing / Paused / Disconnected / Disabled / Idle), `TaskbarCreated` Explorer-restart recovery, taskbar light/dark theme adaptation, and a native right-click context menu.
  - **Direct2D + DirectWrite Flyout UI**: Hardware-accelerated settings flyout supporting keyboard navigation (`Tab`, `Shift+Tab`, `Enter`, `Space`, `Esc`) and DPI-aware multi-monitor clamping.
- **Multi-Provider Artwork & Direct Track Links**:
  1. **TIDAL Catalog Search** (Primary, with WinRT/user region detection and `1280x1280` cover URLs + direct `tidal.com/browse/track/{id}` links)
  2. **Deezer API** (Secondary token-free fallback, `1000x1000` covers)
  3. **Apple Music / iTunes API** (Tertiary fallback)
  - Includes same-album cover reuse across tracks and a bounded 7-day disk cache under `%LOCALAPPDATA%\tidal-rpc-rust\artwork-cache.json`.
- **Configurable Pause & Presence Behavior**:
  - **Pause Behavior**: Keep paused timestamp, clear after delay (`Clear (5m)` / `30–3600s`), or clear immediately on pause.
  - **Status Display**: Song Title, Artist Name, or App Name (`TIDAL`).
  - **Timestamps & Listen Button**: Independently toggleable.
  - **Diagnostic Logging**: Opt-in rotating log (`%LOCALAPPDATA%\tidal-rpc-rust\diagnostics.log`) plus an always-active in-memory ringbuffer and panic hook.
- **Persistent Settings & Safe Single-Instance Guard**:
  - Stored cleanly under `HKCU\Software\tidal-rpc-rust` (with one-time fallback read from legacy `HKCU\Software\tidal-discord-rpc`).
  - Per-user autostart via `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` (`TidalRpcRust`).
  - Single-instance lock via `Local\tidal-rpc-rust-single-instance` released only after Discord presence and cache flush complete.

---

## Installation & Running

### Requirements
- Windows 10 (version 1809 or newer) / Windows 11 (`x64`)
- [TIDAL Desktop App](https://tidal.com/download)
- Discord Desktop Client

### Pre-built Release
Download `tidal-rpc-rust-windows-x64.exe` (and `tidal-rpc-rust-windows-x64.exe.sha256`) from the [Releases](https://github.com/NiiV3AU/tidal-rpc-rust/releases) page. No installer or external runtime DLLs required.

Verify binary integrity and build provenance:
```powershell
Get-FileHash .\tidal-rpc-rust-windows-x64.exe -Algorithm SHA256
Get-Content .\tidal-rpc-rust-windows-x64.exe.sha256
# Optional (with GitHub CLI):
gh attestation verify .\tidal-rpc-rust-windows-x64.exe --repo NiiV3AU/tidal-rpc-rust
```

> **Windows SmartScreen Note**: Release binaries are currently unsigned (no commercial EV/Authenticode certificate). Windows Defender SmartScreen may display a prompt on first launch; verify the SHA-256 hash and GitHub build provenance attestation above before clicking *More info -> Run anyway*, or build from source.

### Building from Source
Requires Rust `1.88+` (MSRV `1.88`) and the Windows SDK (`rc.exe` is required for `--release` resource embedding):

```powershell
git clone https://github.com/NiiV3AU/tidal-rpc-rust.git
cd tidal-rpc-rust
cargo build --release --locked
.\target\release\tidal-rpc-rust.exe
```

Left-click the tray icon to open the settings flyout, or right-click for quick actions (*Open Settings*, *Discord Presence*, *Start with Windows*, *Quit*).

---

## Configuration

### Custom Discord Application ID (Optional)
Out of the box, `tidal-rpc-rust` works zero-config using the built-in TIDAL Discord Application ID (`584458858731405315`).
For custom branding/assets in Discord Developer Portal (`tidal`, `play`, `pause`), you can either:
1. Enter your numeric Discord Application ID directly in the **Discord App ID** input field inside the flyout (`17–20` digits; leave blank to revert to the built-in ID), or
2. Override it for a launch via environment variable when no flyout override is saved:

```powershell
$env:TIDAL_RPC_DISCORD_APP_ID = "your_application_id"
.\tidal-rpc-rust.exe
```

---

## Architecture

Layered acyclic module graph (`src/`):
- **Layer 0 (`model`, `config`)**: Core domain types (`Track`, `AppEvent`, `UiStatusSnapshot`), settings schema & Win32 registry persistence (`ConfigStore` trait).
- **Layer 1 (`platform`)**: App branding/identifiers, `SingleInstanceGuard`, diagnostics ringbuffer & opt-in log rotation, OS region lookup.
- **Layer 2 (`media`, `artwork`, `discord`)**: WinRT SMTC event monitor & artist resolution, cancellable WinHTTP catalog providers + LRU/album/disk cache, overlapped Named-Pipe Discord IPC + presence debouncing.
- **Layer 3 (`tray`, `ui`)**: Native `Shell_NotifyIconW` host window & SVG rasterizer with status badges, Direct2D/DirectWrite settings flyout.
- **Layer 4 (`app`, `main`)**: Event coordinator (`CoordinatorState`), tray/message loop, shutdown sequencing.

---

## Privacy

Track metadata (title, artist, album) is sent only to public catalog endpoints (TIDAL, Deezer, Apple Music) to resolve public HTTPS cover art URLs and direct track links for Discord Rich Presence. All session state, timeline progress, and settings remain strictly local.

---

## License

Released under the [MIT License](LICENSE). Originally inspired by Stavros Avramidis's work and forked from [Kaiddd/tidal-rpc-rust](https://github.com/Kaiddd/tidal-rpc-rust). Not affiliated with or endorsed by TIDAL or Discord.
