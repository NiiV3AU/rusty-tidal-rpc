# Rusty TIDAL RPC

**Shows the song you are playing in TIDAL on your Discord profile**, with album cover, progress bar and a button to open it in TIDAL. A small, free app for Windows that sits quietly next to the clock.

![Preview: a Discord profile showing the current song next to the app's settings window](assets/preview.png)

<sub>Left: illustration of the Discord profile. Right: the settings window. Song and artist are made up.</sub>

## Get started

You need Windows 10 (version 1809 or newer) or 11, the [TIDAL desktop app](https://tidal.com/download) and the Discord desktop app. The web players do not work.

1. **Download** `rusty-tidal-rpc-windows-x64.exe` from the [latest release](https://github.com/NiiV3AU/rusty-tidal-rpc/releases/latest) and put it in a folder where it can stay. There is nothing to install.
2. **Start it.** The settings window opens on the first start. Turn on **Start with Windows** if you like.
3. **Play a song in TIDAL.** It appears on your Discord profile within a few seconds.

> [!NOTE]
> Windows may warn about an unknown publisher because the app is not signed. If you downloaded it from the release page above, choose **More info → Run anyway**. You can also [check the file first](#check-the-download).

## Everyday use

The app lives in the tray next to the clock. If you cannot see it, click the small arrow **^** there.

- **Left-click** the icon to open the settings.
- **Right-click** it to turn the Discord display on or off, or to quit.
- **Point at it** to see what it is doing right now.

| Icon dot | Meaning |
|---|---|
| 🟦 Turquoise | Your song is shown on Discord |
| 🟧 Orange | Paused |
| 🟥 Red | Discord is not running or not reachable yet |
| ⬜ Gray | Discord display is turned off |
| No dot | Nothing is playing in TIDAL |

## Settings

Point at a setting to see a short explanation at the bottom of the window. Changes apply immediately.

| Setting | What it does |
|---|---|
| **Discord Presence** | Shows or hides your music on Discord |
| **Start with Windows** | Starts the app when you sign in |
| **When Paused** | Keep showing the song, hide it after 5 minutes, or hide it at once |
| **Status Line** | What follows "Listening to" under your name: song, artist or TIDAL |
| **TIDAL Links** | Adds a "Listen on TIDAL" button, makes title and cover clickable, both or neither |
| **Progress Bar** | Shows how far the song has played |
| **Country** | Only needed if covers from the wrong country show up |
| **Album Covers** | Where covers are searched, and in which order |

### Better covers and direct links (optional)

Without any setup, covers come from Deezer and Apple Music, and links open a TIDAL search. With your own TIDAL developer key, you get TIDAL's own covers and links straight to the song:

1. Sign in to the [TIDAL developer dashboard](https://developer.tidal.com/dashboard) with your TIDAL account and create an app. The name does not matter, and no other options are needed.
2. Copy the **Client ID** and paste it into **TIDAL Client ID** in the settings (`Ctrl+V`, then `Enter`).
3. Do the same with the **Client Secret**. It is stored encrypted and never shown again.

Do not share the Client Secret. TIDAL's [developer terms](https://developer.tidal.com/documentation/guidelines/guidelines-developer-terms) allow non-commercial use only.

## Update or remove

**Update:** Download the new version and start it. It replaces the running one, keeps your settings, and **Start with Windows** switches to the new file. You can then delete the old file.

**Remove:** Turn off **Start with Windows**, quit the app and delete the file. To erase your settings as well, delete the registry key `HKEY_CURRENT_USER\Software\rusty-tidal-rpc` and the folder `%LOCALAPPDATA%\rusty-tidal-rpc`.

## Something is not working?

<details>
<summary><b>Nothing shows up on Discord</b></summary>

- Use the desktop apps of TIDAL and Discord, not the websites.
- Check in Discord's settings, under **Activity Privacy**, that sharing your activity is turned on.
- Look at the dot on the tray icon. Red means that Discord is not reachable; the app keeps trying on its own.
</details>

<details>
<summary><b>I cannot see the "Listen on TIDAL" button</b></summary>

Discord hides the button on your own profile. Other people can see it.
</details>

<details>
<summary><b>The cover is missing or wrong</b></summary>

Not every song is found. Point at the status in the top right corner of the settings window to see why. A [TIDAL developer key](#better-covers-and-direct-links-optional) gives the best results.
</details>

<details>
<summary><b>It does not start with Windows although it is turned on</b></summary>

Open the Windows Task Manager, go to **Startup apps** and check that the app is not disabled there.
</details>

<details>
<summary><b>I want to report a problem</b></summary>

Turn on **Troubleshooting Log**, repeat what went wrong, and [open an issue](https://github.com/NiiV3AU/rusty-tidal-rpc/issues) with the file `%LOCALAPPDATA%\rusty-tidal-rpc\diagnostics.log`. It contains the songs you played while it was on, so look through it first. The log never grows beyond about half a megabyte.
</details>

## Your privacy

- **No tracking.** The app has no accounts, ads or statistics. Settings and logs stay on your PC.
- **Discord** receives title, artist, album, cover, links and playback position. Your Discord privacy settings decide who sees them.
- **TIDAL, Deezer and Apple Music** receive title, artist and album to find the cover, but only if they are turned on in the settings. TIDAL and Apple Music also get your two-letter country code.
- **Your TIDAL key** is only sent to TIDAL.

## For the technically curious

The app is written in Rust and uses Windows' own components instead of a browser engine. See [how it works](docs/ARCHITECTURE.md) and the [changelog](CHANGELOG.md).

<details>
<summary><b id="check-the-download">Check the download</b></summary>

```powershell
Get-FileHash .\rusty-tidal-rpc-windows-x64.exe -Algorithm SHA256
Get-Content .\rusty-tidal-rpc-windows-x64.exe.sha256
# Optional, with the GitHub CLI:
gh attestation verify .\rusty-tidal-rpc-windows-x64.exe --repo NiiV3AU/rusty-tidal-rpc
```

Both hashes must match. The `.sha256` file is on the release page, together with the license texts.
</details>

<details>
<summary><b>Build it yourself</b></summary>

Requires Rust 1.88 or newer and the Windows SDK (`rc.exe`).

```powershell
git clone https://github.com/NiiV3AU/rusty-tidal-rpc.git
cd rusty-tidal-rpc
cargo build --release --locked
.\target\release\rusty-tidal-rpc.exe
```
</details>

<details>
<summary><b>Use your own Discord application</b></summary>

The app uses its own Discord application (`1587273421790908549`). To show a different name and icon, create one in the [Discord Developer Portal](https://discord.com/developers/applications) and enter its ID under **Discord App ID**. Also upload the Rich Presence art assets `tidal`, `play` and `pause` there. Leave the field empty to go back to the default.

For a single start, set the environment variable `TIDAL_RPC_DISCORD_APP_ID` instead. It only applies while the field is empty and needs no art assets.
</details>

## License

[MIT](LICENSE). Forked from [Kaiddd/tidal-rpc-rust](https://github.com/Kaiddd/tidal-rpc-rust), originally based on work by Stavros Avramidis. This is an unofficial project, not affiliated with or endorsed by TIDAL or Discord.
