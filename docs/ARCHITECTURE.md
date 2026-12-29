# How Rusty TIDAL RPC works

A native Win32 tray app with 7 direct dependencies and no async runtime or browser engine.

## Data flow

```mermaid
flowchart LR
    TIDAL[TIDAL desktop app] -->|Windows media session| Coordinator
    Coordinator <-->|title, artist, album / cover, link| Catalogs[TIDAL, Deezer, Apple Music]
    Coordinator -->|named pipe| Discord[Discord desktop app]
    Coordinator --> UI[Tray icon and settings]
    UI -->|settings| Coordinator
```

## Parts

- **Playback**: Windows Runtime media sessions (`SessionsChanged`, `PlaybackInfoChanged`, `MediaPropertiesChanged`, `TimelinePropertiesChanged`) plus resume and unlock events. Timers only run while a track is active: a resync every 15 seconds, and reconnect attempts every 2 to 15 seconds while Discord is not reachable.
- **Discord**: Overlapped named-pipe IPC (`\\?\pipe\discord-ipc-*`) with 1.5-second timeouts and `CancelIoEx`.
- **Covers**: Asynchronous WinHTTP requests that are cancelled on skips and on exit. TIDAL covers have up to `1280x1280` pixels, Deezer covers `1000x1000`.
- **Settings window**: Direct2D and DirectWrite, keyboard navigation (`Tab`, `Shift+Tab`, `Enter`, `Space`, `Esc`), scaled per monitor and shrunk on small screens.
- **Tray icon**: `Shell_NotifyIconW` with status badges, light and dark taskbar icons, and recovery after an Explorer restart.

## Stored data

| What | Where | Limits |
|---|---|---|
| Settings | `HKCU\Software\rusty-tidal-rpc` (`ConfigJson`) | The TIDAL Client Secret is encrypted with DPAPI for the Windows user |
| Autostart | `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` (`RustyTidalRpc`) | Only while turned on |
| Cover cache | `%LOCALAPPDATA%\rusty-tidal-rpc\artwork-cache.json` | Links only, no images; 500 tracks, 7 days |
| Log | `%LOCALAPPDATA%\rusty-tidal-rpc\diagnostics.log` and `.log.1` | Off by default; two files of 256 KB each |

The cache stays small and short-lived on purpose: TIDAL's developer terms only allow temporary caching and require deleting older data.

## Versions side by side

- Settings that a version does not know are ignored, and unreadable values fall back to their default without affecting the others.
- Without own settings, those of `tidal-rpc-rust` and `tidal-discord-rpc` are read once.
- Starting the same file again opens the settings of the running app. Starting a different file asks the running app to quit, waits up to 6 seconds and takes over.
- An existing autostart entry follows the file that was started last. Debug builds leave it alone.
- Quitting clears the Discord activity and saves the cache, within 4 seconds at most.

## Modules

Modules only use those further up in this table, except that `platform::region` borrows the country check from `config`.

| Modules | Task |
|---|---|
| `platform` | Identifiers, single instance and handover, log, region, encryption |
| `config`, `model` | Settings and their storage, tracks and events |
| `media`, `artwork`, `discord` | Playback, cover search and cache, Discord connection |
| `tray`, `ui` | Tray icon and settings window |
| `app`, `main` | Coordination, message loop, shutdown |
