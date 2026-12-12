# 手机远控房间

Hub 把控制端的 HTTPS 请求转换成设备的 MoQ 命令，再把设备执行结果返回给控制端。手机主动连接 Hub；命令、结果、就绪通知和保活都使用这条 MoQT 会话。手机所在网络只需能访问 Hub 的 UDP 端口，无需给手机申请证书或配置入站端口。

Hub 支持房间管理、按需截图、单次点击，以及 H.264 屏幕视频和可选 Opus 播放音频转发。手机远控 MoQ APK 0.1.84 起支持主动加入房间。房间可以在没有采集授权时上线。

## 启用

```sh
cargo +1.95.0 build --locked --release --features remote-control --bin camera-hub
export CAMERA_HUB_REMOTE_CONTROL_BIND='[::]:4443'
```

配置现有 Hub HTTPS 可用的域名及证书。控制端访问原 HTTPS 端口；手机访问 `moqt://<hub-domain>:4443/`（UDP），验证同一套 Hub 证书。Hub 证书续期后，新建设备连接读取更新后的证书。远控 UDP 端口需与摄像头 MoQ 的 UDP 端口分开。

未指定 `CAMERA_HUB_REMOTE_CONTROL_BIND` 时不启用远控。普通 Cargo 默认构建不包含该 feature，可继续使用原有工具链。Android APK 从 0.5.34 起使用 Rust 1.95.0，包含该 feature 并监听 UDP 4443；控制端仍访问 HTTPS 8443。房间文件由 `CAMERA_HUB_REMOTE_CONTROL_FILE` 指定，默认 `camera-hub-state/remote-control.json`；文件仅保存令牌哈希，连接状态不持久化。

## HTTPS 接口

登录 Hub 后，在导航菜单选择「手机远控」（`/#phone`），即可建房、复制令牌、查看在线状态和删房。0.6.0 起桌面使用侧栏，手机点击左上角菜单；工作台也提供「管理手机」快捷入口。设备令牌与控制端令牌只在创建时显示，不保存在浏览器的持久存储中。旧版 0.5.35 的入口在「DDNS / 设备接入」页。

用手机能访问且证书信任的 Hub HTTPS 域名打开管理页，复制显示的设备接入地址。在手机 App 的「可选增强 → Hub 远控房间 → 配置 Hub 房间」填写该地址、房间 ID 和设备令牌。手机无需配置自己的公网域名。操作房间 API 时使用控制端令牌。

以下路径以 `/api/v1/remote-control` 为前缀，完整契约见 [Hub 房间 OpenAPI](remote-control-openapi.yaml)。管理接口复用 Hub 的管理员会话 Cookie，且须从可信网络访问。Hub 根据 TCP 连接的实际对端地址判断，不采信 `Forwarded` 或 `X-Forwarded-For`。默认允许本机、与 Hub 有直连网段的专用 IPv4 对端及同一 IPv6 `/64`（或更窄的直连网段）的对端。可以通过 `CAMERA_HUB_REMOTE_CONTROL_ADMIN_NETWORKS` 增补确实受信任的网段，例如 `100.72.5.0/24,fd01:abcd::/64`。不要把来自公网的反向代理转发到可信入口，否则 Hub 看见的对端是代理而不是访问者。

控制接口只检查房间 `controllerToken`，通过 `Authorization: Bearer <controllerToken>` 提交。设备的 MoQ 入口和持令牌的控制接口不受管理网段限制。

| 方法与路径 | 权限 | 行为 |
| --- | --- | --- |
| `POST /rooms` | 管理员 | 提交 `{"roomId":"living-room","deviceId":"phone-1"}`，返回 `201` 及两个独立令牌 `deviceToken`、`controllerToken`；明文只返回这一次 |
| `GET /rooms` | 管理员 | 返回 `rooms` 列表、连接状态及设备连接使用的 `devicePort` |
| `DELETE /rooms/{roomId}` | 管理员 | 删除房间并断开现有设备连接，两个令牌立即失效 |
| `GET /rooms/{roomId}/status` | 房间控制端 | 返回 `roomId`、`deviceId`、`connected`、`snapshotSupported`、`videoSupported`、`audioSupported`；设备就绪时还返回 `instanceId` |
| `GET /rooms/{roomId}/screen/latest.jpg` | 房间控制端 | 按需获取一张 JPEG；`X-Frame-Metadata` 中的 `instanceId`、`frameId` 和 `screenEpoch` 都属于响应正文中的这张图 |
| `POST /rooms/{roomId}/actions/tap` | 房间控制端 | 转发点击，返回设备的 HTTP 状态码与 JSON 结果 |
| `GET /rooms/{roomId}/screen/video` | 房间控制端 | 连续返回 H.264 Annex B 视频包，从关键帧开始，不转码 |
| `GET /rooms/{roomId}/screen/audio` | 房间控制端 | 连续返回 Opus 音频包；可以单独开启或停止 |

`roomId` 和 `deviceId` 可用 1–64 个 ASCII 字母、数字、连字符或下划线。房间最多 64 个，每个房间同时路由到一条已就绪的设备会话。更换令牌可删除后重新创建房间。

AI 客户端先检查 `connected`，再用房间令牌请求截图。`snapshotSupported` 表示设备在本次连接中声明了截图协议，当前系统权限是否允许截图以请求结果为准。成功响应是 `image/jpeg`，另外提供 `X-Frame-Id` 和 `X-Screen-Epoch`。查看图片后，复制 `X-Frame-Metadata` 中的 `instanceId` 和 `frameId` 发起点击；`point` 是相对该图的归一化坐标。例如截图返回帧 `"42"` 时：

```json
{
  "requestId": "tap-001",
  "instanceId": "<从该截图的 X-Frame-Metadata 获取>",
  "frameId": "42",
  "point": {"x": 0.4, "y": 0.6}
}
```

设备离线时返回 `503 device_offline`；连接实例变化时返回 `409 device_instance_changed`；本房间已有动作在等待结果时返回 `429 device_busy`。如果动作已经受理，但随后设备断开或在 5 秒内未返回结果，Hub 返回 `502` 或 `504 action_outcome_unknown`。Hub 不重发；控制端应先确认设备状态，再决定是否发起新动作。

每条已就绪连接允许一个截图请求和一个动作同时进行。截图不占动作名额；再次并发取图会得到 `429 snapshot_busy`。未声明截图能力时返回 `501 snapshot_not_supported`。截图超过 5 秒（包括取回 JPEG）返回 `504 snapshot_timeout`，房间继续在线；引用或数据无效时返回 `502 invalid_snapshot`。截图过程中设备连接被替换或撤销时返回 `409 device_connection_changed`；重新检查房间状态再取图，不会收到上一条连接的画面。Hub 不在空闲时抓屏，不把 JPEG 写入磁盘。

### 收看实时画面或声音

控制端可以用 `fetch` 和房间 Bearer 令牌打开视频或音频 GET；浏览器不需要为此发起 WebTransport 连接。二者分别计数，每台在线设备每条媒体轨最多 4 个观看请求。`HEAD` 只探测能力，不触发采集。关闭对应的 HTTP 请求（浏览器可用 `AbortController.abort()`）会释放这个观看者的订阅；最后一个观看者离开后，该轨不再有上游订阅需求。静音只需取消音频请求。Hub 不转码、不录制，也不把单条媒体轨的失败升级为控制会话重连。

两个接口的响应均为 `application/octet-stream`。每条记录是 **4 字节大端包长 N + N 字节手机原包**。原包以 **4 字节大端 JSON 长度 K + K 字节 UTF-8 JSON + 编码数据** 组成。HTTP 分块不是帧边界，需读取满 N 字节再解析。视频单包最多 256 KiB，音频单包最多 16 KiB。格式供流式客户端或 WebCodecs 播放器使用，不能直接作为 HTML `<video src>`。

| 原包 | 元数据与处理 |
| --- | --- |
| 视频 `type:"frame"` | `instanceId`、`generation`、`timestampUs`、`screenEpoch`、`keyFrame`、`codec`、`width`、`height` 等字段与手机直连格式一致。每个 MoQ group 是一个 GOP，首对象为关键帧；组损坏时舍弃该组剩余增量帧，从新关键帧恢复。按已显示画面操作应使用它的 `instanceId` 和 `screenEpoch`。 |
| 音频 `type:"audio"` | `instanceId`、`generation`、`timestampUs`、`codec:"opus"`、`sampleRate:48000`、`channels:2`。每个 group 一包，是手机播放声音，不是麦克风录音。 |

Hub 收到首个有效包才返回 `200`。房间离线为 `503 device_offline`，未声明该轨为 `501 media_not_supported`，订阅达到上限为 `429 media_viewer_limit`，4 秒无首包为 `504 media_start_timeout`；轨道已结束或首包无效为 `503 media_unavailable`。设备连接在等首包时被替换为 `409 device_connection_changed`。响应已经开始后，断开、撤销或换设备会结束旧响应；需要继续观看时重新查房间状态、重新发 GET。已送到客户端的字节不能撤回。Hub 为每个响应保留 2 包的发送队列，队列满且 750 毫秒不能腾出空间时结束该慢读者的订阅。

## 设备接入约定

1. 使用 TLS 上的 raw QUIC，协商 `moq-transport-22`。在 MoQT `SETUP` 中发送 `AUTHORIZATION TOKEN`，Token Type 为 `0`，内容为创建房间时得到的 `deviceToken` 的 ASCII 字节。令牌绑定到房间与已登记的设备，不放在 URL 中。
2. 在 `remote/<roomId>/device` 发布 `catalog` 和 `results`。Catalog 的 `control` 至少包含 `controlSessionId`、`commandsNamespace`、`commandsTrack`、`resultsTrack`。其中 `controlSessionId` 采用与房间 ID 相同的字符规则；`commandsNamespace` 必须为 `remote/<roomId>/control/<controlSessionId>`，轨道名分别为 `commands`、`results`。
3. Hub 根据 Catalog 发布 `commands`。设备从 group 1 按升序订阅。设备把 `{"type":"ready","version":1,"instanceId":"…"}` 写到 `results` 的 group 0。Hub 收到后原子切换房间路由；未就绪的连接不会抢占旧设备。
4. `commands` 每个 group 放一条 JSON 消息，`seq` 等于 group 编号。动作消息含 `type:"action"`、`seq`、`instanceId`、`controlSessionId`、`requestId`、`path:"/api/v1/actions/tap"` 和原始 `body`。无动作时 Hub 发 `type:"ping"`，该消息只含公共信封字段，无需应答。
5. 设备从 `results` 的 group 1 起连续写入 `{"type":"result","instanceId":"…","requestId":"…","httpStatus":200,"body":{…}}`，一条结果占一个 group。`instanceId` 与 `requestId` 对应原动作。

### 可选实时媒体轨

设备在初始 Catalog 的 `tracks` 中声明支持的轨，根字段 `timescale` 为 `1000000`。Hub 只在当前房间的 `remote/<roomId>/device` 订阅同名可靠轨：

- `video`：`packaging:"ai-control.screen.v1"`。编码器尚未给出 SPS 时可以不写 `codec`；帧内携带实际的 `avc1.…`。每组从 IDR 开始，其余对象是同一 GOP 的增量帧。
- `audio`：`packaging:"ai-control.audio.v1"`、`codec:"opus"`。Hub 按实时位置订阅，允许约 60 ms 的音频组乱序窗口。没有播放音频能力时无需发布它。

`videoSupported` / `audioSupported` 表示本次设备连接声明了对应格式，不保证 Android 此刻已授权或编码器能立即产出首包。设备应按轨道订阅需求开启/停止采集，某轨暂时不可用时保持设备控制连接。当前 Hub 使用可靠媒体流，不订阅 `video-datagram` / `audio-datagram`。

Hub 作为设备这一跳的视频消费者，在原有可靠 `commands` 上发送累计 `{"type":"videoConsumed","timestampUs":"…",…}`，与点击和保活共用序号。多个观看者只推进同一连接已读的最大视频 PTS；旧读者不会把进度拉回。这个确认表示 **Hub 已读到视频对象**，不表示网页已解码或绘制。控制端不需要发送成功回执。音频不占视频的确认窗口。

### 可选截图轨

支持截图的设备在初始 Catalog 声明 `control.snapshotTrack: "screenshots"`，在 `remote/<roomId>/device` 下发布同名可靠轨。未声明时仍可上线并接受点击。下面以命令序号 `8` 为例：

1. 收到 `{"type":"snapshot","seq":8,"controlSessionId":"…","instanceId":"…"}` 后，设备按需抓取一帧。截图与 `ping`、`action` 共用命令序号。
2. 成功时先将 JPEG 写入 `screenshots` 的 group `8`、object `0`，完成该 group 并保留供 FETCH 的副本。每张图上限 **2 MiB**，建议至少保留 5 秒；存储池也要能容纳这一组。group 编号取自命令 `seq`，与手机返回的 `frameId` 无关。
3. 在 `results` 的**下一个连续 group** 写入下方回执，`seq` 指向对应抓图命令。`body` 可直接使用手机的 Frame 元数据，Hub 用 `image.bytes` 核对 JPEG 长度。设备抓图失败时，仍用 `type:"snapshot"` 返回 `httpStatus:503` 等错误及 JSON `body`，不发布图片。设备应保留近期 `results` 组以供有序读取器补取；手机现有实现为 3 秒。

```json
{"type":"snapshot","seq":8,"instanceId":"phone-instance","httpStatus":200,
 "body":{"instanceId":"phone-instance","frameId":"42","screenEpoch":"7",
         "image":{"mimeType":"image/jpeg","bytes":180236}}}
```

Hub 只从发起请求的设备连接 FETCH group `8`。命令与帧引用是应用层约定，图片传输使用标准 MoQT FETCH；图片不占用小型动作回执的 `results` 轨。

## 本地验证

```sh
cargo +1.95.0 test --locked --features remote-control remote_control::tests
```

测试使用本地 HTTPS 和真实 UDP/QUIC socket，覆盖截图后按帧点击、2 MiB 图片、超时与迟到回执、音视频按需订阅、GOP 内连续帧、视频消费确认、多观看者、跨房间隔离、连接替换/撤销和空闲保活。模拟设备发布 Catalog、编码对象及回执；这组测试不替代 Android 设备实测。
