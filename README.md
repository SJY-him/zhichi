# 咫尺 (Zhichi)

天涯若咫尺，远程如当面。

面向个人私有组网（EasyTier / Tailscale / 局域网直连）的高帧率、低延迟远程控制软件。

## 支持矩阵

- **Windows 11 被控端** (`host/zhichi-host-win`)：纯 Rust 实现，DXGI Desktop Duplication + D3D11 GPU 色彩转换 + Media Foundation 硬件 H.265/H.264 编码 + 原生 Win32 相对鼠标 / 10 指触控 / 压感笔 / 硬件扫描码键盘 / UIA 文本框探测。
- **iPadOS 主控端** (`clients/ipad`)：纯 SwiftUI + Metal + VideoToolbox 零拷贝硬解渲染 + `GCMouse` 指针锁定 + `GCKeyboard` 硬件键盘直通 + 10 指触控与 Apple Pencil 压感。
- **macOS（预留占位）**：`host/zhichi-host-macos` 与 `clients/macos` 已按平台抽象预留接口，当前暂不实现。

## iPad 独立扩展屏（实验性）

在 iPad 主机列表选择「编辑」，打开「iPad 独立扩展屏」并保存。默认关闭。Windows 端和 iPad 端都需要更新。普通连接无需虚拟显示驱动。

- Windows x64 端对接 [MolotovCherry/virtual-display-rs v0.3.1](https://github.com/MolotovCherry/virtual-display-rs/releases/tag/v0.3.1) 的消息管道。此版本涉及第三方证书，请先评估信任来源。咫尺不安装驱动或证书。开发版接口不同。使用前关闭驱动控制面板，不要预建该驱动的其他显示器。
- 保留一块现有主屏。咫尺请求一个独立的扩展屏，全屏时使用屏幕原生分辨率，分屏时按窗口像素创建。13 英寸 iPad Air 横屏为 2732 × 2048，竖屏为 2048 × 2732。扩展屏固定 60 Hz，串流可选 30 或 60 FPS，与普通连接分别保存。若未出现独立扩展屏、原显示布局变动、驱动缺失或正被占用，连接会失败。可关闭开关恢复普通连接。
- 这是同一个 Windows 登录会话，键盘焦点与鼠标共享。应用在主屏打开时，可在「控制」中点「将当前窗口移到下一屏」。旋转或调整窗口后，重连可重新匹配尺寸。游戏需要原始相对鼠标时请用普通连接。
- 断开或超时后，主机请求移除本次扩展屏。程序被强制终止时可能残留虚拟屏，可在驱动控制面板检查。咫尺不修改主屏分辨率、主屏选择或桌面图标位置。Windows 插拔显示器时仍可能移动窗口或重排图标。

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
