<div align="center">

<img src="assets/icon.svg" width="104" alt="RustMoments logo">

# RustMoments

**A lightweight game clip recorder for Windows, written in Rust.**<br>
Play as usual, press a key when something great happens, and the last moments are already saved.

[![Latest release](https://img.shields.io/github/v/release/LeBlach/RustMoments?style=flat-square&color=E11D37&label=release)](https://github.com/LeBlach/RustMoments/releases/latest)
![Windows 10 and 11](https://img.shields.io/badge/Windows-10%20%7C%2011-2b2d31?style=flat-square)
![Made with Rust](https://img.shields.io/badge/made%20with-Rust-2b2d31?style=flat-square)

### [Download for Windows](https://github.com/LeBlach/RustMoments/releases/latest/download/RustMoments-Setup.exe)

[Features](#features) · [Getting started](#getting-started) · [Shortcuts](#shortcuts) · [FAQ](#faq) · [Building](#building-from-source)

<br>

<img src="assets/readme/library.webp" width="920" alt="The clip library">

</div>

## This fork

A fork of [LeBlach/RustMoments](https://github.com/LeBlach/RustMoments) with a few additions. The download links on this page lead to the original, which does not have them; to get them, build this repository from source. Updates are looked up in this repository too, so the original never replaces it.

- **SteelSeries mouse settings.** DPI levels, polling rate and lighting for the Aerox 3 Wireless, without SteelSeries GG. Works over the 2.4 GHz receiver or a cable, not Bluetooth. Nothing is sent while GG is running. The protocol comes from [rivalcfg](https://github.com/flozz/rivalcfg).
- **Stretched 16:9 clips.** Playing full screen at a narrow resolution such as 4:3 is recorded the way it looks on screen. Existing narrow clips can be converted from the right-click menu or automatically; the originals stay.
- **Desktop recording switch**, with an option to turn it on every time the app opens, even if capture was paused.

## Why RustMoments

- **Light on your PC.** Video is compressed by the graphics card's dedicated encoder, and capture stops completely when no game is running.
- **No account, no cloud.** Clips are plain MP4 files in your own Videos folder.
- **Everything in one place.** Record, trim, build a montage and share, without opening another program.

## Features

|  |  |
| :---: | :---: |
| <img src="assets/readme/editor.webp" alt="Clip editor"><br>**Editor** with separate game, chat and microphone tracks | <img src="assets/readme/montage.webp" alt="Montage maker"><br>**Montage** built from your best moments |
| <img src="assets/readme/auto-clip.webp" alt="Automatic clip settings"><br>**Automatic clips** when you laugh or shout | <img src="assets/readme/select.webp" alt="Selecting several clips"><br>**Select many clips** to delete or combine at once |

### Record

- Detects games on its own, or captures the whole screen on the monitor you choose.
- Saves the last 10 seconds to 10 minutes with one key. A second key starts and stops a longer recording.
- Keeps recording when you Alt+Tab; the picture holds the last game frame while the sound continues.
- H.264 or HEVC, with adjustable resolution, frame rate and bitrate.

### Automatic clips

- Recognizes real laughter and shouting, and is tuned to ignore talking and whistling. It works in every game.
- Listens to you, your voice chat, or both. The audio is analyzed on your PC and never leaves it.
- After you close a game, a summary shows the clips from that session. Keep, delete, share or turn them into a montage.

### Edit

- Trim, split, cut out the middle, add text, and switch to formats such as 9:16.
- Add one of 23 sound effects, such as an air horn, a sad trombone or a record scratch, or bring your own sound file.
- Change a voice to high, deep or robot, separately for your microphone and the voice chat.
- Add meme text at the top and bottom with one click.
- Cut the gaps with one click: keep talking and action, or only the talking. You can undo it or adjust every cut.
- Turn game, chat and microphone sound up or down separately, even after recording.
- Cover anything you do not want to show with a picture or a solid box.
- The original file is never changed.

### Montage

- **Best of the week:** one click picks the best clips of the last 7 days, based on your favorites, shares, laughter and action, and puts them together.
- Pick some clips and RustMoments finds the most active moments and puts them together.
- Watch the result live before saving. Reorder, replace or remove any scene.
- Add your own music, and the cuts follow the beat.

### Share and organize

- Shrinks a clip to the size you choose, then copies it for Discord or sends it straight to a channel through a webhook.
- Filter by game, search, mark favorites, and delete several clips in one go.
- Imports SteelSeries Moments clips with their games, dates, trims and volume settings. The originals stay untouched.

## Getting started

1. Download and run **[RustMoments-Setup.exe](https://github.com/LeBlach/RustMoments/releases/latest/download/RustMoments-Setup.exe)**. Administrator rights are not needed.
2. Start a game.
3. Press <kbd>Alt</kbd> + <kbd>F10</kbd> when something happens. The clip appears in the RustMoments window.

**Requirements:** Windows 10 version 2004 or newer, and a graphics card with a hardware video encoder.

> [!NOTE]
> RustMoments is not digitally signed, so Windows may show a "Windows protected your PC" message the first time you open it. The app opens in English; Turkish is available in **General → Language**.

## Shortcuts

| Where | Keys | Action |
| --- | --- | --- |
| In game | <kbd>Alt</kbd> + <kbd>F10</kbd> | Save the last moments as a clip |
| In game | <kbd>Alt</kbd> + <kbd>F9</kbd> | Start or stop a manual recording |
| Library | <kbd>Ctrl</kbd> + click | Select a clip |
| Library | <kbd>Shift</kbd> + click | While selecting: add every clip in between |
| Library | <kbd>Delete</kbd> | Delete the selected clips (asks first) |
| Editor | <kbd>Space</kbd> | Play or pause |
| Editor | <kbd>S</kbd>, <kbd>Delete</kbd> | Split, remove the selected part |
| Editor | <kbd>Ctrl</kbd> + <kbd>Z</kbd>, <kbd>Ctrl</kbd> + <kbd>Y</kbd> | Undo, redo |

<details>
<summary>More editor shortcuts</summary>

| Keys | Action |
| --- | --- |
| <kbd>Page Up</kbd>, <kbd>Page Down</kbd> | Previous or next clip |
| <kbd>↑</kbd>, <kbd>↓</kbd>, <kbd>M</kbd> | Playback volume, mute |
| <kbd>F</kbd> | Full screen |
| <kbd>Esc</kbd> | Close the clip |

</details>

The in-game keys can be changed in the settings. A key for switching between game and full-screen capture can be assigned there too.

## FAQ

<details>
<summary><b>Where are my clips?</b></summary>

In `Videos\RustMoments`, sorted into one folder per game. Settings and logs are in `%APPDATA%\RustMoments`.
</details>

<details>
<summary><b>Does it keep running when I close the window?</b></summary>

Yes, recording continues from the icon next to the clock. A white dot on the icon means it is recording. Right-click the icon to quit.
It starts with Windows by default, which you can turn off in the settings.
</details>

<details>
<summary><b>How do updates work?</b></summary>

RustMoments looks for a new release here on GitHub when it starts and every six hours. It checks the SHA-256 hash of the download, then installs it while no game is running. Automatic updates can be turned off.
</details>

<details>
<summary><b>Which sound tracks does a clip have?</b></summary>

Four: a mix that every player can play, plus separate tracks for the game, voice chat (Discord, TeamSpeak, Mumble) and your microphone.
</details>

## Building from source

You need a recent stable [Rust](https://rustup.rs) toolchain on Windows.

```powershell
git clone https://github.com/LeBlach/RustMoments.git
cd RustMoments
cargo build --release
cargo test --lib
```

| Path | Contents |
| --- | --- |
| `src/engine` | Screen and sound capture, encoding, replay buffer, reaction detection |
| `src/media` | MP4 reading and writing, export, montage |
| `src/daemon` | Background service, game detection, notifications |
| `src/ui` | The app window |

<details>
<summary>Packaging and releasing</summary>

- `paketle.ps1` builds `RustMoments.exe` and the `RustMoments-Setup.exe` installer.
- `yayinla.ps1` publishes the version in `Cargo.toml` as a GitHub release.
- `cargo build --profile fast --features uitest` builds a version that automated interface tests can control.
</details>

## Credits

Laughter and shouting are recognized with a reduced version of Google's [YAMNet](https://github.com/tensorflow/models/tree/master/research/audioset/yamnet) model (Apache 2.0, [license text](assets/YAMNET-LICENSE.txt)).

The built-in sound effects are CC0 recordings from Freesound and BigSoundBank ([sources](assets/sesler/SOURCES.md)).

RustMoments is an independent project. It is not affiliated with or endorsed by SteelSeries or Discord. All trademarks belong to their owners.
