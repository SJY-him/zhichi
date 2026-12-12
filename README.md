# 咫尺 (Zhichi)

天涯若咫尺，远程如当面。

面向个人私有组网（EasyTier / Tailscale / 局域网直连）的高帧率、低延迟远程控制软件。

## 支持矩阵

- **Windows 11 被控端** (`host/zhichi-host-win`)：纯 Rust 实现，DXGI Desktop Duplication + D3D11 GPU 色彩转换 + Media Foundation 硬件 H.265/H.264 编码 + 原生 Win32 相对鼠标 / 10 指触控 / 压感笔 / 硬件扫描码键盘 / UIA 文本框探测。
- **iPadOS 主控端** (`clients/ipad`)：纯 SwiftUI + Metal + VideoToolbox 零拷贝硬解渲染 + `GCMouse` 指针锁定 + `GCKeyboard` 硬件键盘直通 + 10 指触控与 Apple Pencil 压感。
- **macOS（预留占位）**：`host/zhichi-host-macos` 与 `clients/macos` 已按平台抽象预留接口，当前暂不实现。

## iPad 独立扩展屏（实验性）

连接主机后，点底部「⋯」→「显示」→「虚拟屏」。每次从主机列表连接默认进入桌面。Windows 端和 iPad 端都需要更新。普通连接无需虚拟显示驱动。

### Windows 11 x64 虚拟显示驱动

在被控端底部找到「虚拟显示驱动」。先断开远程连接，点击「安装」并通过 Windows 管理员授权。已安装兼容驱动时，点击「配置 iPad」即可复用。启用了服务模式时，请确保后台服务也使用同一版程序。

- 驱动来自 Amyuni Technologies Inc. 的 [USB Mobile Monitor Virtual Display 2.0.0.1](https://www.amyuni.com/downloads/usbmmidd_v2.zip)。原包随程序内置，安装时校验 SHA-256、驱动目录和 x64 DLL 的 Microsoft Windows Hardware Compatibility Publisher 签名。厂商工具 deviceinstaller64.exe 没有单独签名，使用固定 SHA-256 校验。无需导入证书。厂商[许可](host/zhichi-host-win/third_party/amyuni/License.txt)说明工具可能打开广告页面。
- 驱动最多保存 10 种分辨率。咫尺优先使用空槽，不够时先备份再替换非默认项。配置记录位于 %ProgramFiles%\Zhichi-Amyuni-v2\install.json。复用既有驱动时「撤销配置」仅还原咫尺写入且未被修改的项目。由咫尺安装时「卸载」还会移除对应设备，并尝试删除未被占用的驱动包。失败请查看程序旁的 zhichi-driver.log。
- Amyuni 模式优先使用 iPad Air 13 英寸全屏，窗口模式仅支持驱动已登记的尺寸。未配置 Amyuni 的旧设备仍可使用 virtual-display-rs v0.3.1。

- 保留一块现有主屏。咫尺请求一个独立的扩展屏，全屏时使用屏幕原生分辨率，分屏时按窗口像素创建。13 英寸 iPad Air 横屏为 2732 × 2048，竖屏为 2048 × 2732。扩展屏固定 60 Hz，串流可选 30 或 60 FPS，与普通连接分别保存。若未出现独立扩展屏、原显示布局变动、驱动缺失或正被占用，连接会失败。可点「返回桌面」恢复普通连接。
- 这是同一个 Windows 登录会话，键盘焦点与鼠标共享。应用在主屏打开时，可在「显示」中点「将当前窗口移到下一屏」。旋转或调整窗口后，重连可重新匹配尺寸。游戏需要原始相对鼠标时请用普通连接。
- 断开或超时后，主机请求移除本次扩展屏。程序被强制终止时可能残留虚拟屏，可在驱动控制面板检查。咫尺不修改主屏分辨率、主屏选择或桌面图标位置。Windows 插拔显示器时仍可能移动窗口或重排图标。

## 远程单窗口（实验性）

连接主机后，点底部「⋯」→「显示」→「单窗口」，从列表里选择已打开的 Windows 窗口。在「显示」里可以选择其他窗口或切回桌面。切换时客户端会自动重新连接。两端均需更新。

窗口移动后仍可继续使用。最小化、关闭或改变窗口尺寸时需要重新选择。独立弹窗、系统菜单和受保护内容可能无法采集。鼠标、触控和键盘使用 Windows 当前桌面的输入，键盘要求目标窗口处于前台。此模式关闭系统音频、剪贴板同步和隐私屏。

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
