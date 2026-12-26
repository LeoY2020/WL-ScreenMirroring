# WL-ScreenMirroring 线协议 v1

单一 UDP 套接字、双向对称。所有整数均为小端。

## 1. 数据报

```
+-------------------- 24 字节包头 --------------------+--------- 负载 ---------+
| magic | ver | type | flags | hdrLen | session | seq | ts | aux | 明文/密文      |
+----------------------------------------------------+----------------------+
   u32     u8    u8     u8       u8       u32     u32  u32  u32
```

- `magic = 0x314D4C57`（"WLM1"），`ver = 1`，`hdrLen = 24`。
- `seq`：每个方向独立自增，从 1 开始，永不复用；用作 AEAD 的 nonce 计数。
- `ts`：发送方启动后的单调毫秒数，用于 RTT 与抖动估计。
- `aux`：类型相关（控制/输入消息 id、媒体帧 id、Ping 时间戳）。
- 加密包的负载 = `ChaCha20-Poly1305(明文) || tag(16)`。
- 单个数据报不超过 **1200 字节**（媒体分片负载上限 **1140** 字节）。

### 包类型

| 值 | 名称 | 加密 | 可靠性 |
| --- | --- | --- | --- |
| 0x01 | Hello | 否 | 250ms 重传直到应答 |
| 0x02 | HelloAck | 否 | 250ms 重传 |
| 0x03 | Confirm | 否（内含 HMAC） | 250ms 重传 |
| 0x04 | Established | 否（空负载，携带 session） | 单发 |
| 0x05 | Refuse | 否 | 单发 |
| 0x10 | Control | 是 | 累积确认 + 重传 |
| 0x11 | Feedback | 是 | 不重传 |
| 0x12 | Input | 是 | 累积确认 + 重传 |
| 0x20 | MediaVideo | 是 | 不重传（NACK + FEC） |
| 0x21 | MediaAudio | 是 | 同上 |
| 0x30 | Ping | 否 | 500ms 一次 |
| 0x31 | Pong | 否 | 回显 aux |
| 0x32 | Bye | 是 | 单发 |

### flags

`0x01 KEYFRAME`、`0x02 ENCRYPTED`、`0x04 RETRANSMIT`、`0x08 FEC_PARITY`、`0x10 RELIABLE`。

## 2. 握手与配对

```
投屏端                                        显示端
  Hello  (广播/定向, 每 250ms)    ──────────►
                                  ◄──────────  HelloAck
  (两端各自显示 6 位配对码)
  Confirm = HMAC(confirmKey, transcript)  ───►
                                  ◄──────────  Confirm（回显，证明自己也持有同一密钥）
  Established (session = 随机 u32) ─────────►
                                  ◄──────────  Established（回显同一 session）
```

- `transcript = SHA256(len‖Hello ‖ len‖HelloAck)`。
- 共享密钥：`X25519(localPriv, peerPub)` → `HKDF-SHA256(ikm=shared, salt=transcript)`，
  展开 `wlm-v1 c2s` / `wlm-v1 s2c` / `wlm-v1 confirm` 三把 32 字节密钥。
- `confirmKey` 用于 HMAC-SHA256（数据 = `"wlm-v1 confirm" ‖ transcript`）。
- 配对码：`SHA256("wlm-v1 sas" ‖ 小公钥 ‖ 大公钥)` 前 8 字节按小端 u64 取模 1,000,000，补零 6 位。
- 防重放：接收方向维护 64 包窗口，重复或过旧的 `seq` 直接丢弃。

### Hello

```
u8  minVer, u8 maxVer, u8 role(1=投屏端,2=显示端), u8 rsv
[32] pubkey
[4]  salt
[16] peerId = SHA256(pubkey)[0..16]
u32  caps
u8   preferredTransport(0 自动,1 WLAN,2 蓝牙), u8[3] rsv
u16  nameLen, nameLen 字节 UTF-8
```

### HelloAck

```
u8 ver, u8 role, u8[2] rsv
[32] pubkey
[4]  salt
[16] peerId
u32  caps（双方交集）
u8   transport, u8[3] rsv
u16  nameLen, name
```

### 能力位

`1<<0` 硬件 H.264、`1<<1` 硬件 HEVC、`1<<2` 窗口模式、`1<<3` 虚拟显示、`1<<4` 音频、
`1<<5` 输入注入、`1<<6` 光标叠加、`1<<7` HDR、`1<<8` 4K。

## 3. 控制消息（Control）

```
u16 tag + 负载
```

| tag | 名称 | 负载 |
| --- | --- | --- |
| 0x0001 | VideoConfig | u8 preset, u8 codec, u32 bitrateKbps, u16 fps, u16 scalePermille, u16 rsv |
| 0x0002 | SetMode | u8 mode(0 全局,1 仅窗口,2 扩展), u8 displayIndex, u16 rsv, u64 windowId |
| 0x0003 | WindowList | u16 count, count × { u64 id, i32 x, i32 y, u16 w, u16 h, u32 pid, u8 visible, u8[3] rsv, str title } |
| 0x0004 | Cursor | u8 visible, u8 shape, u16 rsv, i32 x, i32 y |
| 0x0005 | RequestKeyframe | 无 |
| 0x0006 | Stats | u32 fps×100, u32 kbps, u16 rttMs, u16 lossPermille, u16 latencyMs, u16 dropped |
| 0x0007 | Stop | u8 code, str reason |
| 0x0008 | ReverseControl | u8 enabled, u8 rsv |
| 0x0009 | DisplayInfo | u8 count, u16 width, u16 height, u16 scalePermille, u16 refreshHz |
| 0x000A | Ping | u32 nonce |

## 4. 输入事件（Input）

| tag | 负载 |
| --- | --- |
| 0x01 MouseMove | u8 rsv, u16 x, u16 y（0..65535，相对于传输内容矩形） |
| 0x02 MouseButton | u8 button(0 左,1 右,2 中,3/4 侧键), u8 down |
| 0x03 MouseWheel | u8 rsv, i16 dx, i16 dy |
| 0x04 Key | u8 rsv, u16 vk, u8 down, u8 modifiers |
| 0x05 Modifiers | u8 state |

`modifiers`：bit0 Shift、bit1 Ctrl、bit2 Alt、bit3 Meta。

## 5. 反馈（Feedback，32 字节定长）

```
u32 refFrameId
u64 nackMask        // bit n = 第 n 个数据分片仍缺失
u32 recvKbps
u16 lossPermille
u16 rttMs
u32 controlAck      // 已连续收到的最大控制消息 id
u32 inputAck
u16 bufferMs
u16 jitterMs
```

## 6. 媒体分片与 FEC

媒体子头 20 字节：

```
u8  stream(0 视频,1 音频)
u8  codec(0 H.264 Annex-B,1 HEVC Annex-B,2 NV12 原始)
u8  parity(0 数据片,1 校验片)
u8  keyframe
u32 frameId
u16 chunkIndex
u16 chunkCount      // 数据片 + 校验片
u16 dataCount
u16 groupSize       // 默认 8
u32 frameLen        // 整帧编码后长度
```

- 数据片按 1140 字节切分，索引 `0..dataCount`。
- 校验片索引为 `dataCount + g`，是第 `g` 组（`groupSize` 个数据片）按字节异或的结果，不足长度补 0。
- 接收端可修复每组内任意单个丢包；修复失败则通过 `Feedback.nackMask` 请求重发，仍失败则请求关键帧。
- 编码输出必须是 Annex-B 起始码格式（`00 00 00 01`），SPS/PPS 随关键帧发送。

## 7. 时序

- 媒体：发送端不做应用层重排，接收端按 `frameId` 组装，落后 12 帧以上的未完成帧直接丢弃。
- 控制/输入：累积确认（`Feedback.controlAck`/`inputAck`），60ms 未确认重传，最多 12 次。
- 保活：每 500ms 一个 Ping，回应 Pong 计算 RTT。
- 统计：每 500ms 由接收端上报 Feedback，发送端据此调整码率（当前实现按反馈的丢包/带宽做上下限约束）。
