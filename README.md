# VoxClix

VoxClix is a low-latency desktop soundboard written in Rust for Discord, Zoom, and Google Meet. It mixes your physical microphone with audio clips in real time (48000 Hz stereo) and routes the combined output through a virtual audio cable, while optionally switching and restoring the operating system default recording device automatically.

![Rust](https://img.shields.io/badge/Rust-2021-orange.svg)
![C++](https://img.shields.io/badge/C%2B%2B-20-00599C.svg)
![Platform](https://img.shields.io/badge/Platform-Windows%20%7C%20macOS%20%7C%20Linux-blue.svg)
![License](https://img.shields.io/badge/License-MIT-green.svg)

## Features

- Hybrid real-time audio mixer combining physical microphone input and soundboard playback (`.wav`, `.mp3`, `.flac`, `.ogg`) via `cpal`, `symphonia`, and lock-free `ringbuf` queues.
- Automatic OS default microphone switching (`IPolicyConfig` on Windows Core Audio, CoreAudio on macOS, `pactl` on Linux) with crash recovery (`recovery.json`) that restores your original microphone on exit or unexpected shutdown.
- Headphone sidetone monitoring (`HEAR MYSELF`) that plays only soundboard clips to your speakers or headphones so you never hear your own voice echo.
- Real-time microphone DSP effects (`Mixer & Mic FX`) including Noise Gate (threshold, attack, release), Pitch Shift, and Reverb applied strictly to the physical microphone path without gating soundboard audio.
- Soundboard workspace with instant search (`/`), custom categories, favorite pinning, per-pad volume controls, overlapping playback toggle, drag-and-drop audio import, per-pad global hotkeys, and a global Stop-All hotkey.
- Mini Player mode (`Ctrl+M` or the top-right toggle) providing a compact Always-on-Top window with a pin control, scrollable category filters, and a color pad grid with hidden scrollbars.
- Built-in Windows driver setup in Settings using native Win32 APIs (`WinHTTP`, pure-Rust `flate2` ZIP extraction with Zip-Slip checks, `WinVerifyTrust` Authenticode verification, and `ShellExecuteExW` elevation) with zero hidden PowerShell processes.
- Native Windows Installer (`.msi` via WiX v4) with embedded multi-resolution icon, `VERSIONINFO` metadata, and `asInvoker` DPI-aware application manifest.

## Architecture

### Primary Path: Hybrid Mixer and Virtual Audio Cable

```text
[Physical Microphone] ----+
                          +--> [VoxClix Mixer] --+--> [Virtual Audio Cable] --> [Discord / Zoom / Meet]
[Soundboard Clips] -------+           |          |      (Auto-set as OS
                                      |          |       default mic)
                       (Restore mic on exit)     +--> [Headphones / Speakers] (Soundboard monitor only)
```

1. When a Virtual Audio Cable is present, VoxClix starts Hybrid mode automatically and routes your physical microphone plus soundboard clips into the virtual playback endpoint (`CABLE Input` or `VoxClix Cable Input`).
2. With Auto-Switch enabled, VoxClix sets the corresponding virtual capture endpoint (`CABLE Output` or `VoxClix Cable Output`) as the OS default recording device and records the original endpoint in `recovery.json`.
3. When you turn Hybrid mode off or close the app, VoxClix restores your physical microphone as the OS default recording device.

### Optional Windows C++20 Modules

- `driver/`: Custom Windows WDM PortCls WaveRT virtual audio cable driver (`VoxClix Cable Input` and `VoxClix Cable Output`) backed by a lock-free SPSC ring buffer (`VoxClixLoopbackRing` in `driver/ring_loopback.h`), plus a user-mode verification test (`driver/test_ring_loopback.cpp`).
- `apo/`: Experimental Windows COM Audio Processing Object (`apo/voxclix_apo.cpp`) designed to inject soundboard samples directly into a physical microphone pipeline over shared memory (`Local\VoxClixApoAudioRing`).

## Tech Stack

| Layer | Implementation | Purpose |
| :--- | :--- | :--- |
| Audio I/O | `cpal` 0.15 | Low-latency native WASAPI, CoreAudio, and ALSA/PipeWire streams |
| Audio decoding | `symphonia` 0.5 | Decodes `.wav`, `.mp3`, `.flac`, and `.ogg` files into stereo PCM |
| Real-time buffers | `ringbuf` 0.4 | Lock-free audio sample transfer across real-time threads |
| Desktop UI | `eframe` / `egui` 0.31 | Soundboard grid, Mini Player, Mixer & Mic FX, Settings, and Guides |
| Global hotkeys | `global-hotkey` 0.6 | Triggers sound pads and Stop-All while VoxClix is in the background |
| OS integration | `windows` 0.58 / `coreaudio-sys` | Default mic switching, WinHTTP, WinVerifyTrust, and ShellExecuteExW |
| Windows packaging | `build.rs` + WiX v4 (`installer/`) | PE resources (`VERSIONINFO`, manifest, `.ico`) and per-user `.msi` setup |
| Optional kernel/APO | C++20 + WDK (`driver/`, `apo/`) | Custom WaveRT virtual audio driver and experimental Windows APO DLL |

## Prerequisites

### Virtual Audio Cable

- Windows: Install VB-Audio Virtual Cable directly from inside VoxClix (`Settings > Pasang Driver WHQL (1-Klik)`), or build the custom driver in `driver/` with Visual Studio 2022 and WDK 10/11.
- macOS: Install [BlackHole 2ch](https://existential.audio/blackhole/).
- Linux: Use a native PipeWire or PulseAudio virtual sink (`pactl`).

### Development Toolchain

- Rust toolchain (`rustup`, Edition 2021).
- On Windows GNU targets: `windres` (MinGW / TDM-GCC) for `build.rs` PE resource compilation; on MSVC targets: Windows SDK `rc.exe`.
- Optional for Windows `.msi` packaging: `.NET SDK` (used to run WiX Toolset v4 via `installer/build_installer.ps1`).
- Optional for `driver/` and `apo/`: Visual Studio 2022 (C++ Desktop workload), Windows SDK, Windows Driver Kit (WDK), and CMake 3.22+.

## Installation

### Windows Installer (Recommended)

Run the generated MSI package at `dist/VoxClix-Setup-0.1.0.msi`. It installs per-user into `%LOCALAPPDATA%\Programs\VoxClix\` without requiring administrator privileges, creates Start Menu and Desktop shortcuts, and registers an uninstaller in Windows Settings > Installed Apps.

User configuration and starter audio assets are stored in writable OS directories:

- Config and crash recovery: `%APPDATA%\voxclix\VoxClix\config\`
- Starter WAV assets: `%LOCALAPPDATA%\voxclix\VoxClix\data\sounds\`

### Building from Source

Always use `--release` for real-time audio mixing:

```bash
cargo test
cargo build --release
cargo run --release
```

Run the non-destructive smoke test (verifies bundled WAV decoding, DSP chain, mixer math, and read-only audio device inventory without changing your OS default mic):

```powershell
.\target\release\voxclix.exe --smoke-test
```

### Building the Windows MSI Installer

```powershell
.\installer\build_installer.ps1
```

This builds `target/release/voxclix.exe`, packages `dist/VoxClix-Setup-0.1.0.msi`, and prints SHA-256 checksums for both artifacts. An Inno Setup 6 script is also available at `installer/VoxClix.iss`.

### Code Signing (Windows Distribution)

For public distribution without Windows SmartScreen warnings, sign both the executable and MSI with a CA-issued Authenticode Code Signing certificate (OV/EV or Azure Trusted Signing) and submit the final release to Microsoft Security Intelligence (`https://www.microsoft.com/en-us/wdsi/filesubmission`):

```powershell
.\installer\build_installer.ps1 -PfxPath C:\path\to\certificate.pfx
```

For local testing on your own PC only, `installer/sign_release.ps1` also supports `-CreateLocalCert` (and `-TrustOnThisMachine` if you choose to trust your local certificate).

## Audio Routing and App Setup

1. Keep your physical speakers or headphones set as both Default Device and Default Communication Device in Windows Sound settings (`mmsys.cpl`). Do not set `CABLE Input` as your Windows playback device, or browser and call audio will become silent.
2. Open VoxClix and verify that `VOXCLIX HYBRID` is active in the bottom bar (it activates automatically when a virtual cable is detected).
3. Configure your voice or meeting app:
   - Discord: Set `Voice & Video > Input Device` to `VB-Audio Virtual Cable (CABLE Output)` or `Windows Default`. Select `Input Profile: Studio` so Echo Cancellation, Krisp Noise Suppression, and Automatic Gain Control do not cut off soundboard playback. If you use `Custom`, disable those three filters and set Input Sensitivity manually between `-60 dB` and `-75 dB`. To filter background fan noise from your physical microphone while using Studio mode, enable `MIC FX` in VoxClix and turn on `Noise Gate` under `Mixer & Mic FX`.
   - Zoom: Set `Settings > Audio > Microphone` to `Same as System` or `CABLE Output` / `VoxClix Cable Output`, and turn on `Original Sound for Musicians`.
   - Google Meet: Set `Settings > Audio > Microphone` to `Default` or `CABLE Output` / `VoxClix Cable Output`, and turn off `Noise Cancellation`.

## Troubleshooting

- Soundboard cuts out after a split second in Discord: Switch Discord `Input Profile` to `Studio`, or turn off Echo Cancellation and Krisp. If you use speakers instead of headphones with Echo Cancellation enabled, toggle `HEAR MYSELF` off in the bottom bar.
- Discord shows Error 3002 (no mic input detected): Make sure VoxClix is running with `VOXCLIX HYBRID` turned on and verify the meter in Discord Mic Test. If Discord still fails to lock the virtual endpoint, switch `Audio Subsystem` in Discord to `Legacy` and restart Discord.
- Browser or call audio cannot be heard: Open Windows Sound settings (`mmsys.cpl`) and set your physical Speakers or Headphones as both Default Device and Default Communication Device.
- Audio crackling or stutter: Run a `--release` build and match the sample rate to `48000 Hz` across your physical microphone, headphones/speakers, and virtual audio cable.
- Default microphone did not restore after a crash: Reopen VoxClix to trigger automatic recovery from `recovery.json`, or use `Pulihkan Mikrofon Asli` in Settings.

## Project Structure

```text
VoxClix/
├── Cargo.toml                  # Rust crate manifest and release profile
├── build.rs                    # Compiles assets/voxclix.rc into Windows PE resources
├── LICENSE                     # MIT license
├── README.md                   # Project documentation
├── assets/
│   ├── voxclix.ico             # Multi-resolution Windows icon (16px to 256px)
│   ├── voxclix.manifest        # Windows asInvoker, OS compatibility, and PerMonitorV2 DPI manifest
│   ├── voxclix.rc              # Windows resource script (icon, manifest, VERSIONINFO)
│   ├── voxclix-icon.png        # Runtime window/titlebar icon
│   ├── voxclix-icon.svg        # Vector icon source
│   └── sounds/                 # Bundled starter WAV sound clips
├── src/
│   ├── main.rs                 # Desktop entrypoint and --smoke-test runner
│   ├── lib.rs                  # Library module exports
│   ├── config.rs               # Atomic config/recovery storage and installed-app sound path resolution
│   ├── profile.rs              # Soundpad, category, and profile models
│   ├── hotkey.rs               # Global hotkey registration and formatting
│   ├── audio/
│   │   ├── engine.rs           # Real-time WASAPI/cpal mixer, sidetone, and telemetry
│   │   ├── decoder.rs          # Multi-format decoder (WAV, MP3, FLAC, OGG) and starter WAV generator
│   │   ├── dsp.rs              # Microphone Noise Gate, Pitch Shift, and Reverb chain
│   │   ├── device_switcher.rs  # OS default recording endpoint switcher and recovery guard
│   │   └── driver_manager.rs   # Native Win32 WHQL driver setup and custom driver store manager
│   └── ui/
│       ├── app.rs              # Soundboard, Mini Player, Mixer & Mic FX, Settings, and Guides views
│       └── theme.rs            # Palette, typography tokens, custom controls, and vector icons
├── tests/
│   └── integration_tests.rs    # End-to-end audio mixing, decoding, config, and recovery tests
├── installer/
│   ├── VoxClix.wxs             # WiX v4 native Windows MSI installer definition
│   ├── VoxClix.iss             # Optional Inno Setup 6 installer script
│   ├── LICENSE.rtf             # License text displayed in MSI wizard UI
│   ├── build_installer.ps1     # Reproducible release + MSI build script
│   └── sign_release.ps1        # Authenticode code-signing helper script
├── driver/                     # Optional Windows WDM WaveRT virtual audio cable driver (C++20 / WDK)
└── apo/                        # Optional experimental Windows COM APO module (C++20 / WDK)
```

## License

This project is licensed under the [MIT License](LICENSE).
