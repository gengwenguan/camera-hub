# camera-hub

`camera-hub` 是跨平台 Rust 媒体处理服务，可运行在普通 Linux、LinuxDeploy、
Android/Termux 等环境，不绑定特定手机或设备型号。它接收采集端上传的 H264/AAC，
负责录像、实时分发、可选 ONNX AI 和图片回传；开发板 Web 仍是日常控制入口。

Android APK 可独立运行本机服务，只保留密码、服务与权限设置，业务配置统一在系统浏览器中完成。
入口：[Android 使用与构建](android/README.md) · [工程与文档导航](docs/README.md) · [集成测试](tests/integration/README.md)。

## 当前能力

- 使用一条无 Token 持久 WebSocket 承载 H264、AAC、设备状态和 AI JPEG 回传。
- 开发板只上传 H264 Access Unit 和 AAC ADTS，不上传 Opus 或 fMP4。
- 当前节点将 H264/AAC 零转码封装为 fMP4，供录像、`.idx` 和 fMP4/MSE 直播。
- 仅在 WebRTC 会话存在时启动 AAC→Opus，关闭会话后立即释放转码进程。
- H264 IDR 可直接供 ONNX AI 解码推理，抓拍绘制 person 框后回传开发板。
- 录像、AI、MSE、WebRTC 和 MoQ 使用相互隔离的消费队列。
- Web 提供主机状态、实时直播、协议评测、语音控制、录像回放、AI 相册和节点设置。
- 可选 sherpa-onnx 中文关键词进程在本机离线识别固定命令，调用 HTTP 动作并播报结果。
- 可选 ZipVoice INT8 服务使用授权参考录音生成个人音色回复，并提供匿名访问的
  `/voice-studio` 临时自助合成页面。
- MoQ 使用同进程 MoqService，以 MSF Draft-01 Catalog 和 LOC Draft-04 逐帧发布
  H264/AAC；浏览器通过 UDP/443 WebTransport + WebCodecs 播放，不增加独立 relay。
- [手机远控房间](docs/remote-control.md)：可选的 MoQT draft-22 设备入口。控制端通过 HTTPS
  获取 JPEG 并按帧点击，也可分别订阅 H.264 实时画面和 Opus 播放声音。设备端使用同一条 QUIC 连接。
- 裸公网 IPv6 使用 Let’s Encrypt shortlived IP 证书直接获得浏览器信任并自动续期。
- 核心默认监听标准端口 80/443；Termux 等无 Root 适配器覆盖为 8080/8443。
- [电视控制守护](docs/tv-control.md)：检测局域网电视并通过 ADB 自动恢复 ShellAgent，
  提供远控与 AI 操作指南入口，浏览器关闭后继续运行。

camera-hub 不代理开发板硬件控制。以下能力仍由开发板执行：

- 本地 AWNN AI、VMD 和移动侦测拍照。
- 手动拍照、开发板相册、补光灯、OSD、MQTT 和动作按钮。
- 浏览器到开发板扬声器的语音对讲。
- 浏览器与开发板直接建立的 WebRTC 会话。

## 整体架构

camera-hub 页面由 camera-hub 自身提供，展示 camera-hub 的服务状态、实时流、AI 相册、配置和录像。
开发板页面由开发板自身提供，不经过 camera-hub 代理。

```mermaid
flowchart LR
    B[浏览器]
    H[camera-hub<br/>通用计算节点]
    C[V831 开发板<br/>camera-rust]
    D[(camera-hub data)]
    A[ONNX Runtime<br/>YOLOX-Nano]

    B -->|HTTP(S)<br/>Web / API| H
    B -->|节点状态/配置/录像回放/AI 相册| H
    B <-->|MSE / WebRTC 实时流| H
    B -->|开发板 Web/配置/相册| C
    B <-->|MSE / WebRTC<br/>声音/日志/对讲| C

    C -->|无 Token 持久 WebSocket<br/>H264 + AAC + 状态| H
    H -->|AI JPEG| C
    H -->|实时广播同一 fragment| B
    H -->|MP4 + idx| D
    H -->|H264 IDR 直接解码| A
    A -->|Person 事件/抓拍| D
    C -->|AI JPEG 写入本地 snapshot| C
    B -->|远端录像回放| H
    H --> D
```

### 数据面

```mermaid
flowchart TD
    ENC[V831 H264/AAC 编码]
    LOCALMUX[开发板本地 fMP4 muxer]
    REMOTEMUX[camera-hub H264/AAC → fMP4]
    LOCAL[开发板本地直播/录像]
    QUEUE[512 帧 / 8 MiB 有界队列]
    LINK[CHP1 双向 WebSocket]
    HUB[camera-hub 媒体接收]
    FRAMES[H264 / AAC 帧总线]
    RECORD[可选 camera-hub MP4 + idx]
    AI[FFmpeg 解码 IDR + YOLOX-Nano]
    RTC[camera-hub webrtc-rs]
    PHOTO[camera-hub AI JPEG]

    ENC --> LOCALMUX
    LOCALMUX --> LOCAL
    ENC --> QUEUE
    QUEUE --> LINK
    LINK --> HUB
    HUB --> FRAMES
    FRAMES --> REMOTEMUX
    REMOTEMUX --> RECORD
    REMOTEMUX -->|camera-hub Web MSE| VIEWER
    FRAMES -->|H264 IDR| AI
    FRAMES -->|H264| RTC
    FRAMES -->|AAC 按需转 Opus| RTC
    RTC -->|camera-hub WebRTC| VIEWER
    AI -->|超过阈值且满足冷却| PHOTO
    PHOTO -->|同一 WebSocket 下行| LINK
    LINK -->|原子写入 snapshot| LOCAL
    VIEWER[浏览器]
```

上传队列与开发板本地采集、直播、录像隔离。camera-hub 网络异常时允许丢弃旧帧，不会
阻塞编码回调。上行只有 H264/AAC；camera-hub 使用 FFmpeg `delay_moov` 和
`aac_adtstoasc` 零转码生成 fMP4，视频 timescale 固定为 90000。Opus 仅在
camera-hub WebRTC 会话期间按需生成。

### 连接行为

开发板配置非空 camera-hub URL 后即持续建立 WebSocket 并上传，不再提供处理模式、
功能开关或旧 HTTP 回退。断线时每秒重连，帧队列最多保留 512 项或 8 MiB，允许
丢弃旧数据但不阻塞本地采集、直播和录像。开发板本地 AI/VMD/录像只遵循各自配置，
不再因 camera-hub 连接状态自动切换。

### 控制面

| 功能 | 浏览器请求目标 | 实际执行位置 |
|---|---|---|
| camera-hub 页面、状态与配置 | camera-hub | camera-hub |
| camera-hub 录像、ONNX AI、AI 照片 | camera-hub 本地 API | camera-hub |
| camera-hub fMP4/MSE 直播（流畅兼容） | 浏览器连接 camera-hub | camera-hub 从 H264/AAC 生成 fMP4 |
| camera-hub HTTP-FLV 直播（TCP 对照） | 浏览器连接 camera-hub | Rust 原生 FLV mux，mpegts.js 播放 |
| camera-hub WebRTC 直播（低延时） | 浏览器连接 camera-hub | H264 直送，AAC 按需转 Opus |
| 四协议并行评测 | 浏览器连接 camera-hub | 同步启动 MSE、HTTP-FLV、WebRTC、MoQ 并统计真实渲染指标 |
| 开发板 Web、配置、相册与硬件控制 | 浏览器直连 | 开发板 |
| MSE、声音、日志、对讲 | 浏览器直连 | 开发板 |
| 开发板 WebRTC 音视频 | 浏览器直连 | 开发板 |

### WebRTC 路径

开发板 Web 的 WebRTC 直播直接执行：

```text
浏览器 ↔ 开发板 /api/webrtc/offer ↔ 开发板 webrtc-rs
```

camera-hub Web 的 WebRTC 直播执行：

```text
V831 H264/AAC → CHP1 WebSocket → camera-hub AAC→Opus → webrtc-rs → 浏览器
```

浏览器通过 `POST /api/v1/devices/:id/webrtc/offer` 与 camera-hub 交换 SDP，请求可携带预先生成的 `session_id`，响应返回 `sdp` 和 `session_id`。关闭必须带对应 ID，旧会话关闭请求不会影响新连接。之后使用
IPv6 ICE/DTLS/SRTP 直连 camera-hub。该路径不等待 fMP4 fragment，fMP4/MSE 直播则继续使用
fMP4/MSE。

### CHP1 设备链路

```text
GET /api/v1/devices/:id/link
Upgrade: websocket
```

媒体上行允许匿名连接；私有 AI JPEG 下行要求有效的网页登录会话，或匹配该设备
的专属 Token。设备 Token 由服务端环境变量 `CAMERA_HUB_DEVICE_LINK_TOKENS`
配置为 JSON 对象，例如 `{"front":"<至少32字符的随机Token>"}`；开发板连接
`/api/v1/devices/front/link?token=<URL编码后的Token>`。Token 不能跨设备使用；
未配置或校验失败时仍可上传媒体及同步时钟，但不会回传照片。

媒体上行使用 CHP1 v2 的 32 字节网络序头：

```text
magic "CHP1" | kind u8 | version u8 | flags u16
sequence u32 | pts_us i64 | payload_length u32
capture_epoch_us i64 | payload
```

`pts_us` 是音视频同步使用的单调媒体时间；`capture_epoch_us` 是采集端收到编码完成
回调时的 UTC 微秒，用于端到端延迟评测。camera-hub 仍兼容无
`capture_epoch_us` 的 CHP1 v1，v1 会退化为节点接收 UTC。AI JPEG 下行继续使用 v1。

| kind | 方向 | 内容 |
|---|---|---|
| `1` | 开发板 → camera-hub | H264 Access Unit，`flags & 1` 表示关键帧 |
| `2` | 开发板 → camera-hub | AAC ADTS |
| `0x81` | camera-hub → 开发板 | 文件名 + AI JPEG |

文本消息只承载 `hello`。开发板每 10 秒更新固件版本、IPv6 和最后已同步照片；
camera-hub 由此更新设备在线状态并避免重连后重复回传历史 JPEG。

默认本地语音的四个空调动作经过主服务统一维护影子状态与定时，再交给 IR worker
发送。启动时仅迁移系统管理的旧 IR URL，自定义 URL 保留；内部语音凭据每次启动
更新，接口要求本机来源与凭据同时匹配。所有红外状态仍为发送后的预期状态，
`physical_confirmed=false`，不表示空调真实执行确认。

## 运行与数据目录

核心程序不依赖特定设备型号、Linux 发行版或 init 系统。默认使用标准端口 80/443
和当前工作目录下的相对路径；无 Root 平台由部署适配器覆盖监听端口：

| 配置 | 默认值 |
|---|---|
| HTTP | `[::]:80` |
| HTTPS | `[::]:443` |
| 数据目录 | `./camera-hub-data` |
| 运行状态 | `./camera-hub-state` |
| AI 资源 | `./camera-hub-ai`，默认关闭 AI |

生产环境通过 `CAMERA_HUB_` 环境变量覆盖，不需要修改代码：

```bash
CAMERA_HUB_BIND=[::]:80
CAMERA_HUB_TLS_BIND=[::]:443
CAMERA_HUB_TLS_CERT=/srv/camera-hub/state/cert.pem
CAMERA_HUB_TLS_KEY=/srv/camera-hub/state/key.pem
CAMERA_HUB_DATA_DIR=/srv/camera-hub/data
CAMERA_HUB_SETTINGS_FILE=/srv/camera-hub/state/settings.json
CAMERA_HUB_QQ_CONFIG_FILE=/srv/camera-hub/state/qq.json
CAMERA_HUB_AIRCON_CONFIG_FILE=/srv/camera-hub/state/aircon.json
CAMERA_HUB_HTTP_PROXY_CONFIG_FILE=/srv/camera-hub/state/http-proxy.json
CAMERA_HUB_COMPONENT_MANAGER_ENABLED=true
CAMERA_HUB_COMPONENTS_FILE=/srv/camera-hub/state/components.json
CAMERA_HUB_LOG_DIR=/srv/camera-hub/log
CAMERA_HUB_ASSET_CACHE_DIR=/srv/camera-hub/assets
CAMERA_HUB_IR_BIND=127.0.0.1:39182
CAMERA_HUB_IR_URL=http://127.0.0.1:39182
CAMERA_HUB_IR_DEVICE=/dev/peel_ir
CAMERA_HUB_VOICE_CONFIG_FILE=/srv/camera-hub/state/voice.json
CAMERA_HUB_VOICE_STATUS_FILE=/srv/camera-hub/state/voice-status.json
CAMERA_HUB_VOICE_EVENTS_FILE=/srv/camera-hub/data/voice/events.jsonl
CAMERA_HUB_VOICE_COMMAND_FILE=/srv/camera-hub/state/voice-command.json
CAMERA_HUB_VOICE_MODEL_DIR=/srv/camera-hub/voice/models/sherpa-onnx-kws-zipformer-wenetspeech-3.3M-2024-01-01
CAMERA_HUB_TTS_URL=http://127.0.0.1:39081
CAMERA_HUB_TTS_TOKEN=<random-internal-token>
CAMERA_HUB_TTS_MODEL_DIR=/srv/camera-hub/voice/models/sherpa-onnx-zipvoice-distill-int8-zh-en-emilia
CAMERA_HUB_TTS_VOCODER=/srv/camera-hub/voice/models/vocos_24khz.onnx
CAMERA_HUB_TTS_DATA_DIR=/srv/camera-hub/data/voice/tts
CAMERA_HUB_TTS_MAX_DATA_BYTES=536870912
CAMERA_HUB_AI_RUNTIME=/srv/camera-hub/ai/lib/libonnxruntime.so
CAMERA_HUB_AI_MODEL=/srv/camera-hub/ai/yolox_nano.onnx
```

Web 可修改的 AI、录像和清理策略保存在 `CAMERA_HUB_SETTINGS_FILE`。监听地址、
证书和文件路径属于部署级配置，始终由命令行或环境变量管理。使用 80/443 时可由
反向代理转发，或在支持 capability 的 Linux 上授予 `CAP_NET_BIND_SERVICE`；
Termux 等无 Root 环境直接使用 8080/8443。

数据目录结构与平台无关：

```text
<data-dir>/
├── <device_id>/
│   ├── record/
│   │   └── YYYYMMDD/
│   │       ├── YYYYMMDD_HHMMSS.mp4
│   │       └── YYYYMMDD_HHMMSS.mp4.idx
│   └── snapshot/
│       └── YYYYMMDD/
│           └── YYYYMMDD_HHMMSS_NNN.jpg
└── voice/
    └── events.jsonl
```

数据目录应保持私有，不要放入允许匿名列目录或写入的文件服务根目录。

## API

当前设备接口：

```text
GET  /api/v1/devices/:id/link
```

以下为主要 Web/API 接口。管理接口使用登录 Cookie 鉴权；设备链路、健康检查、
证书和 ACME 端点保持公开：

```text
GET  /api/v1/devices
GET  /api/v1/media/status
GET  /api/v1/settings
PUT  /api/v1/settings
GET  /api/v1/ai/status
GET  /api/v1/qq
PUT  /api/v1/qq
POST /api/v1/qq/push-token
POST /api/v1/qq/test
GET  /api/v1/voice
PUT  /api/v1/voice
POST /api/v1/voice/test
PUT  /api/v1/voice/reference
DELETE /api/v1/voice/reference
GET  /api/v1/assets
POST /api/v1/assets/:asset/install
GET  /api/v1/components
POST /api/v1/components/:component/:action
PUT  /api/v1/components/:component/autostart
GET  /api/v1/ir
POST /api/v1/ir/actions/:action
POST /api/v1/aircon/commands
POST /api/v1/aircon/integration-token
GET  /api/v1/integrations/aircon/command
POST /api/v1/integrations/aircon/command
POST /api/v1/public/voice-studio/session
PUT  /api/v1/public/voice-studio/reference
POST /api/v1/public/voice-studio/synthesize
GET  /api/v1/system/status
GET  /api/v1/moq/status
GET  /api/v1/devices/:id/live              # WebSocket fMP4 实时流
GET  /api/v1/devices/:id/live.flv          # HTTP chunked FLV 实时流
POST /api/v1/devices/:id/webrtc/offer      # camera-hub WebRTC Offer/Answer
DELETE /api/v1/devices/:id/webrtc/offer?session_id=:session_id  # 只关闭对应会话
GET  /api/v1/devices/:id/photos            # camera-hub AI 相册列表
DELETE /api/v1/devices/:id/photos          # 清空该设备在 camera-hub 的 AI 照片
DELETE /api/v1/devices/:id/photos/:name    # 删除单张 camera-hub AI 照片
GET  /api/v1/devices/:id/records/days
GET  /api/v1/devices/:id/records/:date
GET  /photos/:id/:name                     # camera-hub AI 原图
GET  /certificate.sha256                   # MoQ 开发证书 SHA-256 pin
GET  /.well-known/acme-challenge/:token     # ACME HTTP-01
```

camera-hub 录像播放地址为 `GET /records/:id/:date/:name`，支持 HTTP Range。Web 页面和
设备 WebSocket 均不启用鉴权。

## AI 推理

AI 是可选能力，核心媒体接收、录像、MSE 和 WebRTC 不依赖 ONNX Runtime。通用默认
配置关闭 AI；部署节点提供兼容本机 ABI 的 ONNX Runtime 动态库和模型后再启用：

```text
推理框架：ONNX Runtime CPU
Rust 接入：ort crate（运行时动态加载）
检测模型：YOLOX-Nano ONNX，输入 416x416
检测类别：只保留 COCO class 0（person）
解码方式：FFmpeg 直接解码最新 H264 IDR Access Unit
```

`CAMERA_HUB_AI_RUNTIME` 必须指向当前平台可加载的 `libonnxruntime.so`。Linux
AArch64/glibc、Android/Termux Bionic 和其他平台的动态库不能混用。Termux 初次部署
会保持 AI 关闭；媒体和录像可直接运行，AI 运行时单独安装后再从 Web 开启。

```bash
CAMERA_HUB_AI_ENABLED=true
CAMERA_HUB_AI_RUNTIME=/srv/camera-hub/ai/lib/libonnxruntime.so
CAMERA_HUB_AI_MODEL=/srv/camera-hub/ai/yolox_nano.onnx
CAMERA_HUB_AI_INTERVAL_MS=1000
CAMERA_HUB_AI_THRESHOLD=0.30
CAMERA_HUB_AI_MIN_PERSON_AREA_RATIO=0.02
CAMERA_HUB_AI_MIN_SNAPSHOT_SECONDS=10
CAMERA_HUB_AI_SNAPSHOT_MAX_COUNT=500
CAMERA_HUB_AI_SNAPSHOT_QUALITY=95
```

## 本机语音控制

LinuxDeploy 适配器通过 `camera-hub worker voice` 运行语音识别组件。它使用 sherpa-onnx
中文 Zipformer KWS INT8 模型持续读取 48 kHz 单声道 PCM，并在内部重采样到
16 kHz。主服务内置组件管理器，负责 Web 配置、状态、启停、自启和异常拉起；
关键词模型异常不会影响直播和录像。

Web 的“语音控制”页面支持为同一操作配置多个触发短语，并统一设置成功回复、
GET/POST URL、JSON 请求体、boosting score、触发阈值、冷却时间和 0–100 的播报
音量。新命令的触发阈值默认是 `0.05`，可按 `0.01` 精度在 `0.01–0.95` 间调整。
全局和单命令冷却时间默认都是 `500ms`。播报音量只调整 `espeak-ng` 生成的回复，
不修改系统全局播放音量。配置保存在
`CAMERA_HUB_VOICE_CONFIG_FILE`，触发记录写入
`CAMERA_HUB_VOICE_EVENTS_FILE`。没有录入参考声音时，由 `espeak-ng` 生成中文回复并
通过 ALSA 播放。录入后，`camera-hub worker tts` 组件使用 ZipVoice distill INT8
生成个人音色 WAV；重新录入或修改回复会重新预生成所有命令回复及统一失败回复，
命令触发时优先播放缓存。TTS 不可用时自动回退 `espeak-ng`。

参考声音必须完整朗读页面给出的固定文稿。浏览器会将录音转换为 24 kHz、单声道、
16-bit PCM WAV；后端限制时长为 3–20 秒、文件不超过 1 MiB。参考声音、文稿和缓存
保存在 TTS 私有数据目录，文件权限为 `0600`。

公网声纹工作室位于 `/voice-studio`，与 camera-hub Web 共用 80/443。管理页的
“公共语音”子页面显示由 `CAMERA_HUB_PUBLIC_DOMAIN` 生成的规范 URL，并可随时关闭
或重新开放匿名访问；关闭时页面和公共 API 都返回 404。页面打开后自动创建 24 小时
签名匿名会话，服务重启后会话仍然有效，各会话的声音相互隔离，不设置会话数或生成
次数配额。模型推理仍按硬件约束全局串行；忙时立即返回 429，不保留无界等待请求。
参考 WAV、文本长度和输出文件大小保留格式边界。模型服务默认仅监听
`127.0.0.1:39081`，不直接暴露公网。

TTS 数据目录默认最多使用 512 MiB，可通过 `CAMERA_HUB_TTS_MAX_DATA_BYTES` 调整。
达到预算时先清理最旧缓存，再清理最旧的公网临时 profile；默认管理声纹不会被容量
清理。公网请求仍没有用户级次数限制，该预算只用于防止匿名流量耗尽设备磁盘。

ZipVoice、KWS 和 YOLO 使用同一个跨进程推理锁。MI6 本机只允许一个 TTS 任务且不
排队，忙时调用方需要稍后重试；缓存未命中时会在整个生成期间暂停 KWS/YOLO 推理，
缓存命中不执行模型推理。面向持续公网使用时，应在独立 CPU/GPU 节点运行
`camera-hub worker tts`，通过 HTTPS 反向代理后再设置 `CAMERA_HUB_TTS_URL`；客户端会拒绝
非回环地址上的明文 HTTP，避免参考声音在网络中裸传。`/voice-studio` 在没有本地
证书时只允许回环访问，非本机请求返回 426。

语音与 TTS worker 异常退出后由内置组件管理器自动重启。管理页的“服务状态”
子页面可以设置开机自启并执行启动、停止和重启；启动 Voice 前会先等待 TTS 健康。
测试请求超过 60 秒后不再执行；事件日志达到 4 MiB 时保留一份滚动历史，Web 查询
只读取当前日志尾部。

同一页面可按需安装 KWS、自然语言识别（流式 Zipformer）和 TTS/Vocos 模型。
AssetManager 只接受程序内置的固定
资源清单，下载时检查预期大小和 SHA-256，拒绝不安全归档路径，并在磁盘空间检查后
使用同文件系统临时目录原子替换。下载和解压期间 worker 保持运行，仅在最终提交时
短暂停止；安装完成后按原运行状态重新初始化。模型缓存目录由
`CAMERA_HUB_ASSET_CACHE_DIR` 指定。sherpa 原生库、`espeak-ng`、设备音频路由和系统
权限仍由平台安装器提供，Web 不执行 root 命令。

### 红外空调控制

在带 `/dev/peel_ir` 的 LinuxDeploy 设备上，内置组件管理器会运行
`camera-hub worker ir`。该 worker 只监听 `127.0.0.1:39182`，主 Web 通过登录鉴权
后的 `/api/v1/ir/actions/:action` 转发固定动作，也可通过
`/api/v1/aircon/commands` 设置 17–30°C、制冷/抽湿/制热/自动模式和 ECO。所有输入
都会转换为完整 RN02S 状态，不接受任意 URL、原始字节或自定义波形。驱动输出限制
载波频率、脉冲数量、单段时长、总时长和发送频率。

Web 空调页以遥控器形式提供电源、温度、制冷、抽湿、制热、自动、ECO 和定时控制。
遥控器正面的定时按钮可设置延迟开机或关机，并在任务列表查看状态或取消。
每次成功发送红外后，仍需用户观察实体空调并确认是否实际生效。系统持久化开机、
关机、四种模式、升降温和 ECO 开关共 10 项验收状态；未全部通过时，外部空调接口
保持关闭并返回 `403`。全部通过后仍需用户显式启用，启用时生成全新 Token；撤销任一
验收项会立即关闭接口，使现有 URL 停止工作。本机网页控制和本地语音不受该门禁影响。

正式动作使用 RN02S：`ac-on` 为制冷 26°C、自动风并开启 ECO；`ac-cool` 为制冷
26°C 并明确关闭 ECO；`ac-dry` 为抽湿 26°C 并明确关闭 ECO；`ac-off` 使用已验证
的关机方案 B。旧 `ac-on-no-eco` URL 继续映射到 `ac-cool`。启动时会以只追加方式
合并“开空调”“制冷模式”“抽湿/除湿模式”“关空调”等多组说法，不覆盖已有用户
命令的 URL、回复和参数。

空调状态、外部集成 Token 和定时任务持久化到
`CAMERA_HUB_AIRCON_CONFIG_FILE`。定时由 camera-hub 调度，支持最长 30 天的
`delay_minutes` / `execute_at_epoch` 和最长 7 天的 `auto_off_minutes`，因此不依赖
未验证的空调内置定时红外字段。红外没有状态回读，Web 显示的是最近成功发送后的
影子状态。

完成实体功能验收并启用后，外部 AI 助手可使用独立 Token 调用动态命令。标准客户端
使用 HTTPS、Bearer Token 和 JSON POST；只需触发 URL 的客户端可调用兼容 GET：

```bash
curl -G 'https://hub.example/api/v1/integrations/aircon/command' \
  --data-urlencode "token=$CAMERA_HUB_AIRCON_TOKEN" \
  --data-urlencode 'operation=set' \
  --data-urlencode 'temperature_c=24' \
  --data-urlencode 'mode=cool' \
  --data-urlencode 'eco=false' \
  --data-urlencode 'auto_off_minutes=120'
```

相对调温使用 `operation=adjust_temperature&delta_c=-2`；延迟关机使用
`operation=off&delay_minutes=120`；取消全部待执行任务使用
`operation=cancel_all`。

检测照片写入 `<data-dir>/<device_id>/snapshot/YYYYMMDD/`，并经同一设备 WebSocket
回传开发板相册。照片使用推理时的同一帧，按 YOLOX 输出执行 person 框解码和 NMS，
只保留面积达到原图 `CAMERA_HUB_AI_MIN_PERSON_AREA_RATIO` 比例的框，再对抓拍 JPEG
绘制识别框，不改写直播视频。普通 FFmpeg 另绘制置信度文字，Android 内置精简 FFmpeg
只绘制框以避免依赖未打包的 `drawtext` 滤镜。默认值 `0.02` 表示框面积至少占画面 2%；
Web 设置页使用百分比显示，设为 `0` 可关闭面积过滤。

每台设备的 AI 照片独立执行数量限制，只保留最新
`CAMERA_HUB_AI_SNAPSHOT_MAX_COUNT` 张，默认每设备最多 500 张。修改 Web 设置后
立即清理，成功抓拍后和每小时也会重新检查。`CAMERA_HUB_AI_SNAPSHOT_QUALITY`
使用 1–100 的直观质量值，默认 95 对应原有 FFmpeg JPEG `q:v=3`，因此升级后默认
画质与文件大小不变。

Web AI 相册支持删除单张或清空当前设备照片。删除只作用于 camera-hub 本地
`snapshot` 目录，不会反向删除此前已经同步到开发板相册的副本。

## QQ 机器人

Web 的“QQ 机器人”页面配置 AppID、AppSecret、默认目标群和外部推送 Token。
主进程通过 QQ Gateway WebSocket 维持机器人在线，并从加群或群消息事件中登记
`group_openid`。AppSecret 只写入权限为 `0600` 的
`CAMERA_HUB_QQ_CONFIG_FILE`；配置查询不会返回原始密钥。
群聊、群聊 @ 和单聊消息事件会保留在进程内存中，Web 页面显示最近 10 条；
消息不会写入配置文件，服务重启后列表清空。
新生成的 Push Token 会保存在同一个 `0600` 配置文件中，并持续显示在已登录的
Web 管理页面；页面同时生成包含当前地址和 Token 的可复制 cURL 示例。

外部程序使用独立 Push Token 发送纯文本消息，不接触 AppSecret 或 QQ Access Token：

```bash
curl -X POST https://hub.example/api/v1/integrations/qq/notify \
  -H "Authorization: Bearer $CAMERA_HUB_QQ_PUSH_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"target":"default","content":"任务执行完成"}'
```

该接口不使用 Web 登录 Cookie；配置 Token 后必须携带 Bearer 凭据。部署存在 HTTPS
监听时，HTTP 请求会被拒绝。消息只允许发往 Gateway 事件已经登记的群，`target`
可使用 `default`、群别名或已登记的 `group_openid`。

## Web 管理界面

Web 是独立的轻量运维页面，不复制开发板完整控制台，提供运行概览、实时直播、
协议评测、录像回放、AI 相册和节点设置：

- fMP4/MSE 直播使用约 1 秒 fMP4 fragment + MSE，偏向流畅性和浏览器兼容性。
- HTTP-FLV 直播使用 Rust 原生 FLV mux 与 `mpegts.js`，作为 TCP 直播对照链路。
- WebRTC 直播使用 `webrtc-rs`，H264 直送且 AAC 按需转为 Opus，偏向低延时。
- 协议评测同步启动 MSE、HTTP-FLV、WebRTC 和 MoQ，停止时统一释放四路会话。
- 展示当前主机 CPU、负载、内存、进程 RSS、数据盘和服务运行时长。
- 管理 ONNX AI、录像分片、保留天数和容量上限。
- 管理 QQ Gateway、目标群和外部消息推送凭据。
- 录像支持 MSE、`.idx`、HTTP Range 和 24 小时总时间轴。
- AI 相册读取当前 camera-hub 节点保存的检测抓拍。

### 协议评测口径

- 首帧出图：点击开始到第一帧进入浏览器合成器；MoQ 以 Canvas 完成绘制为准。
- 编码后端到端延迟：采集端 H264 编码完成 UTC 到浏览器实际渲染 UTC；不包含
  传感器曝光、ISP 和 H264 编码耗时。
- 卡顿分级：相邻视频渲染帧间隔分别超过 100/250/500 ms 时，记为微卡顿、
  可感知卡顿和严重卡顿。
- 额外卡顿时长：超阈值帧间隔扣除 30fps 正常帧周期，页面隐藏期间不统计。

MSE、HTTP-FLV 和 WebRTC 使用 `requestVideoFrameCallback`；MoQ 在
`@moq/watch` Canvas 的 `drawImage` 完成后发送帧事件。媒体时间通过各协议首个实时
IDR 锚点映射回 FrameHub，MoQ/LOC 直接使用源 PTS。浏览器时钟通过评测状态 API 的
最小 RTT 样本校准到 camera-hub；CHP1 v2 使用类似 NTP 的四时间戳双向交换校准
开发板与 camera-hub 的时钟偏差，不会将单向网络时延误计为时钟差。CHP1 v1 只能
统计 camera-hub 接收到浏览器渲染的估算延迟。

FrameHub 会在源 AAC 与 H264 时间轴相差超过 100 ms 时，将 AAC 平滑校正到视频时钟
域，避免声卡采样时钟长期漂移影响 MoQ 的音视频同步。

这里不把 H264 SEI 作为统一测量入口，因为浏览器的 MSE、HTTP-FLV 和 WebRTC
解码后渲染 API 无法读取压缩码流 SEI；CHP1 v2 可以同时覆盖四条播放路径。

### Web 源码与生成目录

- `web-src/` 是唯一源码目录，包含 `static/` 手写资源、TypeScript 播放器和 npm 配置。
- `web/` 由 `cd web-src && npm run build` 完整生成，并由 Rust `include_str!` 嵌入。
- 生成结果保留在仓库中，使目标设备构建 Rust 时不需要安装 Node.js。

开发时只修改 `web-src/`，不要直接修改 `web/`。详细约定见
[web-src/README.md](web-src/README.md)。

标准访问地址：

```text
http://[hub-ipv6]/
https://[hub-ipv6]/
```

Termux 等无 Root 平台由适配器覆盖为 8080/8443。HTTPS 使用自签名证书时，浏览器首次访问需要确认；
生产环境建议使用可信域名证书。

## 依赖来源

- Rust registry 依赖由 `Cargo.lock` 固定，构建使用 `--locked`。
- WebRTC 直接引用公开 GitHub 仓库的固定 commit，不依赖开发机相邻目录。
- `vendor/moq-native` 只保留上游尚未支持的 `ring` feature 补丁，来源和差异记录在
  [`vendor/README.md`](vendor/README.md)；`web-transport-quinn` 直接来自 crates.io。
- Web 依赖由 `package-lock.json` 固定。
- 手机房间的 MoQ 0.22 / kuic 0.1.1 采用固定归档加补丁；直接 Cargo 构建前运行
  `python3 moq/prepare-deps.py`。Android 构建会自动执行。见 [补丁说明](moq/README.md)。
- 语音模型、AI 资源和 ACME 工具均固定版本并在使用前校验 SHA-256。

## 部署适配器

核心程序保持平台无关，`deploy/` 只保存各平台的安装和自启动策略：

| 环境 | 入口 | 默认端口 | 自启动 |
|---|---|---|---|
| 普通 Linux | 手工环境变量或自建 systemd | 80/443 | 由发行版管理 |
| 小米 6 / LinuxDeploy | `deploy/mi6/` | 80/443 | `rc.local` |
| 无 Root Android/Termux | `deploy/termux/` | 8080/8443 | Termux:Boot |

### 通用 Linux

```bash
python3 moq/prepare-deps.py
cargo build --release --bin camera-hub
CAMERA_HUB_DATA_DIR=/srv/camera-hub/data ./target/release/camera-hub server
```

程序运行时需要 FFmpeg；启用 AI 时还需要与当前系统 ABI 匹配的 ONNX Runtime。
需要内置 TTS/Voice worker 时使用 `--features voice-workers` 构建。无论启用哪些
组件，发布产物都只有一个 `camera-hub` 可执行文件。

平台安装器可调用 `camera-hub setup mi6 --home /home/android` 原子初始化用户级
目录和环境文件；该命令保留已有配置和密钥，只补充缺失默认值。

### 小米 6 / LinuxDeploy

设备安装适配器位于 `deploy/mi6`，说明见
[MI6 / LinuxDeploy 适配器](deploy/mi6/README.md)。SSH、源码同步和远端构建属于
开发工作流，统一放在 `scripts/dev`：

只将当前源码同步到目标节点，不构建或重启：

```bash
scripts/dev/mi6-deploy.sh sync
```

目标地址变化时可临时覆盖连接参数：

```bash
HUB_HOST=其他主机名 HUB_USER=android \
    scripts/dev/mi6-deploy.sh sync
```

完整构建、安装并重启服务：

```bash
HUB_HOST=mi6.gwghome.site HUB_USER=android HUB_PASSWORD=... \
    scripts/dev/mi6-deploy.sh push
```

设备适配器负责 `/home/android` 路径、80/443 capability、MI6 音频路由和
`rc.local`，这些都不是 camera-hub 核心程序的硬依赖。KWS、ZipVoice 和 Vocos
模型由 Web AssetManager 按需安装，不再由部署脚本预下载。AI 相册迁入
AssetManager 前，新安装默认关闭 AI，MI6 开发环境可临时执行
`scripts/dev/mi6-deploy.sh provision-ai` 预置固定版本资源。

旧 LinuxDeploy 适配器仍保留 `camera-hub-acme-edge` 兼容脚本，通过 HTTP-01 申请
V831 域名 shortlived 证书。启用下面的进程内任务时必须关闭旧脚本调度。
旧部署选项如下：

```text
CAMERA_HUB_EDGE_ACME_ENABLED=true
CAMERA_HUB_EDGE_DEVICE_ID=v831cam
CAMERA_HUB_EDGE_SSH_USER=root
CAMERA_HUB_EDGE_SSH_KEY=/home/android/.ssh/camera-hub-edge-acme-rsa
CAMERA_HUB_EDGE_RUNTIME_DIR=/root/maix_dist
```

上述旧脚本使用 SSH 下发；下面的原生任务复用设备 WS。

#### 进程内证书自动续期

Rust 主进程内置 ACME/DNS-01 后台任务，默认关闭。配置路径由
`CAMERA_HUB_CERTIFICATES_CONFIG_FILE` 指定，默认 `camera-hub-state/certificates.json`：

```json
{
  "enabled": true,
  "email": "",
  "local_domain": "mi6.gwghome.site",
  "edge": {
    "domain": "v831.gwghome.site",
    "device_id": "v831cam"
  },
  "interval_seconds": 43200,
  "retry_seconds": 300,
  "dns_wait_seconds": 60
}
```

仅需本机续期时省略 `edge`，仅需 V831 时留空 `local_domain`。
DNSPod 凭据和主域名读取现有 DDNS JSON；不要求 DDNS 已启用或 worker 在线。
DNS 凭据需要目标主域名上的 `dnspod:CreateRecord`、`dnspod:DeleteRecord` 权限；
仅有 DDNS 的 `ModifyRecord` 权限不足以完成续期。任务只删除本轮创建的 TXT 记录，失败或进程中断后
通过持久记录再次清理。默认 CA 为 Let’s Encrypt production，V831 订单使用 `shortlived`
profile。本机常规 90 天证书提前 30 天续期；其他证书按实际有效期的最后三分之一续期，
最多提前 30 天。V831 约 7 天证书因此提前约 2.3 天续期。

每个域名单独处理，失败不阻止其他域名。已签发证书先存入私有缓存，再同步本机或 V831；
同步失败不会重复申请。HTTPS 在证书更新后热加载，首次签发完成后自动开启监听，
不重启主进程。V831 通过现有无 Token 的设备 WS 接收证书包，验证私钥匹配并热加载
HTTPS/WSS 上下文，返回匹配证书包指纹的确认后才算部署成功。设备离线、拒绝安装或
确认超时会重试缓存；重连后声明已加载指纹，相同版本无需重复安装。
账号、缓存、配置和清理记录为 `0600`，两端启动时可恢复证书双文件写入中断。
完整消息与版本协议见 [设备连接上的证书同步](docs/deployment/device-certificate-sync.md)。

新设备优先使用 [HTTPS 与本机 CSR 同步](docs/deployment/unified-device-certificates.md)：
DDNS 页提供独立证书管理 Token、三字段接入说明和服务管理。新通道不下发设备私钥；
登记进入新通道的域名退出旧 WS 证书下发，未迁移设备保持兼容。

认证接口：`GET /api/v1/certificates` 查看配置与状态，`PUT` 保存完整配置并立即检查，
`POST /api/v1/certificates/check` 提交 `{}` 按阈值检查。显式提交 `{"force":true}`
会强制申请新证书，用于部署验收；日常使用页面“立即检查”即可。
迁移时先暂停旧循环，启用内置任务并验证真实签发；成功后移除旧启动项，
失败时恢复原调度。MI6 APK 的部署验收见
[独立证书续期切换](docs/deployment/independent-acme-deployment.md)。
现有证书尚未到期时的普通检查不会验证 DNS 凭据的创建、删除权限。
测试可配置 `directory` 与 `dnspod_endpoint` 指向本地模拟服务。

#### DNSPod 多设备 DDNS

LinuxDeploy 适配器通过 `camera-hub worker ddns` 运行 DDNS 组件。它从指定网卡选择稳定的公网
`/64` IPv6 地址，保留每台设备配置的后 64 位，并自动创建、更新和删除 DNSPod 默认线路
AAAA 记录。临时、deprecated、tentative 和 DAD 失败地址不会被选中。

DDNS 在 camera-hub Web 的“DDNS”页面配置。配置和状态分别保存到：

```text
/home/android/.config/camera-hub-ddns.json
/home/android/.config/camera-hub-ddns-status.json
```

配置文件包含 DNSPod SecretKey，由服务原子写入并固定为 `0600`；Web 只显示密钥
是否已配置，不会回读。旧版 `camera-hub-ddns.env` 会在首次部署新版时自动迁移。

组件默认随主服务启动，也可在 DDNS 页面设置自启或执行启动、停止、重启。Web 中
关闭 DDNS 功能后，worker 只等待配置变化，不访问 DNSPod；保存配置或点击“立即
对账”后会立即重新加载，无需 SSH 或重启进程。页面还可以在写入 DNSPod 前预览
当前公网前缀和各条目标地址。

在 Web 中新增、删除或重命名记录后，点击“保存”即可同步腾讯云，无需再到控制台操作。
新增记录不存在时调用 `CreateRecord`，已有记录调用 `ModifyRecord`；移除的记录调用
`DeleteRecord`。需要 DNSPod 凭据具有 `DescribeRecordList`、`CreateRecord`、
`ModifyRecord` 和 `DeleteRecord` 权限。仅操作配置列表及其待删除条目对应的默认线路
AAAA 记录，保留其他名称、线路和类型（包括 ACME TXT）。

保存成功表示本地配置已持久化，云端完成情况以页面同步状态为准。删除请求随配置原子
保存，网络或权限失败后由 worker 自动重试；停用 DDNS 或停止 worker 时暂停云端操作，
再次启用后继续同步。删除最后一条记录也可保存，并且清理操作不依赖公网 IPv6 地址。
重新添加尚未同步删除的名称会取消删除；重命名先创建新记录，再删除旧记录。

目标设备上的命令行诊断入口继续保留：

```bash
set -a
. /home/android/.config/camera-hub.env
set +a
camera-hub worker ddns --dry-run
camera-hub worker ddns --once
```

常驻进程默认每 60 秒检查本机前缀，前缀变化时更新所有目标记录；即使前缀未变，
也会每 6 小时强制与 DNSPod 对账。受影响的名称存在多条默认线路 AAAA 记录时，
整轮同步在写入前报错；查询或写入失败不会提交成功状态，下一轮重新查询并继续同步。

### Termux

无 Root 手机可直接部署，详见 [Termux 部署](deploy/termux/README.md)：

```bash
pkg install rust clang ffmpeg openssl-tool procps curl git pkg-config
./deploy/termux/install.sh
```

Termux 使用 Android Bionic ABI，不能复用 LinuxDeploy 的 glibc 二进制。安装器默认
关闭 AI，但媒体接收、录像、MSE、HTTP-FLV 和 WebRTC 可以独立运行。

## HTTP-FLV 直播

HTTP-FLV 由 Rust 直接将 FrameHub 中的 H264 Annex-B 转为 AVC FLV Tag，并将 AAC
ADTS 转为 AAC Sequence Header 与 Raw Tag。输出经同源 HTTP chunked response
发送给浏览器，再由本地打包的 `mpegts.js` 转为 MSE 播放。每个会话等待下一帧
实时 IDR 起播，发生积压后重新等待 IDR；全局最多 4 路，客户端断开后异步任务
自动退出。该路径不启动 FFmpeg 子进程，也不执行流探测，主要用于与
MSE/WebSocket、WebRTC 和 MoQ 做 TCP 网损对比。

## MoQ 低延时直播

MoQ 默认发布 `<device-id>.msf`，其中 `catalog` 使用 MSF Draft-01，`video` 和
`audio` Track 使用 LOC Draft-04。服务端直接使用 `moq-msf` 和 `moq-loc`，不发布
Hang `catalog.json` 兼容入口。方案选型和后续 IETF MoQT wire protocol 互操作计划
见 [MoQ 设计](docs/moq.md)。当前仍作为与 WebRTC 同级的实验直播模式。
