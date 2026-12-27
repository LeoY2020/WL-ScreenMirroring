# WL 投屏 · macOS 端

与仓库里的 Rust/Windows 端共用同一套线协议（`crates/wl-proto`），macOS 端用 Swift 6 工具链、
SwiftUI + ScreenCaptureKit + VideoToolbox 实现。包含两个角色：

- **投屏端**：采集显示器 / 单个窗口 / 扩展显示器 → H.264 编码 → UDP + FEC 发送。
- **显示端**：接收 → 解密 → 重组（NACK/FEC 修复）→ VideoToolbox 解码 → 无边框镜像窗口，并可回传输入做反向操控。

## 构建

需要 macOS 14+ 与 Xcode 15.3+（Swift 6 工具链）。

```bash
cd macos
swift build -c release          # 产物：.build/release/WLMirroring
swift run -c release            # 直接运行
```

或者用 Xcode 打开 Swift 包：

```bash
open Package.swift              # 在 Xcode 中运行 / 调试
```

命令行构建（生成 .app 便于授予权限）：

```bash
xcodebuild -scheme WLMirroring -configuration Release -derivedDataPath ./build build
open ./build/Build/Products/Release/WLMirroring
```

> 直接把裸可执行文件当作 App 运行时，系统会按可执行文件路径记录权限；重新编译后路径变化可能需要重新授权。

## 需要的权限（系统设置 → 隐私与安全性）

| 权限 | 用途 | 说明 |
| --- | --- | --- |
| 屏幕录制 | ScreenCaptureKit 采集画面 | 投屏端必须；首次开始投屏时系统会弹窗 |
| 辅助功能 | CGEvent 注入鼠标/键盘 | 只有开启"允许反向操控"并收到输入时才需要 |
| 本地网络 | UDP 收发、广播发现 | macOS 15 起首次联网会弹窗，需允许 |

用带签名/entitlements 的 App 打包时，对应的 entitlement 大致是：

```xml
<key>com.apple.security.device.screen-capture</key><true/>
<key>com.apple.security.network.server</key><true/>
<key>com.apple.security.network.client</key><true/>
<key>com.apple.security.device.audio-input</key><true/>   <!-- 仅采集音频时需要 -->
```

辅助功能没有 entitlement，必须在"系统设置 → 隐私与安全性 → 辅助功能"里手动勾选当前 App。

沙盒模式下还要 `com.apple.security.temporary-exception` 或关闭沙盒，因为 ScreenCaptureKit 与
CGEvent 注入都需要更宽的权限。

## 使用说明

1. 两端设置相同的监听端口（默认 `47800`）。
2. 投屏端选择传输方式、画质（流畅/均衡/高清/自定义）、投屏方式（全局/仅窗口/扩展显示器），点击"开始投屏"。
3. 显示端点"作为显示端运行"，收到配对请求后核对 6 位配对码并确认。
4. 需要远程操作时，投屏端打开"允许显示端反向操控"，显示端的镜像窗口会接管鼠标键盘；关闭后整窗
   `ignoresMouseEvents`，点击直接落到下面的桌面。

## 虚拟显示器（扩展显示器模式）

扩展显示器模式使用系统私有的 `CGVirtualDisplayDescriptor` / `CGVirtualDisplay` /
`CGVirtualDisplaySettings` / `CGVirtualDisplayMode`，通过 Objective-C 运行时动态加载：

- 缺少这些符号时不会崩溃，界面会提示"当前系统缺少 …"，该模式不可选。
- 这是私有 API，**上架 App Store 会被拒**，仅适合自用/内部分发；系统升级后类名或方法签名可能变化。
- 不需要安装任何驱动（Windows 端的 IddCx 驱动在 macOS 上不需要对应实现）。

## 目录

```
Sources/WLMirroring/
  Wire/     ByteCodec, Header, Handshake, Control, InputEvent, Feedback, Media(FEC), Crypto
  Net/      UdpSocket(BSD/IPv4/广播) + Session(握手、可靠通道、媒体发送、NACK、心跳)
  Capture/  ScreenCaptureEngine（ScreenCaptureKit）
  Codec/    H264Encoder / H264Decoder（VideoToolbox 低延迟，Annex-B）
  Display/  VirtualDisplay（私有 API）、MirrorWindow（无边框镜像窗口）
  Input/    InputInjection（CGEvent）+ 键码映射
  App/      SwiftUI 界面与投屏端/显示端控制器
```

## 与 Windows 端的互操作注意

- 协议字节布局严格对齐 `crates/wl-proto`：24 字节包头、20 字节媒体子头、1200 字节报文上限、
  每组 8 个数据块 + 1 个 XOR 校验块。
- 键码沿用 Windows 虚拟键码（VK），显示端发送前会把 macOS 硬件键码映射成 VK。
- 反向操控注入到投屏端时再从 VK 映射回 CGKeyCode，非常用键可能无法映射（静默忽略）。
