# Rusty TIDAL RPC

A lightweight, native Win32 & Direct2D Discord Rich Presence tray utility for the TIDAL Desktop app on Windows.

---

## Key Highlights

- **Near-Zero Idle CPU (Event-Driven SMTC)**: Driven by Windows Runtime System Media Transport Controls (`SessionsChanged`, `PlaybackInfoChanged`, `MediaPropertiesChanged`, `TimelinePropertiesChanged`), `WM_POWERBROADCAST` suspend/resume events, and `WM_WTSSESSION_CHANGE` unlock events. Timers only run while a track is active: a 15s resync, and reconnect attempts every 2 to 15s while Discord is not reachable.
- **Pure Native Windows Stack (7 Direct Dependencies)**:
  - **WinHTTP (`Win32_Networking_WinHttp`)**: Native TLS/HTTPS artwork resolution using Windows' OS certificate store and asynchronous requests that are cancelled immediately on rapid skips or shutdown.
  - **Overlapped Discord Named-Pipe IPC (`src/discord/ipc.rs`)**: Non-hanging Win32 `FILE_FLAG_OVERLAPPED` named-pipe transport (`\\?\pipe\discord-ipc-*`) with 1.5s I/O timeouts and `CancelIoEx` protection.
  - **Native Win32 System Tray (`Shell_NotifyIconW`)**: Dynamic status indicator badges (Playing / Paused / Disconnected / Disabled / Idle), `TaskbarCreated` Explorer-restart recovery, taskbar light/dark theme adaptation, and a native right-click context menu.
  - **Direct2D + DirectWrite Flyout UI**: Hardware-accelerated settings flyout supporting keyboard navigation (`Tab`, `Shift+Tab`, `Enter`, `Space`, `Esc`) and DPI-aware multi-monitor clamping.
- **Multi-Provider Artwork & Direct Track Links**:
  1. **TIDAL Catalog Search** (Primary, through the official TIDAL API with WinRT/user region detection, covers up to `1280x1280`, and direct track links; needs [your own API credentials](#tidal-api-credentials-optional))
  2. **Deezer API** (Secondary token-free fallback, `1000x1000` covers)
  3. **Apple Music / iTunes API** (Tertiary fallback)
  - Includes same-album cover reuse across tracks and a bounded 7-day disk cache under `%LOCALAPPDATA%\rusty-tidal-rpc\artwork-cache.json`.
- **Configurable Pause & Presence Behavior**:
  - **Pause Behavior**: Keep paused timestamp, clear after delay (`Clear (5m)` / `30–3600s`), or clear immediately on pause.
  - **Status Display**: Song Title, Artist Name, or App Name (`TIDAL`).
  - **Timestamps & TIDAL Links**: Toggleable track timestamps and configurable TIDAL links (*Button + Links*, *Button Only*, *Links Only*, or *None*).
  - **Diagnostic Logging**: Opt-in rotating log (`%LOCALAPPDATA%\rusty-tidal-rpc\diagnostics.log`) plus an always-active in-memory ringbuffer and panic hook.
- **Persistent Settings & Safe Single-Instance Guard**:
  - Stored cleanly under `HKCU\Software\rusty-tidal-rpc` (with automatic fallback read from legacy `HKCU\Software\tidal-rpc-rust` and `HKCU\Software\tidal-discord-rpc`).
  - Per-user autostart via `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` (`RustyTidalRpc`).
  - Single-instance lock via `Local\rusty-tidal-rpc-single-instance` released only after Discord presence and cache flush complete, or after 4 seconds at most.

---

## Installation & Running

### Requirements
- Windows 10 (version 1809 or newer) / Windows 11 (`x64`)
- [TIDAL Desktop App](https://tidal.com/download)
- Discord Desktop Client

### Pre-built Release
Download `rusty-tidal-rpc-windows-x64.exe` (and `rusty-tidal-rpc-windows-x64.exe.sha256`) from the [Releases](https://github.com/NiiV3AU/rusty-tidal-rpc/releases) page. No installer or external runtime DLLs required.

Each release also carries the license texts: `LICENSE`, `THIRD-PARTY-LICENSES.txt` (Rust crates), and `RUST-STD-LICENSES.html` (Rust standard library).

Verify binary integrity and build provenance:
```powershell
Get-FileHash .\rusty-tidal-rpc-windows-x64.exe -Algorithm SHA256
Get-Content .\rusty-tidal-rpc-windows-x64.exe.sha256
# Optional (with GitHub CLI):
gh attestation verify .\rusty-tidal-rpc-windows-x64.exe --repo NiiV3AU/rusty-tidal-rpc
```

> **Windows SmartScreen Note**: Release binaries are currently unsigned (no commercial EV/Authenticode certificate). Windows Defender SmartScreen may display a prompt on first launch; verify the SHA-256 hash and GitHub build provenance attestation above before clicking *More info -> Run anyway*, or build from source.

### Building from Source
Requires Rust `1.88+` (MSRV `1.88`) and the Windows SDK (`rc.exe` is required for `--release` resource embedding):

```powershell
git clone https://github.com/NiiV3AU/rusty-tidal-rpc.git
cd rusty-tidal-rpc
cargo build --release --locked
.\target\release\rusty-tidal-rpc.exe
```

Left-click the tray icon to open the settings flyout, or right-click for quick actions (*Open Settings*, *Discord Presence*, *Start with Windows*, *Quit*).

---

## Configuration

### TIDAL API Credentials (Optional)
TIDAL covers and direct track links come from the official TIDAL API, which requires a Client ID and Client Secret. Without them, covers come from Deezer and Apple Music, and links open a TIDAL search instead of the track.

1. Log in to the [TIDAL developer dashboard](https://developer.tidal.com/dashboard) with your TIDAL account and create an app.
2. Copy the **Client ID** and **Client Secret** from the app's *Overview* tab. The catalog search needs no scopes and no redirect URI.
3. Paste both into the settings flyout (`Ctrl+V`) and confirm each with `Enter`.

The Client Secret is stored encrypted for your Windows user (DPAPI) and is never shown again. To remove it, select the field, press `Del`, then `Enter`. TIDAL's [Developer Terms](https://developer.tidal.com/documentation/guidelines/guidelines-developer-terms) apply to your credentials and allow non-commercial use only.

### Custom Discord Application ID (Optional)
Out of the box, `rusty-tidal-rpc` works zero-config using the built-in TIDAL Discord Application ID (`584458858731405315`). This ID comes from the original upstream project and is not controlled by this fork, so its name or images may change or stop working. Set your own ID if you depend on it.
For custom branding/assets in Discord Developer Portal (`tidal`, `play`, `pause`), you can either:
1. Enter your numeric Discord Application ID directly in the **Discord App ID** input field inside the flyout (`17–20` digits; leave blank to revert to the built-in ID), or
2. Override it for a launch via environment variable when no flyout override is saved:

```powershell
$env:TIDAL_RPC_DISCORD_APP_ID = "your_application_id"
.\rusty-tidal-rpc.exe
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

- **Music catalogs**: To find cover art and track links, title, artist, and album are sent to the enabled providers (TIDAL, Deezer, Apple Music). TIDAL and Apple Music also receive a two-letter country code, taken from your Windows region or your setting.
- **Discord**: The local Discord client receives title, artist, album, playback state, cover art and track links, and, unless timestamps are turned off, the start and end time of the track. While paused, the paused position is included in the status text. Discord shows this to other users according to your Discord privacy settings.
- **Local only**: Settings, the artwork cache, and diagnostic logs stay on your PC. There is no telemetry.
- **TIDAL credentials**: Your Client ID and Client Secret are only sent to TIDAL's login server (`auth.tidal.com`) to obtain access tokens, which are kept in memory.

---

## License

Released under the [MIT License](LICENSE). Originally inspired by Stavros Avramidis's work and forked from [Kaiddd/tidal-rpc-rust](https://github.com/Kaiddd/tidal-rpc-rust). Not affiliated with or endorsed by TIDAL or Discord.
