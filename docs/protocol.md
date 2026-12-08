# 咫尺 (Zhichi) 协议规范 v1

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
| `0x02` | C -> S | `AuthResponse` | `[hmac_sha256:32B][client_udp_port:u16][prefer_codec:u8][target_fps:u8][bitrate_kbps:u32]` |
| `0x03` | S -> C | `AuthResult` | `[ok:u8][server_udp_port:u16][codec:u8][width:u16][height:u16][session_token:u64]` |
| `0x04` | 双向 | `Ping` | `[client_ts_us:u64]` |
| `0x05` | 双向 | `Pong` | `[client_ts_us:u64][server_ts_us:u64]` |
| `0x10` | C -> S | `VideoControl` | `[action:u8][codec:u8][fps:u8][bitrate_kbps:u32]`（`action=1` 请求 IDR 关键帧，`action=2` 调整参数，`action=3` 切换 TCP/UDP 视频传输） |
| `0x11` | S -> C | `VideoFrameTcp` | `[frame_id:u32][codec:u8][flags:u8][pts_us:u64][annexb_bytes...]`（TCP 视频兜底/直传模式） |
| `0x20` | C -> S | `MouseMoveRelative` | `[dx:i16][dy:i16]` |
| `0x21` | C -> S | `MouseMoveAbsolute` | `[x:i32][y:i32]` |
| `0x22` | C -> S | `MouseButton` | `[button:u8][down:u8]`（`1=L, 2=R, 3=M, 4=Back, 5=Fwd`） |
| `0x23` | C -> S | `MouseWheel` | `[dx:i16][dy:i16]` |
| `0x24` | C -> S | `KeyEvent` | `[usb_hid:u16][down:u8]` |
| `0x25` | C -> S | `TouchEvent` | `[slot:u8][phase:u8][x:i32][y:i32]`（`phase: 0=down, 1=move, 2=up, 3=cancel`） |
| `0x26` | C -> S | `PenEvent` | `[phase:u8][flags:u8][x:i32][y:i32][pressure:u16]`（`pressure: 0..1024`, `flags bit0=eraser`） |
| `0x30` | S -> C | `CursorState` | `[visible:u8][x:i32][y:i32]` |
| `0x31` | C -> S | `QueryTextCaret` | 无负载 |
| `0x32` | S -> C | `TextCaretRect` | `[valid:u8][left:i32][top:i32][right:i32][bottom:i32]` |
| `0x40` | 双向 | `ClipboardText` | `[utf8_bytes...]` |
| `0x41` | C -> S | `SetPrivacyMode` | `[enabled:u8]` |
| `0x42` | S -> C | `PrivacyModeState` | `[enabled:u8][code:u8]` |

### 常量定义

- `PROTOCOL_VERSION = 1`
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
