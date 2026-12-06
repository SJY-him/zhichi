# 咫尺 (Zhichi)

天涯若咫尺，远程如当面。

面向个人私有组网（EasyTier / Tailscale / 局域网直连）的高帧率、低延迟远程控制软件。

## 支持矩阵

- **Windows 11 被控端** (`host/zhichi-host-win`)：纯 Rust 实现，DXGI Desktop Duplication + D3D11 GPU 色彩转换 + Media Foundation 硬件 H.265/H.264 编码 + 原生 Win32 相对鼠标 / 10 指触控 / 压感笔 / 硬件扫描码键盘 / UIA 文本框探测。
- **iPadOS 主控端** (`clients/ipad`)：纯 SwiftUI + Metal + VideoToolbox 零拷贝硬解渲染 + `GCMouse` 指针锁定 + `GCKeyboard` 硬件键盘直通 + 10 指触控与 Apple Pencil 压感。
- **macOS（预留占位）**：`host/zhichi-host-macos` 与 `clients/macos` 已按平台抽象预留接口，当前暂不实现。

## 架构概览

- **传输层**：基于私有局域网 IP 直连，无需公网中继与账号系统。
  - 控制通道：TCP (`TCP_NODELAY`)，HMAC-SHA256 挑战-响应鉴权，承载键鼠/触控/光标/文本框位置/设置控制。
  - 媒体通道：UDP 无队头阻塞分片推流（支持自动回退 TCP 直传），丢包实时请求 IDR 关键帧。
- **协议规范**：详见 [docs/protocol.md](docs/protocol.md)。

## 构建方式

### Windows 11 服务端
```powershell
powershell -ExecutionPolicy Bypass -File scripts/build-win.ps1
```

### iPadOS 客户端
推送到 GitHub 后，在 Actions 中触发 `Build Zhichi iPadOS IPA`（纯 Swift 工程，无 Flutter / vcpkg / Rust 交叉编译，约 1–2 分钟产出未签名 IPA，使用 Sideloadly 安装）。
