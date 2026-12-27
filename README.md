# WL-ScreenMirroring

低延迟、加密、跨平台的投屏软件：**Windows 端使用 Rust**（界面为 WinUI3 风格，Tauri + WebView2），**macOS 端使用 Swift / SwiftUI**（Xcode 27.3，Swift 6）。两端既可以是投屏端，也可以是显示端。

```
┌─────────────── 投屏端 ───────────────┐        ┌─────────────── 显示端 ───────────────┐
│ DXGI 桌面复制 / PrintWindow 采集      │        │ 接收 → H.264 解码 → 置顶悬浮窗/扩展屏 │
│ H.264 硬件编码 (Media Foundation MFT) │  UDP   │ 反向操控事件 → 本机注入              │
│ FEC + NACK + 自适应码率               │◄──────►│ 点击穿透 / 空区域显示原来的内容       │
└──────────────────────────────────────┘        └──────────────────────────────────────┘
   ScreenCaptureKit + VideoToolbox (macOS)        VideoToolbox / MF 解码 (macOS / Windows)
```

## 功能

- **传输方式**：WLAN、蓝牙、自动。协议层始终是加密的 UDP 数据流（X25519 + HKDF-SHA256 + ChaCha20-Poly1305），蓝牙用于发现/配对，实际视频仍走可用的数据通道。
- **画质**：流畅 / 均衡 / 高清 / 自定义（码率、帧率、缩放）。
- **投屏方式**
  - **全局投屏**：整个桌面镜像到显示端的一个窗口。
  - **仅投屏窗口**：只传输选中窗口的内容，显示端以贴合窗口尺寸的悬浮窗显示，窗口外的区域保持显示端原有画面并可直接点击（点击穿透）。
  - **扩展显示器**：把显示端"告诉"系统为一个外置显示器（Windows：IddCx 用户态虚拟显示驱动；macOS：`CGVirtualDisplay`），系统把画面渲染到该虚拟屏，再由我们采集该屏输出。
- **反向操控**：开启后显示端可直接操作投屏内容（全局投屏=整个桌面；窗口投屏=该窗口），坐标按内容矩形归一化映射，按键走虚拟键码。
- **配对安全**：两端显示同一个 6 位配对码（由双方 X25519 公钥派生），确认一致后建立会话；会话内所有媒体/控制包都做 AEAD 加密，并有防重放窗口。

## 目录结构

| 路径 | 说明 |
| --- | --- |
| `crates/wl-proto` | 跨语言线协议：包头、握手、加密、控制消息、输入事件、媒体分片 + FEC |
| `crates/wl-net` | UDP 传输、握手状态机、可靠控制通道、NACK 修复、RTT/带宽反馈 |
| `crates/wl-media` | Media Foundation H.264 硬编/硬解（自动回退软件 MFT，支持异步 MFT） |
| `crates/wl-capture` | DXGI Desktop Duplication 显示器采集、PrintWindow 窗口采集、窗口/显示器枚举 |
| `crates/wl-render` | 镜像窗口（无边框/圆角/点击穿透/输入回传）与 NV12→BGRA 呈现 |
| `crates/wl-core` | 投屏端（Host）与显示端（Viewer）流水线、反向操控注入 |
| `crates/wl-cli` | 无界面工具：协议自检 `selftest`、`host`、`view` |
| `apps/desktop` | Tauri 桌面应用（Rust 后端 + React WinUI3 风格前端） |
| `macos/` | Swift Package：ScreenCaptureKit、VideoToolbox、CGVirtualDisplay、SwiftUI 界面 |
| `driver/idd` | IddCx 用户态虚拟显示驱动（需要 WDK 构建，独立于主工作区） |
| `docs/PROTOCOL.md` | 线协议字节级说明 |

## 构建

### Windows（Rust）

前置：Rust stable、VS Build Tools（C++ 工作负载）、Node 18+（仅前端）。

```powershell
# 命令行版（可用于单机自测）
cargo run --release -p wl-cli -- selftest
cargo run --release -p wl-cli -- view --port 47800
cargo run --release -p wl-cli -- host --target 127.0.0.1:47800 --reverse

# 桌面应用
cd apps/desktop/ui; npm install; npm run build
cargo build --release -p wl-desktop
```

### macOS（Swift）

```bash
cd macos
swift build -c release          # 或者用 Xcode 打开 Package.swift
```

首次运行需要在「系统设置 → 隐私与安全性」里授予：屏幕录制、辅助功能（反向操控）、本地网络。

## 已实现 / 待完善

GitHub Actions 上已验证（`.github/workflows/rust.yml`、`macos.yml`）：

- `cargo test` 全量单元测试通过（协议编解码、AEAD 与防重放、媒体分片/FEC、可靠通道）。
- `wl-cli selftest` 回环自检通过：握手配对 → 加密控制通道 → 5 帧（含 400 KB 大帧）分片传输与重组 → 结束握手，校验配对码一致、帧内容逐字节一致。
- Windows 全量构建（`cargo build --release`）与 Tauri 桌面应用构建（前端 Vite + Rust 后端 + 图标资源）产出 `wl-cli.exe` / `wl-desktop.exe` 工件。
- macOS `swift build -c release`（SwiftPM）通过。

需要注意的现状：
- 全局投屏 + 窗口投屏在 Windows 上可直接工作；**扩展显示器**依赖 `driver/idd`（需 WDK 构建并安装驱动），macOS 的 `CGVirtualDisplay` 属于私有 API，系统升级可能失效。
- 窗口投屏目前用 `PrintWindow(PW_RENDERFULLCONTENT)` 逐帧抓取，对 GPU/DirectComposition 渲染的窗口可用，但属于静态帧抓取，不受垂直同步驱动；后续可换成 Windows.Graphics.Capture（WGC）。
- 反向操控在 Windows 端通过 `SendInput` 实现；某些需要 UIAccess 的窗口（如以管理员权限运行的程序）可能拒绝注入。
- 蓝牙仅用于发现/配对；蓝牙链路的带宽不足以承载视频，因此视频始终走 WLAN/以太网。
- 当前 Windows 呈现路径为 CPU NV12→BGRA + StretchDIBits，1080p60 可用；4K60 建议后续接入 D3D11 视频处理器（接口已预留）。
- macOS 端代码已完成编译验证，真实采集/解码链路仍需在真机上做端到端联调。

## 安全说明

- 屏幕内容是敏感数据：默认强制加密，拒绝未配对的对端；配对码不一致时不会建立会话。
- 不做剪贴板同步、不落盘录屏、不上传任何数据。

## 许可

MIT
