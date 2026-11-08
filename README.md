# TIDAL Discord RPC (Rust)

A high-performance, event-driven Discord Rich Presence background service for the TIDAL desktop application on Windows.

<img width="467" height="168" alt="Discord Rich Presence Preview" src="https://github.com/user-attachments/assets/d6afbd0c-fa0a-4792-9baa-8fcd1589da3f" />

---

## Key Highlights

- **0% Idle CPU (Fully Event-Driven)**: Powered natively by Windows Runtime System Media Transport Controls (WinRT SMTC) events (`SessionsChanged`, `PlaybackInfoChanged`, `MediaPropertiesChanged`, `TimelinePropertiesChanged`). The service sleeps passively until the OS signals an actual playback state or metadata change.
- **Hierarchical Multi-Provider Artwork Resolution**:
  1. **TIDAL Search API** (Primary): Matches tracks directly against TIDAL's catalog using automatic WinRT region detection (`windows::Globalization::GeographicRegion`), retrieving original 640x640/1280x1280 artwork from `resources.tidal.com`.
  2. **Deezer API** (Secondary): Completely token-free, open fallback providing 1000x1000 HD covers for underground singles, mixtapes, and regional releases.
  3. **Apple Music / iTunes API** (Tertiary): Legacy fallback.
- **Asynchronous Artwork Worker & Debounce**: All cover lookups run in a dedicated background worker thread (`ArtworkWorker`); network latency never stalls the event loop or tray UI. Rapid track skips are automatically debounced to prevent redundant HTTP requests.
- **Accurate Timeline & Paused State**: Real-time progress bar synced to TIDAL's media clock, plus a persistent paused presence displaying the exact paused timestamp (`Paused at 1:45 / 3:20`).
- **Full Multi-Artist Representation**: Intelligent artist resolution that merges primary artists, featured artists (`feat.`), and album collaborators (`CANEY030, Pashanim & Selim61`, etc.).
- **Windows Tray Menu & Persistence**:
  - **Start with Windows**: Toggle autostart on boot without administrative privileges (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`).
  - **Discord presence enabled**: Toggle presence on and off on the fly; state is remembered across reboots (`HKCU\Software\tidal-discord-rpc`).
- **Single-Instance Protection**: Enforced via a native Win32 Named Mutex (`Global\tidal-discord-rpc-single-instance`) so duplicate processes exit silently without resource contention.
- **Memory Safety & Leaks Protection**: Bounded LRU cache (capacity: 500 tracks) with TTL for negative lookups prevents unbounded heap growth during long sessions (< 10 MB RAM footprint).
- **Type-Safe Presence State**: Struct-level equality comparisons eliminate spurious Discord IPC update spam (no pipe delimiter splitting bugs).

---

## Installation & Running

### Requirements
- Windows 10 (version 1809 or newer) / Windows 11
- [TIDAL Desktop App](https://tidal.com/download)
- Discord Desktop Client

### Pre-built Release
Download the standalone executable `tidal-discord-rpc-windows-x64.exe` from the [Releases](https://github.com/Kaiddd/tidal-rpc-rust/releases) page. No installer or runtime DLLs required.

Verify binary integrity:
```powershell
Get-FileHash .\tidal-discord-rpc-windows-x64.exe -Algorithm SHA256
```

### Building from Source
Ensure you have the latest stable Rust toolchain installed:

```powershell
git clone https://github.com/Kaiddd/tidal-rpc-rust.git
cd tidal-rpc-rust
cargo build --release
.\target\release\tidal-discord-rpc.exe
```

The application runs in the Windows notification area (system tray). Right-click the four-diamond TIDAL icon to configure options or exit.

---

## Configuration

### Custom Discord Application ID
By default, the client uses the registered TIDAL Discord Application ID. To use your own custom Discord Developer application:

```powershell
$env:TIDAL_RPC_DISCORD_APP_ID = "your_application_id"
.\tidal-discord-rpc.exe
```

---

## Architecture & How It Works

```
┌─────────────────────────┐         WinRT Events (MPSC)        ┌─────────────────────────┐
│   Windows SMTC Engine   │ ──────────────────────────────────> │      Main Event Loop    │
│ (Sessions / Playback /  │                                     │  (Coalesced Debounce)   │
│  Media / Timeline)      │                                     └───────────┬─────────────┘
└─────────────────────────┘                                                 │
                                                            Artwork Request │ Cache Miss
                                                                            v
┌─────────────────────────┐        Async Callback (MPSC)        ┌─────────────────────────┐
│   Discord Rich Presence │ <────────────────────────────────── │     Artwork Worker      │
│     (Local IPC Pipe)    │                                     │ (TIDAL -> Deezer -> AM) │
└─────────────────────────┘                                     └─────────────────────────┘
```

1. **Passive Event Reception**: WinRT event handlers dispatch lightweight signals through an MPSC channel. When the user skips songs, transition flurries (e.g., brief pause/changing states) are coalesced within a 100ms settling window to avoid IPC rate-limiting and visual stuttering.
2. **Decoupled Artwork Lookup**: The main thread queries the local LRU cache. On cache hit, the cover URL is applied immediately. On cache miss, an asynchronous background worker queries the multi-provider chain without blocking media tracking.
3. **State Delivery**: State changes are compared via type-safe snapshots (`PresenceSnapshot`). Identical states are discarded, keeping Discord IPC traffic strictly to required updates and periodic 15-second clock resyncs.

---

## Privacy

Track metadata (title, artist, album) is sent exclusively to public catalog search endpoints (TIDAL, Deezer, Apple Music) to resolve public HTTPS image URLs required by Discord Rich Presence. All playback session state, timestamps, and position tracking remain strictly local to your machine.

---

## License

Released under the [MIT License](LICENSE). Inspired by Stavros Avramidis's original project. Not affiliated with or endorsed by TIDAL or Discord.
