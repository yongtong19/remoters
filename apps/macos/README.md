# Remote.rs Native macOS Shell (`apps/macos`)

Native SwiftUI + AppKit desktop client for Remote.rs backed by `crates/desktop-ffi` (`REMOTERS_DESKTOP_ABI_VERSION = 1`).

## Architecture
- **Zero-drop 120Hz/144Hz/360Hz Video Pipeline (`Video/VideoDisplayView.swift`)**:
  - Wired directly to `RemotersEngineConfig.video_wake_callback`, enqueuing `CVPixelBuffer` frames on a dedicated `.userInteractive` serial GCD queue (`AVSampleBufferDisplayLayer.sampleBufferRenderer`) completely outside `MainActor`, SwiftUI `body` diffing, and `NSEventTrackingRunLoopMode`.
  - Caches `CMVideoFormatDescription` across identical `(width, height, pixelFormat, isHdr)` frames.
  - Tags 8-bit SDR NV12 (`420f`/`420v`) frames with ITU-R BT.709 primaries + sRGB transfer (`1-13-1`) and preserves 10-bit PQ (`ST.2084` / `BT.2020`) attachments for Mini-LED XDR displays.
- **Native Borderless Coherence Projection (`Video/CoherenceWindowManager.swift`)**:
  - Projects remote top-level and child/popup windows into borderless `NSWindow`s using `NSWindow.performDrag(with:)` and hardware crop `AVSampleBufferDisplayLayer`s sharing the single zero-copy `CVPixelBuffer`.
- **Native Input, IME & High-Rate Drag (`Video/RemoteInputView.swift`)**:
  - `NSTextInputClient` IME text commit, `Cmd ↔ Ctrl` remapping for Windows/Linux hosts, local hotkeys (`⌘⇧C`, `⌘⇧R`, `⌘⇧S`, `⌃⌥⎋`, `⌃⌥H`), drag-and-drop file transfer, and `NSEvent.isMouseCoalescingEnabled = false` during active drag/control.
- **SwiftUI + AppKit HIG Views**:
  - Home/Devices/Connect/Share/Sidecar & Soft KVM/Account/Settings, Session view with reorganized Control Center popover, Replay DVR scrubber & saved clip toast, Transfer progress & Large Clipboard prompt, Coherence bar & launcher, Approval modal, Update popover, Light & Dark modes, English & Simplified Chinese (`zh-CN`).

## Building & Testing on macOS
```bash
# Standalone SwiftPM build & unit tests (stub FFI)
swift build --package-path apps/macos
swift test --package-path apps/macos

# Full linked build & signed .app packaging against crates/desktop-ffi
./scripts/package-macos-native.sh
```

## Visual Fixture Mode
```bash
RemotersApp --ui-fixture session-transfer --theme dark --lang en --screenshot-out /tmp/session-dark.png
RemotersApp --ui-fixture home --theme light --lang zh-CN --screenshot-out /tmp/home-light-zh.png
```
