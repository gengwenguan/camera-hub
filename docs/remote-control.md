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

### 浏览器操作（0.6.1 起）

0.6.2 起可分享直接进入控制页面的链接：
`https://hub.example.com:8443/phone-control?room=phone-01#token=<控制端令牌>`。
打开后自动连接本房间，无需管理员账号密码，页面没有房间管理链接。
控制端令牌放在 URL 片段中，不随页面 HTTP 请求发送；页面仅用 Bearer 请求头访问
房间 API，不使用管理员会话，不写入 localStorage 或 sessionStorage。完整链接具有
该房间的控制权限，接收者可重复打开；断开会释放媒体，点击「重新连接」可继续使用。
查询参数形式的 `token` 也兼容，加载后迁移到片段；新链接应直接使用片段形式。

建房时可直接复制完整控制链接；Hub 只保存令牌哈希，离开建房凭据区域后无法恢复令牌。
手机远控 MoQ APK 0.1.86 起，可在「Hub 中继」配置中填入控制端 HTTPS 地址和
控制端令牌，手机首页显示链接并支持复制。已有旧房间可补填，无需重新建房。
在房间列表点击「进入远控」仍打开仅带房间号的入口，需手动输入控制端令牌。

0.6.3 的中继页与直连页对齐深色布局和操作位置。顶部连接状态打开「状态」，
底部「更多」打开设置 / 状态 / 帮助面板；视频、截图、声音、刷新及重新连接均在设置中。
「专注」隐藏工具栏、等比放大画面，「显示控制」恢复。触屏设备横屏观看时自动专注，
竖屏观看横向画面时旋转适配并反向映射点击坐标；手动专注不会因转回竖屏被取消。
返回、主屏、最近任务按钮暂不可用，帮助中说明当前中继能力边界。
画面浮层显示最近 3 秒的实际绘制帧率和媒体接收码率；尚未进行两端校时，
端到端延时显示「—」，不能把 Hub 收包确认作为浏览器显示时间。

- 支持 WebCodecs 的 HTTPS 浏览器默认播放 H.264 视频；也可切换到「截图」并手动刷新。
- 点击画面发送单次点击，使用当前画面的实例和帧引用；截图模式点击完成后重新取图。
  当前 Hub 只转发点击，不支持滑动、拖动、键盘输入或系统返回键。拖动画面不会转换成点击。
- 设备声明音频能力时可点「开启声音」，经独立 HTTPS 流播放 Opus。MI6 / Android 9
  不支持应用播放声音采集，因此声音按钮不可用。真实 Android 10+ 音频需另行验证。
- 切换画面模式取消旧视频流；断开、关闭或页面进入后台会释放视频与音频订阅。
  回到页面后需重新连接。失败的点击不会自动重发。

页面不直接连接手机地址。链路为浏览器 HTTPS → Hub → 手机主动建立的 MoQT 连接。
当前播放器按到达顺序即时播放，不提供精确音画同步或端到端延时统计。

用手机能访问且证书信任的 Hub HTTPS 域名打开管理页，复制显示的设备接入地址。在手机 App 首页的「Hub 中继 → 配置 Hub 房间」填写该地址、房间 ID 和设备令牌（0.1.84 的入口在「可选增强」中）。手机无需配置自己的公网域名。操作房间 API 时使用控制端令牌。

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

0.6.1 浏览器入口已用本机真实 Hub / UDP QUIC 与 H.264、Opus 测试媒体验证 Chromium
解码播放。另覆盖 HTTP 逐字节分块、合并记录、非法长度与截断、截图归一化坐标、
未知点击结果不重发、拖动不触发点击、实例变化拒绝旧图片及断开清理。
既有 14 项房间协议测试、9 项认证测试、控制台浏览器回归及 APK 构建 / Lint 通过。

MI6 已安装 Hub 0.6.1（45），与手机远控 0.1.85（86）实测：Chromium 以手机窗口尺寸
仅访问 Hub HTTPS，首帧约 322 ms，连续 30 秒绘制 900 帧；视频画面点击与截图帧引用
点击均实际打开手机设置。退出后观看订阅释放，房间继续在线，原有 Hub 配置、
摄像头、组件及语音服务在覆盖升级后恢复。这个矩阵的 Hub 和被控端同在 MI6；
尚未覆盖两台独立设备的跨网络长时间观看、手机 Chrome 实机及 Android 10+ 真实音频。

0.6.2 分享入口的本地浏览器回归覆盖：建房链接生成 / 复制 / 清除，无管理员 cookie
自动 Bearer 鉴权，离线重试，刷新，同标签页更换令牌，设备令牌拒绝，畸形链接，
查询参数迁移及旧手填入口。既有视频 / 音频解码和释放订阅回归、9 项认证测试通过；
两端 APK 构建与 Lint 无错误。配套手机 0.1.86 的 5 个新增配置单测仅生成、未运行。

MI6 已更新 Hub 0.6.2（46）和手机 0.1.86（87）。手机首页显示、复制完整链接，
实际剪贴板与显示内容一致；新建的无登录状态 Chromium 打开链接自动播放并实际点按
打开手机设置，首帧约 909 ms，20 秒绘制 596 帧。专用页无管理链接、无 cookie 或
本地存储凭据；刷新、断开重连、后台释放后重连、截图切换及最终释放订阅通过。
房间与原有 Hub 服务在覆盖升级后恢复。覆盖边界与上述 MI6 矩阵相同。

0.6.3 布局回归覆盖桌面、手机竖屏、小屏及横屏窗口，面板键盘操作 / 焦点恢复、
专注 / 全屏、横屏自动专注与手动专注保留、横向画面旋转后的点击坐标均通过。
拖动后返回原点和长按不发送点击；未知点击结果不重发，设备实例变化拒绝旧图片。
分享链接回归、真实 Hub / UDP QUIC 的 H.264 和 Opus 解码、Web 检查及 APK 构建 / Lint 通过。

MI6 已安装 Hub 0.6.3（47）。无登录状态 Chromium 打开原分享链接，首帧约 888 ms，
20 秒绘制 600 帧；真实点按、截图切换、刷新、断开重连、后台释放后重连及最终
释放订阅通过。覆盖升级保留原配置、会话与房间，摄像头 / 组件 / 语音服务恢复。
本次使用 ADB 唤醒并解除无密码锁屏作为测试前置条件，测试后恢复原熄屏时长与熄屏状态；
这不构成中继唤醒能力的验证。手机 Chrome 实机、跨网络长时间观看及 Android 10+ 真实音频仍未覆盖。
