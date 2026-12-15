# Changelog

Custom changes to Margin, based on upstream v0.8.1.

## v0.8.1-custom.1

### Added

- Unified minimalist volume and brightness HUD.
- Spring-based animation inspired by Material 3.
- High-resolution frame scheduling targeting 120 FPS.
- Double-buffered level indicator rendering.
- Native Windows Core Audio volume control.
- Dedicated asynchronous audio worker.
- Optional HUD and audio profiling.
- Regression tests for spring motion and audio processing.

### Changed

- Volume gestures no longer use the native Windows flyout.
- HUD geometry is updated only when necessary.
- Consecutive audio commands in the same direction can
  be combined.

### Fixed

- Zero-volume gestures now enable system mute.
- Increasing volume from zero restores sound.
- Slow Core Audio mute operations no longer block
  HUD frame updates.

### Validation

- 110 automated tests passed.
- 3 hardware or registry tests ignored.
- Tested on a Windows 11 x64 laptop.

### Distribution

- Windows x64 release.
- Unsigned executable.
- Original MIT license retained.
- No new third-party dependencies.
