# Own Radio

Own Radio adds custom stations to the GTA VI in-car radio wheel. When you tune to one, the game mutes that station’s built-in audio and plays music files from a folder on your PC inside the game process (Windows Media Foundation). Nothing else opens.

**Target build:** `game_scarlett_master.exe` version **1.0.2.1** (Xbox build used on PC runners such as LarpCity).

## Requirements

- Windows 10 or 11, with the Microsoft Visual C++ x64 runtime used by the runner. No other mod is required.
- GTA VI running as above (other game versions are rejected; the mod stays off).
- Music you are allowed to play locally (see [Music files](#music-files)).
- For install via proxy: a runner that loads `xinput1_4.dll` from the game folder. Own Radio cannot run at the same time as another mod that replaces the same DLL (for example VISE).

## Installation

1. Build or obtain `xinput1_4.dll` (see [Build from source](#build-from-source)).
2. Copy **`xinput1_4.dll`** into the same folder as the game launcher (for example, beside `larp.exe`). The loader must pick up this name; renaming the file to something else disables XInput forwarding and is not supported for normal play.
3. Copy **`own_radio.ini`** next to the DLL (same folder). On first start, if the INI is missing, the mod creates one from its built-in defaults.
4. Put audio files in your [music folder](#music-files), or set `folder` in the INI.
5. (Optional) Put **`logo.png`** next to the DLL, or set `logo_file` in the INI. See [Station name and logo](#station-name-and-logo).
6. Start the game, enter a vehicle, and select **CLAUDE RADIO FM** (or the name you set) on the radio wheel.

## Music files

- **Default folder:** `%USERPROFILE%\Music` if `folder` in the INI is empty.
- **Formats:** MP3, M4A, AAC, FLAC, WAV, WMA, and MP4 audio. Files are found recursively in subfolders.
- **DRM:** Streams and downloads from Apple Music, Spotify, Deezer, and similar services are usually protected and will not play.
- **Track labels on screen:** Title and artist tags take priority. Missing fields use the filename. Set `filename_order = artist-title` for names like `Artist - Title.ext`. The default is `title-artist`. A filename without a separator supplies the title. Track labels use typographic apostrophes where the source contains an apostrophe.

## Settings

Edit `own_radio.ini` next to `xinput1_4.dll`. Restart the game after changes.

A commented example ships in the release folder. Use one `[station.N]` section per station, where `N` is a positive integer. Sections are loaded in numeric order. Set global hotkeys under `[general]`. The flat 1.0.0 format, including `station_name`, still works when there are no numbered station sections.

Boolean keys accept `on`, `off`, `yes`, `no`, `true`, `false`, or `1` / `0`.

| Key | Purpose |
| --- | --- |
| `folder` | Music directory; empty = Windows Music folder |
| `shuffle` | Random play order when on |
| `volume` | Your music volume, 0–100 |
| `filename_order` | `title-artist` (default) or `artist-title` for untagged files |
| `key_next`, `key_previous` | Keys to skip tracks while tuned in and the game is focused |
| `name` | Label on the radio wheel |
| `logo_file` | PNG path (relative to the DLL folder or absolute) |

## Station name and logo

- **Name:** Set `name` in each station section. The name is limited to 96 UTF-8 bytes. Only use characters you expect the game UI to show; the mod normalizes some Unicode quotes to `'`.
- **Custom logo:** PNG, 8 bits per channel (RGB or RGBA). Size 1×1 up to 2048×2048; the mod downsamples to 256×256. Maximum file size 20 MiB. Indexed-color PNGs are not supported.
- **Placement:** Default file name `logo.png` in the DLL folder, or another path in `logo_file`. The test build accepts separate PNGs for the first three stations. Stations two and three borrow the AfroBank FM and Gloriana Blues Radio textures, so their PNGs also appear on those stock stations. The third donor key still needs in-game verification. Stations four and above share the first logo.
- **Fallback:** An empty `logo_file` looks for `logo.png` next to the DLL. The first station uses the embedded logo if its PNG is missing or invalid. The second and third keep their stock donor images if their PNG is missing, invalid, or uses the same path as the first station.

## Controls

While Own Radio is selected, the in-game radio volume for that station is forced to 0 so only your files are heard. With the game window in the foreground:

- **Next track:** `key_next` (default Page Up)
- **Previous track:** `key_previous` (default Page Down)

Switching custom stations pauses the previous playlist and plays or resumes the selected one. Turning the radio off or exiting the vehicle pauses the current station.

## In-game checks

1. Configure two stations with distinct names, folders, volumes and track tags. Enter a vehicle and confirm both names appear next to the stock stations.
2. Tune to the first station, skip a track, then tune to the second. Verify the second station's tracks, volume and metadata. Switch back and check that the first station resumes its track without overlapping audio.
3. Switch to a stock station, turn off the radio, and exit the vehicle while tuned to a custom station. Check that local music stops each time and stock audio returns when selected.
4. Restart with an unmodified flat 1.0.0 INI. Confirm that its station, shortcuts and PNG still work. Repeat with a missing PNG to check the built-in logo.
5. Check `own_radio.log` for capacity messages if the INI requests more stations than there are free entries.

## Uninstall

1. Close the game.
2. Delete `xinput1_4.dll`, `own_radio.ini`, and `own_radio.log` from the game folder.
3. Delete optional `logo.png` (or any custom `logo_file` you added).
4. Your music files in `Music` or `folder` are untouched.

If you use a backup of the original `xinput1_4.dll`, restore it only if your runner needs the stock XInput proxy again.

## Troubleshooting

**Log file:** `own_radio.log` in the same folder as the DLL. Each line is timestamped. The log is truncated automatically when it grows past about 1 MiB.

| Log message (typical) | What to do |
| --- | --- |
| `game NOT found within five minutes` | Wrong executable or game version; need 1.0.2.1 Xbox build. |
| `the game's code never looked as this build has it` | Game updated; mod needs a new build for that version. |
| `another copy of Own Radio is already running` | Only one injected copy per game process. |
| `logo: custom PNG rejected` | Fix PNG format/size or remove the file to use the embedded logo. |
| `XInput: System32 xinput1_4.dll unavailable` | Repair the Windows XInput runtime or remove the proxy. |
| `settings: could not read own_radio.ini` | Fix permissions or syntax; mod falls back to defaults until the file is valid. |

**Crash:** Close the game and move `xinput1_4.dll` out of the game folder. Keep `own_radio.log` and your game build number for a bug report.

**After a game update:** Reinstall only helps if the mod was rebuilt for the new `game_scarlett_master.exe`. Until then, expect the mod to disable itself safely. Keep your INI and music folder; check the project for an updated release.

**No music:** Confirm `folder` points at files with supported extensions, `volume` is not 0, and you are tuned to CLAUDE RADIO FM in a vehicle with radio on.

**Wheel name empty:** See log for `name:` lines; WKTT must be present for the mod to clone its text object (first-time setup).

## Build from source

Requirements: [Rust](https://rustup.rs/) toolchain, the x64 MSVC target and Visual Studio Build Tools with the Windows SDK.

```text
cargo build --release
```

Output: `target\release\own_radio.dll`. Copy and rename to `xinput1_4.dll` next to the game launcher. Copy `own_radio.ini` from `release/` beside it.

The release profile builds an optimized DLL without debug information. For distribution, also remap local paths stored in panic locations. Run this in PowerShell from the source directory:

```powershell
$cargoPath = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE ".cargo" }
$env:CARGO_ENCODED_RUSTFLAGS = @("--remap-path-prefix=$( (Get-Location).Path )=.", "--remap-path-prefix=$cargoPath=/cargo") -join [char]31
cargo build --locked --release
Remove-Item Env:CARGO_ENCODED_RUSTFLAGS
```

## Known limitations

- Tied to **GTA VI 1.0.2.1** (`game_scarlett_master.exe`); other patches or platforms are unsupported.
- Custom stations are cloned from WKTT and occupy new slots. Excess stations are skipped and logged when the station or info table reaches its bound. The 256-entry inline station table includes the game's hidden stations.
- Logo replacement must hook DirectStorage before the game creates its factory; slow disks or heavy mods that delay startup can rarely win the race (see log).
- Hotkeys only work when the game is the foreground window.
- GPL-3.0-or-later; hook code derives from Mandy Love / Darner `callhook`.

## Licence

GPL-3.0-or-later. See `LICENSE` and the matching source archive supplied with this build.