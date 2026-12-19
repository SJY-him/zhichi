# 咫尺 (Zhichi) 协议规范 v4

本协议作为 Windows 11 / iPadOS / 未来 macOS 之间的统一二进制契约，采用大端序（Big-Endian）。

## 1. 控制通道帧格式（TCP, `TCP_NODELAY = true`）

```text
+---------------+---------------+-----------------------+
| length (u32)  | msg_type (u8) | payload (length - 1)  |
+---------------+---------------+-----------------------+
```

- `length`：包含 `msg_type` 与 `payload` 的总字节数（最大 `16 MiB`）。

### 消息类型表 (`msg_type`)

| 值 | 方向 | 名称 | 说明 |
| --- | --- | --- | --- |
| `0x01` | S -> C | `AuthChallenge` | `[version:u16][nonce:32B][host_os:u8][width:u16][height:u16]` |
| `0x02` | C -> S | `AuthResponse` | `[hmac_sha256:32B][client_udp_port:u16][prefer_codec:u8][target_fps:u8][bitrate_kbps:u32]`，扩展屏追加 `[width:u16][height:u16]`，虚拟主屏追加 `[width:u16][height:u16][0x01]`，单窗口追加 `[0x01]` |
| `0x03` | S -> C | `AuthResult` | `[ok:u8][server_udp_port:u16][codec:u8][width:u16][height:u16][session_token:u64]` |
| `0x04` | 双向 | `Ping` | `[client_ts_us:u64]` |
| `0x05` | 双向 | `Pong` | `[client_ts_us:u64][server_ts_us:u64]` |
| `0x06` | S -> C | `DisplayUnavailable` | 无负载，扩展屏不可用，会话结束 |
| `0x07` | S -> C | `WindowList` | `[count:u16]`，随后逐项 `[len:u16][title:UTF-8]` |
| `0x08` | C -> S | `WindowSelect` | `[index:u16]`，列表中的零基索引 |
| `0x09` | S -> C | `WindowUnavailable` | 无负载，无法启动或维持窗口串流 |
| `0x10` | C -> S | `VideoControl` | `[action:u8][codec:u8][fps:u8][bitrate_kbps:u32]`（`action=1` 请求 IDR 关键帧，`action=2` 调整参数，`action=3` 切换 TCP/UDP 视频传输） |
| `0x11` | S -> C | `VideoFrameTcp` | `[frame_id:u32][codec:u8][flags:u8][pts_us:u64][annexb_bytes...]`（TCP 视频兜底/直传模式） |
| `0x12` | S -> C | `AudioFrame` | `[seq:u32][codec:u8][sample_rate:u32][channels:u8][pts_us:u64][data...]` |
| `0x13` | C -> S | `AudioControl` | `[enabled:u8]` |
| `0x14` | C -> S | `MicAudioFrame` | `[seq:u32][codec:u8][sample_rate:u32][channels:u8][pts_us:u64][data...]` |
| `0x15` | C -> S | `MicControl` | `[enabled:u8]`，0 关闭，1 开启 |
| `0x16` | S -> C | `MicState` | `[enabled:u8][code:u8]`，实际开关状态（0/1），结果码 0 成功、1 无虚拟麦克风驱动、2 音频设备错误 |
| `0x17` | C -> S | `CameraControl` | `[enabled:u8][facing:u8]`，0 关闭、1 开启，镜头 0 前置、1 后置 |
| `0x18` | S -> C | `CameraState` | `[enabled:u8][code:u8]`，实际状态 0/1，结果码 0 成功、1 虚拟摄像头不可用、2 解码或设备错误 |
| `0x19` | C -> S | `CameraFrame` | `[seq:u32][flags:u8][width:u16][height:u16][pts_us:u64][data...]` |
| `0x20` | C -> S | `MouseMoveRelative` | `[dx:i16][dy:i16]` |
| `0x21` | C -> S | `MouseMoveAbsolute` | `[x:i32][y:i32]` |
| `0x22` | C -> S | `MouseButton` | `[button:u8][down:u8]`（`1=L, 2=R, 3=M, 4=Back, 5=Fwd`） |
| `0x23` | C -> S | `MouseWheel` | `[dx:i16][dy:i16]` |
| `0x24` | C -> S | `KeyEvent` | `[usb_hid:u16][down:u8]` |
| `0x25` | C -> S | `TouchEvent` | `[slot:u8][phase:u8][x:i32][y:i32]`（`phase: 0=down, 1=move, 2=up, 3=cancel`） |
| `0x26` | C -> S | `PenEvent` | `[phase:u8][flags:u8][x:i32][y:i32][pressure:u16]`（`pressure: 0..1024`, `flags bit0=eraser`） |
| `0x27` | C -> S | `GamepadConnect` | `[slot:u8][connected:u8]` |
| `0x28` | C -> S | `GamepadState` | `[slot:u8][buttons:u16][left_trigger:u8][right_trigger:u8][thumb_lx:i16][thumb_ly:i16][thumb_rx:i16][thumb_ry:i16]` |
| `0x29` | S -> C | `GamepadRumble` | `[slot:u8][large_motor:u8][small_motor:u8]` |
| `0x30` | S -> C | `CursorState` | `[visible:u8][x:i32][y:i32]` |
| `0x31` | C -> S | `QueryTextCaret` | 无负载 |
| `0x32` | S -> C | `TextCaretRect` | `[valid:u8][left:i32][top:i32][right:i32][bottom:i32]` |
| `0x40` | 双向 | `ClipboardText` | `[utf8_bytes...]` |
| `0x41` | C -> S | `SetPrivacyMode` | `[enabled:u8]` |
| `0x42` | S -> C | `PrivacyModeState` | `[enabled:u8][code:u8]` |
| `0x43` | 双向 | `ClipboardImage` | PNG 或 JPEG 原始字节，最大 12 MiB |
| `0x50` | C -> S | `FileListRequest` | 无负载 |
| `0x51` | S -> C | `FileListResponse` | `[count:u16]`，每项 `[name_len:u16][name:UTF-8][size:u64][modified_unix_ms:u64]` |
| `0x52` | C -> S | `FileDownloadRequest` | `[transfer_id:u32][name:UTF-8]` |
| `0x53` | 双向 | `FileOffer` | `[transfer_id:u32][size:u64][name_len:u16][name:UTF-8]` |
| `0x54` | 双向 | `FileChunk` | `[transfer_id:u32][offset:u64][data...]` |
| `0x55` | 双向 | `FileComplete` | `[transfer_id:u32]` |
| `0x56` | 双向 | `FileAck` | `[transfer_id:u32][ok:u8][message:UTF-8]`，0 失败，1 成功 |
| `0x57` | 双向 | `FileCancel` | `[transfer_id:u32]` |

### 共享文件夹与剪贴板

以上扩展沿用 v4 帧格式。文本上限 256 KiB，图片独立成帧。同步按剪贴板序号和 SHA-256 去重。共享目录只列出最近修改的 256 个普通文件，不包含临时文件。文件名为单个 UTF-8 路径分量，长度按字节计，最多 200 字节。

上传从 FileOffer 开始。下载先发 FileDownloadRequest，主机用同一 transfer_id 回送 FileOffer。单文件最多 2 GiB。发送端从偏移 0 连续发送非空分块（建议 64 KiB），以 FileComplete 结束。空文件直接结束。接收端核对总大小后回复 FileAck，上传成功时 message 为最终文件名。同名文件自动编号。任一端可用 FileCancel 取消，出错返回失败的 FileAck。取消、失败和断线时清理未完成文件。

### 远程麦克风

v4 新增可选消息，默认关闭，与远程音频播放独立。客户端取得录音权限并收到 `MicState(1, 0)` 后才开始采集。每 20 ms 发送一帧，`codec=1` 表示 PCM16LE，48,000 Hz 单声道，每帧 960 个采样（1,920 字节），只有 PCM 数据使用小端序。关闭时立即停止采集并发送 `MicControl(0)`。主机关闭或会话结束时停止写入虚拟声卡并恢复原默认录音设备。

### 远程摄像头

认证成功后主机发送 `CameraState(0, 0)` 声明支持。未收到声明时客户端不发送摄像头消息，以兼容旧版 v4 主机。仅在用户开启且授予权限后发送开启请求，收到 `CameraState(1, 0)` 才开始采集。切换前后镜头时保持开启并更新 facing。关闭、退到后台或断开时停止采集，主机在关闭或断线时释放设备。

每帧携带一个 H.264 Annex-B 访问单元，长度为 1 至 2,097,152 字节，不含 17 字节帧头。时间戳单位为微秒。`flags & 0x01` 标记 IDR，前置 SPS 和 PPS。分辨率随旋转变化，主机等比缩放并补黑边，固定输出 1280×720 的 NV12 视频。

### 远程 Xbox 360 手柄

v4 可选扩展，适用于全部显示模式。支持手柄的 Windows 主机在认证成功后先发送一次全零的 `GamepadRumble(0, 0, 0)`。客户端收到首个震动帧后才发送手柄消息，以兼容遇到未知操作码会断开的旧版 v4 主机。槽位为 0 到 3，连接标记仅允许 1（接入）或 0（拔出）。三种消息的载荷必须分别为 2、13、3 字节。连接后发送完整状态，断线释放全部槽位。

按键使用 XUSB 位掩码。方向上、下、左、右依次为 0x0001、0x0002、0x0004、0x0008，Start、Back、L3、R3 为 0x0010、0x0020、0x0040、0x0080，LB、RB、Guide 为 0x0100、0x0200、0x0400，A、B、X、Y 为 0x1000、0x2000、0x4000、0x8000。扳机范围 0 到 255，摇杆范围 -32768 到 32767，向右、向上为正。

主机经优先控制队列回传左侧大马达和右侧小马达强度（0 到 255）。0 立即停转，客户端连续 2 秒未收到震动更新时停止该槽位的震动。

### iPad 独立扩展屏

普通连接沿用 v1 的 40 字节认证负载和 HMAC。仅当 Windows 主机声明版本至少为 2 且用户打开扩展屏时，客户端发送 44 字节认证负载。两种长度都不含消息类型。扩展屏请求的 HMAC-SHA256 输入依次是 UTF-8 字符串 `zhichi-display-v2`、32 字节 nonce、宽和高（各 u16 大端）、帧率（u8）。

宽高必须为 480 至 4096 的偶数，总像素不超过 8,388,608，帧率为 30 至 120。认证通过后，服务端先创建并检查扩展屏，再发送 `AuthResult`，其中宽高是扩展屏实际像素。认证错误返回原有失败响应，扩展屏创建失败返回 `0x06`，不自动切换到主屏。

扩展屏会话中的绝对位置、触控、笔、光标与文本插入点均以该屏左上角为原点。Windows 端负责和虚拟桌面坐标互转。旋转或改变窗口大小后重新连接才更新显示模式。

### 远程单窗口

Windows 主机声明 v3 或更新版本且用户选择单窗口模式时，认证响应在 v1 的 40 字节字段后追加单字节 `0x01`。HMAC-SHA256 输入为 UTF-8 字符串 `zhichi-window-v3` 和 32 字节 nonce。普通连接及 v2 扩展屏沿用各自原有的认证格式。

认证通过后，服务端先发送 `WindowList`（最多 64 项，每个标题最多 1024 字节），等待客户端最多 120 秒发送 `WindowSelect`。窗口索引只对当前列表和当前连接有效。服务端确认目标后发送原有 `AuthResult`，并以其中的宽高开始串流。绝对输入和插入点均使用窗口左上角坐标。窗口不可用时发送 `WindowUnavailable` 并结束会话。Windows 采集或编码失败时返回独立消息 `0x0A`（无负载）。

### 虚拟主屏（v4）

Windows 主机声明 v4 或更新版本且用户选择「虚拟主屏」时，认证响应在 v1 的 40 字节字段后追加 `[width:u16][height:u16][0x01]`（总长 45 字节，不含消息类型）。HMAC-SHA256 输入依次为 UTF-8 字符串 `zhichi-primary-display-v4`、32 字节 nonce、宽和高（各 u16 大端）、帧率（u8）。服务端挂载虚拟屏并设为 Windows 主屏（合盖或无物理屏时也可直接挂载），支持任意合法自定义分辨率（通过 Amyuni 模式槽位临时注册并在断开时自动还原）。

### 常量定义

- `PROTOCOL_VERSION = 4`
- `HostOs`: `1 = Windows`, `2 = macOS`
- `VideoCodec`: `1 = H265 (HEVC)`, `2 = H264 (AVC)`, `3 = H265_444 (HEVC 4:4:4)`
- `VideoFlags`: `bit0 = KeyFrame (IDR)`

## 2. 媒体通道包格式（UDP，单包 <= 1220 字节）

### 客户端绑定包 (`0xF0`)
客户端通过 UDP 端口发送给服务端，用于让服务端学习 NAT/EasyTier 映射后的对端地址：
```text
+-------------+----------------------+
| magic (u8)  | session_token (u64)  |
+-------------+----------------------+
```
- `magic = 0xF0`

### 服务端视频分片包 (`0xF1`)
```text
+-------+------------+-----------+-----------+-----------+-----------+-----------+------------+-------------+
| 0xF1  | token(u64) | frame(u32)| idx(u16)  | cnt(u16)  | codec(u8) | flags(u8) | pts_us(u64)| chunk bytes |
+-------+------------+-----------+-----------+-----------+-----------+-----------+------------+-------------+
```
- 固定头长度：27 字节，单分片最大负载 `1180` 字节。
- 仅在 `frame_id` 完整集齐 `cnt` 个分片后递交给解码器；若新帧到达且旧帧未完整，直接丢弃旧帧并发送 `VideoControl(action=1)` 请求 IDR 关键帧，保证零积压、零延迟漂移。
