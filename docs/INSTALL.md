# Installing Remote.rs

Pre-built packages and local packaging scripts are provided for macOS, Windows, Ubuntu/Debian, and Android. All packaging outputs are written to `dist/` alongside a `.sha256` checksum.

> **Building from source:** Desktop and server crates embed `web/dist/`, which is generated at build time (not committed to git). Before running `cargo build` or any local packaging script on a fresh checkout, build the web frontend once:
>
> ```sh
> cd web && npm ci && npm run build
> ```

---

## macOS (Apple Silicon / Intel, macOS 14+)

### Option A: Drag-and-drop `.dmg`

1. Open `Remote.rs-<version>-macos-arm64.dmg`.
2. Drag **Remote.rs.app** onto **Applications**.
3. Open **Remote.rs** from Applications.
4. When hosting (sharing your Mac screen), grant **Screen Recording** and **Accessibility** in **System Settings → Privacy & Security**.

### Option B: Build & install locally in one command

```sh
bash scripts/install-macos.sh --open
```

Useful flags:

- `--skip-build` — reuse an existing `target/release/remoters` binary.
- `--restart` — quit a running `Remote.rs`, reinstall, and reopen it.
- `--refresh-dock` — restart the Dock if macOS caches an older icon.

`scripts/install-macos.sh` delegates signing to `scripts/package-macos-app.sh`, which uses a persistent local signing certificate (`Remote.rs Local Sign`) so **Screen Recording** and **Accessibility** permissions survive across rebuilds.

To build a `.dmg` locally:

```sh
bash scripts/package-macos-dmg.sh            # builds release + creates dist/Remote.rs-<ver>-macos-arm64.dmg
bash scripts/package-macos-dmg.sh --skip-build --finder-layout  # reuse binary and lay out Finder window
```

---

## Windows (Windows 10 1903+ x64)

### Option A: Setup `.exe` (Inno Setup)

Run `Remote.rs-Setup-<version>-x64.exe`.

- Installs machine-wide to `%ProgramFiles%\Remote.rs` by default, or select **Install for me only** (`%LOCALAPPDATA%\Programs\Remote.rs`) without administrator privileges.
- Bundles and installs the [SudoVDA](https://github.com/SudoMaker/SudoVDA) virtual display driver by default during machine-wide setup (skipped automatically if already installed and healthy; optional during uninstall) for headless hosting and adaptive viewer resolution.
- Optionally creates a Desktop shortcut and (for machine-wide installs) adds Windows Firewall rules for TCP/UDP `47821–47822` on Private/Domain networks.
- Uninstall cleanly from **Settings → Apps → Remote.rs**.

### Option B: Portable zero-dependency PowerShell installer zip

Extract `Remote.rs-<version>-windows-x64-installer.zip` and double-click **`Install.cmd`** (no administrator rights or Inno Setup required), or run from PowerShell:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\Install-Remote.rs.ps1 -Launch
```

This installs to `%LOCALAPPDATA%\Programs\Remote.rs`, creates Start Menu and Desktop shortcuts with the app icon, clears Mark-of-the-Web on extracted files, and registers **Settings → Apps → Remote.rs → Uninstall** (`Uninstall-Remote.rs.ps1`). Pass `-RemoveUserData` to `Uninstall-Remote.rs.ps1` if you also want to remove `%APPDATA%\remoters`. The bundle also includes `drivers\sudovda\Install-VirtualDisplay.cmd` for one-click virtual display driver installation (requests administrator privileges).

### Build Windows installers locally

```powershell
pwsh -File scripts/package-windows-installer.ps1
```

Always creates `dist/Remote.rs-<ver>-windows-x64-installer.zip`, and also creates `dist/Remote.rs-Setup-<ver>-x64.exe` when Inno Setup 6 (`ISCC.exe`, e.g. `winget install JRSoftware.InnoSetup`) is installed. By default it fetches and SHA-256 verifies SudoVDA + `nefconc.exe` into `target\sudovda-cache` (requiring 7-Zip `7z.exe`; pass `-SudoVdaDir <path>` or `-SkipSudoVda` to override).

---

## Ubuntu / Debian (`.deb`)

### Install from `.deb`

```sh
sudo apt update
sudo apt install ./dist/remoters_<version>_amd64.deb
```

Using `sudo apt install ./file.deb` automatically resolves runtime dependencies (`ffmpeg`, Vulkan drivers, PipeWire/PulseAudio tools, and clipboard utilities), installs `/usr/bin/remoters`, registers the desktop launcher (`remoters.desktop`), and installs all available `hicolor` icons.

Uninstall with:

```sh
sudo apt remove remoters
```

### Build `.deb` locally

```sh
./packaging/linux/ubuntu-build.sh --install-deps
./scripts/package-linux-deb.sh --skip-build
```

See [packaging/linux/README.md](../packaging/linux/README.md) for Wayland/X11 notes, hardware codec overrides, and `/dev/uinput` gamepad udev rules.

---

## Android (8.0+ / API 26, `arm64-v8a` & `armeabi-v7a`)

### Install an APK via `adb`

```sh
adb install -r dist/Remote.rs-<version>-android.apk
```

### Build & install locally

Prerequisites: Android SDK (`compileSdk 36`), NDK `27.3.13750724`, and `cargo-ndk` (`cargo install cargo-ndk`).

```sh
# Build JNI libs + debug APK and copy to dist/Remote.rs-<ver>-android-debug.apk
bash scripts/package-android-apk.sh

# Build + install directly to a connected device (pass --serial <id> if multiple devices)
bash scripts/package-android-apk.sh --install

# Faster local iteration (arm64-v8a only)
bash scripts/package-android-apk.sh --abi-arm64-only --install
```

For a signed release APK (`dist/Remote.rs-<ver>-android.apk`), provide keystore environment variables (`REMOTERS_ANDROID_KEYSTORE`, `REMOTERS_ANDROID_KEY_ALIAS`, `REMOTERS_ANDROID_KEYSTORE_PASS`, and optionally `REMOTERS_ANDROID_KEY_PASS`) and pass `--release`.

---

## Release Tagging & macOS DMG Upload

Pushing a version tag (`v*`) triggers `.github/workflows/release.yml`, which automatically builds and publishes:

- Windows installers (`Remote.rs-Setup-<ver>-x64.exe`, `Remote.rs-<ver>-windows-x64-installer.zip`)
- Ubuntu/Debian desktop package (`remoters_<ver>_amd64.deb`)
- Linux server binary tarball (`remoters-server-<tag>-linux-amd64.tar.gz`)
- Multi-arch server Docker image (`ghcr.io/yongtong19/remoters-server:<tag>`, `<major>.<minor>`, and `latest` for non-prerelease tags)
- Android APK (signed release if `REMOTERS_ANDROID_KEYSTORE_BASE64` is configured, otherwise debug)
- Consolidated `SHA256SUMS.txt` on the GitHub Release

```sh
git tag v0.2.0
git push origin v0.2.0
```

### Uploading the macOS `.dmg` from a local Mac

macOS CI runners are kept strictly manual-only (never triggered automatically on pushes or tags). For each release tag, build the signed `.dmg` on a local Mac and attach it to the GitHub Release:

```sh
git checkout v0.2.0
bash scripts/package-macos-dmg.sh
gh release upload v0.2.0 \
  dist/Remote.rs-*-macos-*.dmg \
  dist/Remote.rs-*-macos-*.dmg.sha256 \
  --clobber
```

If a cloud macOS runner build is explicitly needed, trigger **Actions → Release → Run workflow** (`workflow_dispatch`) with `tag: v0.2.0` and `include_macos: true`.
