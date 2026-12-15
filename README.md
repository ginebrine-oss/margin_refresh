<p align="center">
  <img src="docs/images/logo.png" alt="Margin logo" width="104">
</p>

<h1 align="center">Margin Refresh</h1>

<p align="center">
  <strong>Minimal interface. Fluid motion. Native performance.</strong>
</p>

<p align="center">
  A Windows-focused fork of
  <a href="https://github.com/arxhr007/margin">Margin</a>,
  with a refined on-screen display and high-refresh spring animations.
</p>

<p align="center">
  <img alt="Windows x64" src="https://img.shields.io/badge/Windows-x64-0078D4?style=flat-square">
  <img alt="Built with Rust" src="https://img.shields.io/badge/Rust-native-dea584?style=flat-square">
  <img alt="MIT License" src="https://img.shields.io/badge/license-MIT-777777?style=flat-square">
  <a href="https://github.com/ginebrine-oss/margin_refresh/actions/workflows/build.yml">
    <img alt="Build and test" src="https://github.com/ginebrine-oss/margin_refresh/actions/workflows/build.yml/badge.svg">
  </a>
</p>

<p align="center">
  <a href="https://github.com/ginebrine-oss/margin_refresh/releases"><strong>Download</strong></a>
  &nbsp;·&nbsp;
  <a href="#features">Features</a>
  &nbsp;·&nbsp;
  <a href="#installation">Installation</a>
  &nbsp;·&nbsp;
  <a href="#build-from-source">Build from source</a>
</p>

<p align="center">
  <img src="docs/images/hud-closeup.gif" alt="Animated close-up of the Margin Refresh HUD" width="720">
</p>

<p align="center">
  <sub>Minimalist HUD. Fluid spring motion.</sub>
</p>

---

<p align="center">
  <strong>120 Hz</strong> HUD updates
  &nbsp;·&nbsp;
  <strong>629.5 KiB</strong> executable
  &nbsp;·&nbsp;
  <strong>0</strong> new third-party dependencies
</p>

## Overview

Margin turns the edges and corners of a laptop touchpad into
configurable controls for volume, brightness, scrolling,
media seeking, application switching and custom shortcuts.

Margin Refresh focuses on the Windows visual experience:
a smaller, cleaner HUD, fluid motion and responsive audio
control, while retaining the original gesture engine.

<p align="center">
  <img src="docs/images/hud-full.gif" alt="Margin Refresh HUD in everyday Windows desktop use" width="760">
</p>

<p align="center">
  <sub>The HUD in its real desktop context.</sub>
</p>

## Features

| Feature | Description |
| --- | --- |
| **Minimalist HUD** | A compact, rounded indicator without labels, icons or percentages. |
| **Unified appearance** | Volume and brightness use the same on-screen indicator. |
| **Spring animation** | Material 3-inspired spatial motion with velocity-preserving retargeting. |
| **120 Hz updates** | High-resolution frame scheduling with missed-frame handling. |
| **Asynchronous Core Audio** | Volume and mute operations execute outside the GUI thread. |
| **Native mute behavior** | Reaching zero volume enables mute; increasing volume restores sound. |
| **Lightweight architecture** | Native Rust and Win32, with no new third-party dependencies. |

### Original Margin features

- Configurable touchpad edges and corners.
- Split-edge controls.
- Custom keyboard shortcuts.
- Per-application gesture profiles on Windows.
- Optional full-screen application exclusion.
- Existing settings compatibility.

<p align="center">
  <img src="docs/images/settings.png" alt="Margin settings interface" width="720">
</p>

<p align="center">
  <sub>The inherited Margin settings interface.</sub>
</p>

## Technical details

| Parameter | Value |
| --- | --- |
| HUD size | 280 x 28 logical px |
| Progress track | 240 x 6 logical px |
| Window opacity | Approximately 94% |
| Target update rate | 120 Hz |
| Spring stiffness | 800 |
| Spring damping ratio | 0.6 |
| Rendering | Double-buffered Win32 GDI |
| Volume control | Windows Core Audio |
| Brightness control | Windows WMI |
| Executable size | 644,608 bytes (629.5 KiB) |

### Frame pacing

During development, synchronous mute operations were found
to block the GUI thread for approximately 175-183 ms.

Moving Core Audio operations to a dedicated worker thread
allowed HUD updates to continue during these operations.

| Measured HUD update intervals during mute transitions | Before | After |
| --- | ---: | ---: |
| Maximum observed interval in sampled sessions | 193.28 ms | 10.05 ms |

These are development measurements from a single Windows
11 laptop, not universal performance guarantees.

HUD update frequency is measured in the GUI thread and
does not represent independently verified display
presentation timing.

## Installation

### Requirements

- Windows x64.
- A Windows Precision Touchpad.
- A compatible internal display for brightness control.

The custom build has been tested on Windows 11.
Windows 10 compatibility has not been independently
verified for this fork.

### Manual installation

1. Download the Windows x64 ZIP archive from
   [Releases](https://github.com/ginebrine-oss/margin_refresh/releases).
2. Compare its SHA-256 checksum with the published checksum.
3. Extract the archive to a permanent folder.
4. Close any existing Margin instance.
5. Run `margin.exe`.

The program runs in the notification area. Open its tray
icon to configure gestures and enable startup with Windows.

Administrator privileges are not required for normal use.

> **Code signing:** Custom release binaries are currently
> unsigned. Verify the checksum and review the source if
> needed before running the executable.

### Existing Margin installations

Margin Refresh uses the same settings file as upstream:

```text
%APPDATA%\Margin\settings.json
```

Existing gesture configurations are retained. Back up
this file before switching between versions.

Do not run the original and custom versions simultaneously.

For installation details and gesture configuration, see
the [original Margin documentation](https://github.com/arxhr007/margin/blob/5a2ba2331ad4317f24f0ba8d22cce8825b91fe38/README.md).

Use this fork's release page rather than upstream
installation commands when installing Margin Refresh.

## Build from source

Install:

- [Rust](https://rustup.rs/) with the MSVC toolchain.
- Visual Studio Build Tools with the C++ workload
  and Windows SDK.

```powershell
git clone https://github.com/ginebrine-oss/margin_refresh.git
cd margin_refresh

cargo build --release --locked
cargo test --locked
```

The executable is generated at:

```text
target\release\margin.exe
```

Development validation: 110 automated tests passed,
with 3 hardware or registry tests ignored.

## Diagnostics

Optional development profiling is available:

```powershell
$env:MARGIN_HUD_PROFILE = '1'
$env:MARGIN_AUDIO_PROFILE = '1'

.\target\release\margin.exe
```

Diagnostic messages are written to:

```text
%APPDATA%\Margin\margin.log
```

Profiling is disabled by default.

## Scope

This fork focuses on Windows HUD rendering, animation
and audio control. The inherited Linux implementation
remains in the source tree, but custom Linux binaries
are not currently distributed.

The original project remains available at
[arxhr007/margin](https://github.com/arxhr007/margin).

## Credits

Margin Refresh is based on Margin v0.8.1 by
[arxhr007](https://github.com/arxhr007) and the
Margin contributors.

The original gesture engine, settings interface,
touchpad integration and project artwork are
retained from upstream.

Custom Windows modifications are maintained by
[ginebrine-oss](https://github.com/ginebrine-oss).

See [CHANGELOG.md](CHANGELOG.md) for the custom changes.

### AI-assisted development

<table>
  <tr>
    <td width="100" align="center" valign="middle">
      <a href="https://openai.com/">
        <picture>
          <source media="(prefers-color-scheme: dark)" srcset="docs/images/openai-white.svg">
          <source media="(prefers-color-scheme: light)" srcset="docs/images/openai-black.svg">
          <img src="docs/images/openai-black.svg" alt="OpenAI Blossom" width="56">
        </picture>
      </a>
    </td>
    <td valign="middle">
      <strong>GPT-6.2 Astra</strong>
      <br>
      <sub>OpenAI &middot; High reasoning effort</sub>
      <br><br>
      Developed through human&ndash;AI collaboration, with AI assistance in software architecture, implementation, animation design, performance optimization, debugging and documentation.
      <br><br>
      Human-directed development, real-device testing and release validation by <a href="https://github.com/ginebrine-oss">ginebrine-oss</a>.
      <br><br>
      <sub>Independent open-source project. Not affiliated with or endorsed by OpenAI. The OpenAI logo is a trademark of OpenAI.</sub>
    </td>
  </tr>
</table>

## License

MIT License. See [LICENSE](LICENSE).

Original copyright (c) 2026 Margin contributors.
