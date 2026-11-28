# Remote.rs

Rust 编写的跨平台低延迟远程桌面系统（仓库与核心 crate 名为 `remoters`）。桌面端在 macOS、Windows 和 Ubuntu 共用同一套 Rust + GPUI 客户端，同时提供 **共享**（被控）和 **连接**（主控）能力；另提供 Android 客户端、Web PWA 浏览器主控端，以及可选的自托管账号与信令服务。

## 安装与打包

完整平台安装说明与安装包构建方法见 [docs/INSTALL.md](docs/INSTALL.md)：

- **macOS**：`bash scripts/package-macos-dmg.sh` 生成拖拽式 `dist/Remote.rs-<ver>-macos-arm64.dmg`；或直接运行 `bash scripts/install-macos.sh --open` 本地签名安装到 `/Applications/Remote.rs.app`。
- **Windows**：`pwsh -File scripts/package-windows-installer.ps1` 生成便携免管理员安装 zip（`Install.cmd` / `Install-Remote.rs.ps1`）及 Inno Setup 安装包 `Remote.rs-Setup-<ver>-x64.exe`。
- **Ubuntu / Debian**：`bash scripts/package-linux-deb.sh` 生成 `dist/remoters_<ver>_<arch>.deb`，使用 `sudo apt install ./dist/remoters_*.deb` 安装。
- **Android**：`bash scripts/package-android-apk.sh --install` 编译 JNI 并构建/安装 `dist/Remote.rs-<ver>-android*.apk`。

## 使用方式

### 局域网 / VPN 直连

1. 在被控电脑打开 **共享**，选择与主控端互通的本地或 VPN IPv4 地址、端口（默认 `47821`）以及要共享的显示器，按需开启 **仅观看** 或 **隐私屏保**，点击 **开始共享**。
2. 在主控电脑打开 **连接**，填入被控端地址（如 `192.168.1.20:47821`）和配对码，或在左侧 **附近设备** 中直接选择局域网广播发现的设备，点击 **连接**。
3. 进入会话后，点击画面右上角的 **控制** 胶囊展开控制中心：点击 **接管控制** 发送键盘和鼠标输入；按 `Ctrl + Alt/Option + Esc` 或移出窗口焦点即可释放输入；按 `Ctrl + Alt/Option + H` 可隐藏或恢复控制中心。
4. 被控端点击 **停止共享** 即可结束会话。每次重新开始共享都会生成新的临时 TLS 身份和配对码。

### 账号同步与浏览器访问

- **账号同步**：部署并登录 `remoters-server` 后，名下在线设备的共享地址与配对状态会同步到 **我的设备**，可直接一键发起连接。
- **Web PWA 主控**：桌面端在开启 QUIC 共享的同时，默认会在 `port + 1`（如 `47822`）启动轻量 HTTP/1.1 信令与静态 PWA 服务（仅支持 SDR 下的 H.264 / HEVC）。

## 主要功能

- **多会话与多主控**：主控端支持多标签页同时连接多台主机（1 对 N）；被控端支持多设备同时观看（N 对 1），可在 **同时操作** 与 **单主控** 模式间切换。
- **硬件编解码与动态切换**：支持 H.264、HEVC 与 AV1（依据两端硬件能力自动协商，支持 10-bit HDR10），支持 30–120 FPS（最高 3840 × 2160）；默认 60 FPS 档位对应 20 / 35 / 50 Mbps，也可手动指定 5–150 Mbps，并支持在会话中实时切换分辨率、最大帧率与码率。
- **虚拟显示器与自适应分辨率**：可选 **匹配来宾（自适应）** 或固定预设分辨率，停止共享后自动清理或恢复。macOS 通过 CoreGraphics 非公开接口创建 HiDPI 虚拟屏；Windows 需安装协议兼容的 [SudoVDA](https://github.com/SudoMaker/SudoVDA) 驱动；Linux 支持动态切换主显示器模式。
- **隐私屏保**：启用后在远程来宾连接期间自动黑屏保护本机物理显示器（支持 Windows、macOS、Linux），断开后恢复。
- **外设与协同**：支持双向剪贴板同步（文本与图片）、文件拖拽发送至主机下载目录、系统音频转发、手柄转发，以及 **本地** / **远程原生**（同步主机自定义光标位图）两种光标模式。
- **传输与界面**：QUIC 传输集成 GF(2^8) 前向纠错（FEC）与拥塞控制，提供 **低延迟** 与 **平滑** 两种帧同步策略；界面支持 6 种语言（EN / 中文 / ES / FR / JA / KO）及浅色 / 深色主题切换。

## 平台要求

- **macOS 14+**：基于 ScreenCaptureKit 与 VideoToolbox。作为被控端需在系统设置中授予「屏幕录制」和「辅助功能」权限，且两端设备需保持登录状态。
- **Windows 10 1903+**：基于 DXGI Desktop Duplication / Windows Graphics Capture 与 Media Foundation / NVENC。创建虚拟显示器需安装 [SudoVDA](https://github.com/SudoMaker/SudoVDA) 驱动。
- **Ubuntu 22.04 / 24.04**：支持 X11 与 Wayland（GPUI Vulkan 渲染、PipeWire / Portal / `xcap` 采集、`libei` / `enigo` 输入、`ffmpeg` 软硬件编解码含 NVENC/CUVID、PipeWire/PulseAudio 音频、`/dev/uinput` 手柄），依赖与权限配置见 [packaging/linux/README.md](packaging/linux/README.md)。
- **Android 8.0+（API 26）**：主控端支持 `arm64-v8a` 与 `armeabi-v7a`，支持触摸/鼠标模式切换与 PC 虚拟键盘浮层。
- **网络与防火墙**：桌面端配对、画面、键鼠、音频与辅助通道共用选定的 UDP 端口（默认 `47821`），WebRTC 本地信令使用 `port + 1`。连接超时请检查被控端防火墙是否放行局域网 UDP 流量。

## 当前实现

| 模块 | 职责与说明 |
| --- | --- |
| `crates/core` | 共享核心：局域网广播发现与地址校验（`network`）、基于 Quinn 的 QUIC 会话及 GF(2^8) FEC / 拥塞控制（`session`）、str0m WebRTC 媒体轨与 DataChannel（`webrtc`）、Annex B / AV1 OBU 码流解析（`video`）、账号与控制协议定义（`account`、`protocol`）。 |
| `crates/desktop` | Rust + GPUI 桌面客户端（macOS / Windows / Linux）：主控与被控界面、平台采集与编解码、虚拟屏、隐私屏保、音频/剪贴板/手柄/文件传输，以及内置 WebRTC HTTP 信令服务（`webrtc_http`）。 |
| `crates/server` | `remoters-server` 账号与设备目录服务及 WebRTC 信令代理，支持 SQLite 与 PostgreSQL，默认监听 `127.0.0.1:8787`、数据文件 `./remoters-server.db`，并内嵌 Web PWA 静态资源。 |
| `crates/android-ffi` & `android` | JNI 桥接库（`libremoters_android_ffi.so`）与 Kotlin + Jetpack Compose Android 主控客户端（`com.remoters.android`）。 |
| `web` | 基于 React 19 + TypeScript + Vite 的浏览器端 WebRTC PWA 客户端。 |

每次共享使用临时 TLS 身份，配对码包含证书 SHA‑256 指纹和随机口令。主控端验证被控端持有对应私钥后，再通过加密通道校验口令，认证通过才会建立桌面会话。静态画面仅在屏幕变化或需要恢复关键帧时编码发送。

## 构建

桌面端和服务端需要 Rust **1.100** 或更新版本。Windows 需要 MSVC C++ 构建工具及包含 C++/WinRT 头文件和 `fxc.exe` 的 Windows SDK（若 SDK 不在默认目录，构建前将 `GPUI_FXC_PATH` 指向 x64 的 `fxc.exe`）。macOS 需要 Xcode 的 Swift 工具链和 macOS SDK。Ubuntu 依赖安装见 [packaging/linux/README.md](packaging/linux/README.md)。

### 桌面端（`remoters`）

```sh
cargo test --workspace --locked
cargo build --release --locked -p remoters
```

- **Windows**：构建产物位于 `target/release/remoters.exe`。
- **Ubuntu**：可直接使用 `./packaging/linux/ubuntu-build.sh` 构建。
- **macOS 打包**：本地开发推荐使用 `scripts/package-macos-app.sh`，它会创建持久化的本地自签名证书并输出 `Remote.rs.app`，避免每次重编后重新授予屏幕录制和辅助功能权限；CI 打包使用轻量的 `packaging/macos.sh`：

```sh
bash scripts/package-macos-app.sh
```

### 账号与信令服务端（`remoters-server`）

```sh
cargo run --release --locked -p remoters-server -- --bind 127.0.0.1:8787 --db ./remoters-server.db
```

可通过 `--bind`（或 `REMOTERS_SERVER_BIND`）设置监听地址，通过 `--db`（或 `REMOTERS_DATABASE_URL`）指定 SQLite 路径、`:memory:` 或 `postgres://...` 连接串。仓库根目录亦提供 `Dockerfile` 用于容器化部署。

### Web PWA（`web`）

桌面端和服务端编译时会直接内嵌 `web/dist/` 中的静态文件。修改前端后需重新构建：

```sh
cd web
npm ci
npm run build   # 本地调试可运行 npm run dev
```

### Android 客户端（`android`）

需要 Android SDK（`compileSdk 36`、`minSdk 26`）、NDK `27.3.13750724` 以及 `cargo-ndk`：

```sh
cargo ndk -t arm64-v8a -t armeabi-v7a -o android/app/src/main/jniLibs build --release -p remoters-android-ffi
cd android && ./gradlew assembleDebug
```

### CI

提交和拉取请求会自动构建 [Windows x64 安装包与 Ubuntu `.deb`](https://github.com/yongtong19/remoters/actions/workflows/desktop.yml)。日常在本机验证 Mac；需要 Apple Silicon `.dmg` / `.app` 构建产物时，可手动触发 [Desktop packages](https://github.com/yongtong19/remoters/actions/workflows/desktop.yml) 或 [macOS 工作流](https://github.com/yongtong19/remoters/actions/workflows/macos.yml)。

## 后续阶段

- **跨网连接**：在现有的账号目录与局域网 WebRTC 信令代理基础上，补充公网 NAT 打洞（ICE / STUN 候选地址交换）与中转（Relay）能力，直连失败时自动回退中转，会话内容继续保持端到端加密；局域网直连路径保持独立运行。
