# 手机远控房间

Hub 把控制端的 HTTPS 请求转换成设备的 MoQ 命令，再把设备执行结果返回给控制端。手机主动连接 Hub；命令、结果、就绪通知和保活都使用这条 MoQT 会话。手机所在网络只需能访问 Hub 的 UDP 端口，无需给手机申请证书或配置入站端口。

Hub 支持房间管理、按需截图、单次点击、滑动、返回 / 主屏 / 最近任务，以及 H.264 屏幕视频和可选 Opus 播放音频转发。手机远控 MoQ APK 0.1.84 起支持主动加入房间；新增动作需 Hub 0.6.5 和手机 0.1.87。房间可以在没有采集授权时上线。

0.6.5 已在 MI6 验证网页返回、主屏、最近任务、左右桌面切换、上下设置滚动，
以及基于新截图引用的 AI 滑动和主屏接口；视频持续可用、实例未变化。
20 项 Rust 中继回归和桌面 / 触屏旋转 / 旧设备浏览器矩阵通过，两端构建及 Lint 通过。
实机证据位于仓库外 `/private/tmp/camera-hub-065-live/`；K50 和真实 Android 10+
播放音频未在此轮复测。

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
0.6.5 起按手机声明的能力启用返回、主屏、最近任务按钮和滑动。
画面浮层显示最近 3 秒的实际绘制帧率、媒体接收码率和视频端到端延时中位数。
延时由 Hub 0.6.6 与手机 0.1.88 配合估算，口径为手机采样到网页绘制，
「状态」同时显示校时误差；截图、旧设备、没有有效校准或画面停顿时显示「—」。
0.6.7 可在「更多 → 设置 → 音视频传输」选择「MoQ（实验）」。默认 HTTPS；
MoQ 建连、首包或后续媒体超时会回退该轨的 HTTPS，状态页显示各轨实际传输方式。
0.6.8 在 MoQ 视频短暂换组时保留上一帧，等新关键帧绘制后再恢复画面点击和滑动。
0.6.9 与支持该能力的手机端配合，可在视频模式使用单指持续拖动。
0.6.10 支持在中继页面原地长按，可继续使用手机端 0.1.89。
0.6.11 配合手机 0.1.91，可选择「MoQ Datagram（实验）」：手机 → Hub → 浏览器逐分片
转发，每个观看连接优先发送音频；不等待完整视频帧到齐。默认仍为 HTTPS。

- 支持 WebCodecs 的 HTTPS 浏览器默认播放 H.264 视频；也可切换到「截图」并手动刷新。
- 点击或滑动画面使用手势开始时所见画面的实例和帧引用，自动反向映射显示旋转。
  手机支持且网页控制通道就绪时，视频模式在按下时就建立触点：原地按住由手机判断长按，
  移动时持续更新坐标，松手释放。截图模式或控制通道不可用时，支持滑动的设备仍能在松手后
  执行操作：移动按 80–400 ms 滑动，原地按住满 500 ms 后按原位置长按，最长 5 秒。
  截图模式动作完成后重新取图。多指、失焦和布局变化会结束正在进行的单指手势。
- 设备声明音频能力时可点「开启声音」，按所选传输播放 Opus。MI6 / Android 9
  不支持应用播放声音采集，因此声音按钮不可用。真实 Android 10+ 音频需另行验证。
- 切换画面模式取消旧视频流；断开、关闭或页面进入后台会释放视频与音频订阅。
  回到页面后需重新连接。失败的动作不会自动重发。

页面不直接连接手机地址。浏览器用 HTTPS 访问 Hub 的按钮、点击、普通滑动、截图与校时接口；
持续拖动另用 WebTransport，不受音视频传输选项影响。
音视频默认使用「自动」：浏览器支持视频解码和 WebTransport、房间提供主视频 Datagram 轨时，
优先尝试 MoQ Datagram；否则直接走 HTTPS。自动档从开始尝试 MoQ 到首帧绘制共用 4 秒预算，
主视频只有可靠轨时直接切到 HTTPS，播放中连接失败也回退。可以手动选择 HTTPS、MoQ 可靠流
或 MoQ Datagram；状态页显示实际使用的传输。手机到 Hub 始终沿用主动建立的 MoQT 连接。
播放器按到达顺序即时播放，不提供精确音画同步。

用手机能访问且证书信任的 Hub HTTPS 域名打开管理页，复制显示的设备接入地址。在手机 App 首页的「Hub 中继 → 配置 Hub 房间」填写该地址、房间 ID 和设备令牌（0.1.84 的入口在「可选增强」中）。手机无需配置自己的公网域名。操作房间 API 时使用控制端令牌。

以下路径以 `/api/v1/remote-control` 为前缀，完整契约见 [Hub 房间 OpenAPI](remote-control-openapi.yaml)。管理接口复用 Hub 的管理员会话 Cookie，且须从可信网络访问。Hub 根据 TCP 连接的实际对端地址判断，不采信 `Forwarded` 或 `X-Forwarded-For`。默认允许本机、与 Hub 有直连网段的专用 IPv4 对端及同一 IPv6 `/64`（或更窄的直连网段）的对端。可以通过 `CAMERA_HUB_REMOTE_CONTROL_ADMIN_NETWORKS` 增补确实受信任的网段，例如 `100.72.5.0/24,fd01:abcd::/64`。不要把来自公网的反向代理转发到可信入口，否则 Hub 看见的对端是代理而不是访问者。

控制接口只检查房间 `controllerToken`，通过 `Authorization: Bearer <controllerToken>` 提交。设备的 MoQ 入口和持令牌的控制接口不受管理网段限制。

| 方法与路径 | 权限 | 行为 |
| --- | --- | --- |
| `POST /rooms` | 管理员 | 提交 `{"roomId":"living-room","deviceId":"phone-1"}`，返回 `201` 及两个独立令牌 `deviceToken`、`controllerToken`；明文只返回这一次 |
| `GET /rooms` | 管理员 | 返回 `rooms` 列表、连接状态及设备连接使用的 `devicePort` |
| `DELETE /rooms/{roomId}` | 管理员 | 删除房间并断开现有设备连接，两个令牌立即失效 |
| `GET /rooms/{roomId}/status` | 房间控制端 | 返回 `roomId`、`deviceId`、`connected`、`snapshotSupported`、`videoSupported`、`audioSupported`；设备就绪时还返回 `instanceId` |
| `GET /rooms/{roomId}/guide` | 房间控制端 | 生成本房间专用 Markdown AI 接入指南，离线仍可读 |
| `GET /rooms/{roomId}/openapi.yaml` | 房间控制端 | 当前房间的 OpenAPI；按本次设备连接声明的能力筛选 |
| `GET /rooms/{roomId}/openapi.json` | 房间控制端 | 同一契约的 JSON 格式 |
| `GET /rooms/{roomId}/screen/latest.jpg` | 房间控制端 | 按需获取一张 JPEG；`X-Frame-Metadata` 中的 `instanceId`、`frameId` 和 `screenEpoch` 都属于响应正文中的这张图 |
| `POST /rooms/{roomId}/actions/tap` | 房间控制端 | 转发点击，返回设备的 HTTP 状态码与 JSON 结果 |
| `POST /rooms/{roomId}/actions/swipe` | 房间控制端 | 归一化起终点、帧引用及 50–5000 ms 时长；设备校验并执行 |
| `POST /rooms/{roomId}/control/ticket` | 房间控制端 | 签发仅用于持续拖动的 WebTransport 票据 |
| `POST /rooms/{roomId}/actions/global` | 房间控制端 | 当前实例的 BACK / HOME / RECENTS，无需帧引用 |
| `GET /rooms/{roomId}/screen/video` | 房间控制端 | 连续返回 H.264 Annex B 视频包，从关键帧开始，不转码 |
| `POST /rooms/{roomId}/clock` | 房间控制端 | 设备支持时获取视频校时回执，供客户端估算画面延时 |
| `POST /rooms/{roomId}/media/ticket` | 房间控制端 | 签发一次性 MoQ 观看票据 |
| `GET /rooms/{roomId}/screen/audio` | 房间控制端 | 连续返回 Opus 音频包；可以单独开启或停止 |

`roomId` 和 `deviceId` 可用 1–64 个 ASCII 字母、数字、连字符或下划线。房间最多 64 个，每个房间同时路由到一条已就绪的设备会话。更换令牌可删除后重新创建房间。

### AI 专用接入（0.6.4 起）

在专用远控页打开「更多 → 帮助 → 复制 AI 接入信息」，将内容交给获授权的 AI。
复制内容含本房间的控制令牌、API 根地址、指南与契约地址。无需 Hub 管理员登录；
AI 必须能发送带请求头的 HTTPS GET / POST，并下载、查看截图。
仅能打开网页的阅读工具无法用 URL 片段自动完成 API 鉴权。

`status` 新增 `apiBase`、`guideUrl`、`openapiUrl` 和 `authenticationRequired:true`。
前三者是相对于当前 Hub HTTPS 源站的路径，调用方保留实际源站及端口解析；
Hub 不从客户端可伪造的 Host / Forwarded 推导绝对地址。
三个文档接口和状态接口均只接受本房间 Bearer 令牌，设备令牌、别的房间令牌或
仅管理员 Cookie 均不能读取。响应带 `Cache-Control: no-store` 和 `Vary: Authorization`。

Hub 使用 [固定指南模板](remote-control-ai-guide.md)、
[统一 OpenAPI 契约](remote-control-openapi.yaml) 和实时房间状态生成内容。
不抓取手机直连页面后替换地址。房间专用契约的 `servers.url` 绑定当前房间，
路径缩短为 `/status`、`/actions/tap` 等；不包含建房、删房、房间列表或管理员认证方案。
在线时按设备声明筛选截图、视频、音频及动作；离线时保留状态、指南和契约接口。
设备 Catalog 的 `control.actions` 声明 `tap`、`swipe`、`global`。
缺失该字段的旧设备仅兼容点击；未知动作名忽略。状态接口返回 `tapSupported`、
`swipeSupported`、`globalActionsSupported`，不支持的动作返回 `501 action_not_supported`，
不会转发到设备。三类动作共用一个执行槽，滑动等待上限为时长加 5 秒。
`x-room-context` / 指南 JSON 提供生成时间与连接实例。

设备声明协议能力不等于系统采集权限已授权：当前协议没有上报手机版本和
各系统权限，明确返回 `deviceVersion:null`、`permissionState:"unknown"`。
实例或连接状态变化后需重新获取契约；系统权限和采集就绪以实际调用结果为准。
基础 AI 循环为读取指南 / 契约 / 状态、截图、查看图像、携带帧引用点击、再次截图。
当前不支持输入文字、解锁、UI 树等直连能力；动作结果未知时禁止自动重发。

AI 客户端先检查 `connected`，再用房间令牌请求截图。`snapshotSupported` 表示设备在本次连接中声明了截图协议，当前系统权限是否允许截图以请求结果为准。成功响应是 `image/jpeg`，另外提供 `X-Frame-Id` 和 `X-Screen-Epoch`。查看图片后，复制 `X-Frame-Metadata` 中的 `instanceId` 和 `frameId` 发起点击；`point` 是相对该图的归一化坐标。例如截图返回帧 `"42"` 时：

```json
{
  "requestId": "tap-001",
  "instanceId": "<从该截图的 X-Frame-Metadata 获取>",
  "frameId": "42",
  "point": {"x": 0.4, "y": 0.6}
}
```

设备离线时返回 `503 device_offline`；连接实例变化时返回 `409 device_instance_changed`；本房间已有动作在等待结果时返回 `429 device_busy`。如果动作已经受理，但随后设备断开或超过等待预算未返回结果，Hub 返回 `502` 或 `504 action_outcome_unknown`。点击和系统按键预算为 5 秒，滑动为 `durationMs` 加 5 秒。Hub 不重发；控制端应先确认设备状态，再决定是否发起新动作。

每条已就绪连接允许一个截图请求和一个动作同时进行。截图不占动作名额；再次并发取图会得到 `429 snapshot_busy`。未声明截图能力时返回 `501 snapshot_not_supported`。截图超过 5 秒（包括取回 JPEG）返回 `504 snapshot_timeout`，房间继续在线；引用或数据无效时返回 `502 invalid_snapshot`。截图过程中设备连接被替换或撤销时返回 `409 device_connection_changed`；重新检查房间状态再取图，不会收到上一条连接的画面。Hub 不在空闲时抓屏，不把 JPEG 写入磁盘。

### 收看实时画面或声音

控制端可以用 `fetch` 和房间 Bearer 令牌打开视频或音频 GET；浏览器不需要为此发起 WebTransport 连接。二者分别计数，每台在线设备每条媒体轨最多 4 个观看请求。`HEAD` 只探测能力，不触发采集。关闭对应的 HTTP 请求（浏览器可用 `AbortController.abort()`）会释放这个观看者的订阅；最后一个观看者离开后，该轨不再有上游订阅需求。静音只需取消音频请求。Hub 不转码、不录制，也不把单条媒体轨的失败升级为控制会话重连。

两个接口的响应均为 `application/octet-stream`。每条记录是 **4 字节大端包长 N + N 字节手机原包**。原包以 **4 字节大端 JSON 长度 K + K 字节 UTF-8 JSON + 编码数据** 组成。HTTP 分块不是帧边界，需读取满 N 字节再解析。视频单包最多 256 KiB，音频单包最多 16 KiB。格式供流式客户端或 WebCodecs 播放器使用，不能直接作为 HTML `<video src>`。

| 原包 | 元数据与处理 |
| --- | --- |
| 视频 `type:"frame"` | `instanceId`、`generation`、`timestampUs`、`screenEpoch`、`keyFrame`、`codec`、`width`、`height` 等字段与手机直连格式一致。每个 MoQ group 是一个 GOP，首对象为关键帧；组损坏时舍弃该组剩余增量帧，从新关键帧恢复。按已显示画面操作应使用它的 `instanceId` 和 `screenEpoch`。 |
| 音频 `type:"audio"` | `instanceId`、`generation`、`timestampUs`、`codec:"opus"`、`sampleRate:48000`、`channels:2`。每个 group 一包，是手机播放声音，不是麦克风录音。 |

Hub 收到首个有效包才返回 `200`。房间离线为 `503 device_offline`，未声明该轨为 `501 media_not_supported`，订阅达到上限为 `429 media_viewer_limit`，4 秒无首包为 `504 media_start_timeout`；轨道已结束或首包无效为 `503 media_unavailable`。设备连接在等首包时被替换为 `409 device_connection_changed`。响应已经开始后，断开、撤销或换设备会结束旧响应；需要继续观看时重新查房间状态、重新发 GET。已送到客户端的字节不能撤回。Hub 为每个响应保留 2 包的发送队列，队列满且 750 毫秒不能腾出空间时结束该慢读者的订阅。

#### 可选 WebTransport 下行

网页可选择「MoQ Datagram（实验）」，订阅目录中同一来源的 Datagram 变体。
Hub 在收到合法分片时即转发，保留对象键和原字节，
不等视频整帧、不解码；只有 Track Alias、WebTransport 头和 QUIC 包号随下游重新生成。
每个观看连接按音频新包 rank 90、视频补发 rank 52、视频新包 rank 32 选择下一包，同 rank 按字节轮转。
这只约束该连接可用的下一次发送机会，不保证跨观看者排序或保底带宽。

每个房间每轨一个上游订阅和缓存，读者游标独立。视频缓存最多 512 片 / 512 KiB /
200 ms，音频 8 包 / 120 ms；每轨至多 4 个观看者，与 HTTPS、可靠 MoQ 共用名额。
上游 SDK 的媒体接收环显式扩大至视频 512 片 / 512 KiB，普通轨仍保持原有上限。
SDK 接收环和业务缓存分别有界。浏览器开启补发时最多保留 16 个帧号、缺片最多等 200 ms；关闭补发时为 6 个帧号 / 100 ms。帧数界限与等待期限独立，避免高帧率或短时乱序突发使尚未到期的补片提前失效。单帧仍限制 256 KiB，补发模式的组帧载荷上界为 4 MiB。异常或超过
4 秒没有可播放媒体时回退 HTTPS。`POST /media/keyframe` 使用当前房间的 Bearer 令牌，
请求沿可靠命令轨到手机，Hub 按连接合并并限制到每 150 ms 最多一次。

从手机 0.1.92 和 Hub 0.6.12 起，手机补发至 Hub、Hub 补发至各观看端，各跳只处理本连接判丢。
每个视频分片每跳最多补发 3 次，从该跳缓存原数据起满 200 ms 不补发；
过期、淘汰或不满足路径大小的分片直接放弃。补发受各连接额度限制，不对音频补发。
多个 Datagram 观看者复用同一份上行分片；如果同房间同时存在 HTTPS／可靠 MoQ 观看者，
手机按需另外发布可靠媒体，编码复用但上行会发送两份。

- 用 HTTPS 房间 Bearer 令牌 `POST /media/ticket`。响应的 `port` 与手机接入端口相同
  （APK 默认 UDP 4443），`path` 是此 UDP 监听上的 WebTransport 观看路径。浏览器使用网页
  的 HTTPS 主机名和正常证书校验，不把房间令牌或票据放进查询参数。
- 票据只在签发时对应的设备连接有效，保留 10 秒、只使用一次，放入 MoQT draft-22
  的 SETUP OUT_OF_BAND token。响应的 `namespace` 和 `catalogTrack` 给出目录入口
  `room-media/catalog`。观看会话只发布 Hub 生成的目录和经校验的媒体轨。
  撤销房间或替换设备即关闭旧观看会话。
- 音频和视频按需订阅，可复用一个观看会话。媒体和 HTTPS 共用每轨四个观看名额；
  每个 WebTransport 会话缓存池上限 768 KiB。Hub 沿用相同的帧校验与设备消费确认，
  不更改编码包或采样时间；MoQ 自带对象边界，不加 HTTPS 的外层长度前缀。
- 浏览器需要支持 WebTransport，观看端必须能直达 UDP 端口，仅映射 TCP 的代理不能承载。
  自动档的 4 秒首帧预算包含连接、目录和解码，不会因收到媒体包而延长。主轨不能持续播放时可回退 HTTPS，
  辅助来源不自动换成另一幅画面。目录暂时没有某类媒体时继续监听，媒体重新出现后恢复订阅。
  静音只取消音频订阅；在可靠流和 Datagram 之间切换偏好可复用原会话。

观看端从目录的最新组开始订阅，每个可靠组只有一条完整 JSON 快照。下例发布同一个屏幕的两种传输：

```json
{
  "version": 1,
  "revision": 7,
  "timescale": 1000000,
  "tracks": [
    {"name":"m-5","sourceId":"screen","kind":"video","transport":"stream","primary":true,"packaging":"ai-control.screen.v1"},
    {"name":"m-6","sourceId":"screen","kind":"video","transport":"datagram","primary":true,"packaging":"ai-control.screen.fragments.v1"}
  ]
}
```

`revision` 等于组号，在一个设备会话内递增；只应用比当前版本新的整份目录，允许跳过中间版本。
`tracks:[]` 表示当前没有媒体，仍可打开并监听目录。按 `kind` 与 `sourceId` 选来源，在同一个来源内
优先选所需的 `transport`，通过目录的 `name` 建立对应类型的订阅。名称保持不变时继续使用原订阅；
旧名称消失时取消该订阅，删除后重新加入的轨会获新名称。多个来源时默认选主源，也可手动选择。
手动选择的来源暂时移除时等待它恢复。只有主画面可用于坐标控制；
`codec`、`width`、`height` 可在开播后补齐。

0.6.7（51）已在 MI6（手机端仍为 0.1.88）实测。用同一台 Mac Chromium、同一房间和
同一网络交替测量，每种方式各两段 8 秒：HTTPS 的逐帧延时 P95 为 53.6–56.2 ms，
MoQ 为 51.4–54.1 ms；两种方式都没有超过 250 ms 的帧间停顿。这组短测看不出明确
延时优势。主动关闭已在播放的 WebTransport 后约 0.79 秒恢复 HTTPS 画面；向无响应的
UDP 端口建连也能回退，HTTPS 主屏及截图通过。H.264 和 Opus 的真实 WebTransport
传输已在本机协议测试验证，MI6 不支持采集播放音频。未评估公网弱网收益。
25 项中继 Rust 测试、浏览器相关回归、APK 构建及 Lint 通过，摄像头播放器包哈希不变。

#### 持续拖动控制通道

浏览器仅在 `dragDatagramSupported` 为真时用房间 Bearer 令牌调用 `POST /control/ticket`。
票据绑定当前手机连接，10 秒内单次使用，仅用于返回的控制 WebTransport 路径；
媒体票据不可互用。控制会话只订阅该浏览器的 `room-control` 命名空间，不提供视频和房间目录。
浏览器在 `commands` 可靠轨从 group 1 开始发送 `start`（归一化 `point` 与 `screenEpoch`）、
`end`（最终 `point`）或 `cancel`（直接释放，常用于原地按住后抬手）；JSON 的 `phase` 标记阶段。普通移动经 `drag-moves`
发送绝对坐标，载荷含 `point` 和 `afterCommandSeq`（本次 `start` 的 group 编号），
Datagram group ID 单调增加。只接受当前拖动较新的坐标，Hub 等待转发时只保留最新样本。

手机 Catalog 同时声明 `actions` 中的 `drag`、`dragMoveTrack:"drag-moves"` 和
`dragMoveActionAnchor:true` 才开启该能力。Hub 复用手机现有可靠命令轨发送按下、最终坐标
和抬起；普通移动继续走手机的 `drag-moves`，锚点换成 Hub 发出的按下命令编号。
Hub 在浏览器断开或手势空闲超过 8 秒时结束该手势；手机链接断开时由手机释放触点。
没有把未确认动作改走普通滑动重放。

## 弱网评测（Hub 0.6.13）

1. 管理员在 **手机远控房间 → 创建房间** 勾选“弱网评测专用房间”。默认不监听评测端口；
   每台 Hub 最多创建一个这样的房间。普通房间继续使用原来的 UDP 4443。为评测端口
   （默认 **UDP 4444**，可用 `CAMERA_HUB_REMOTE_CONTROL_EVAL_PORT` 配置）放行两端到 Hub 的流量。
2. 在测试手机上记下原房间配置，再填入新房间的设备令牌和建房回执显示的 **评测设备地址**。
   手机 App 和 Hub 可同时运行在 MI6，Mac Chrome 观看；有第二台设备时也可把片源分开。两端均需能访问评测端口，不要求同一局域网。测试结束后可以切回原房间。
   正在服务的手机保持原有房间配置；并行评测用另一台手机或独立固定片源。评测与普通房间在同一台 Hub 时仍共享 CPU 和出口带宽，压力测试宜放到独立环境。
   删除评测房间会关闭专用端口；重启会恢复房间，但不会恢复上一轮网损。
3. 在 Hub 控制台打开 **开发与诊断 → 协议评测 → 手机弱网评测**，填入专用房间的 ID 和控制端令牌。
   也可在房间管理页点击该房间的「进入评测」，或使用建房时复制的评测链接。
   普通观看页没有评测入口；原有评测房间控制链接仍会跳转到评测页。网页管理、取票和导出沿用 HTTPS，不经 UDP 转发器。
4. 手机本地循环播放相同片源，保持分辨率、帧率、码率配置和手机状态一致。先选“无注入基线”，
   点“同条件对比两种传输”；再选仅第一跳弱、仅第二跳弱、两跳都弱，点“应用预设”并重复。
   每个方向均可单独设附加时延、均匀抖动、随机丢包率、限速及队列。用多个种子重复，
   同一种子能复现相同包序的随机决策，不能保证两次真实 QUIC 发出完全相同的包序。

**评测对象是建连后的主视频。** 同一专用端口接收两条独立 QUIC 连接；每条连接在 Hub 侧使用
独立转发套接字，经设备身份 / 单次观看票据鉴权后绑定到当前这一轮。握手和校时不加网损。
开始后，两个方向的 UDP 数据、ACK、重传和协议控制包都受对应规则约束；手机的第一跳控制信令也会受影响。
普通媒体端口不经过转发器。评测只订阅指定的可靠轨或 Datagram 轨，不自动换轨或回退 HTTPS。
手机 0.1.94 支持显式开关第一跳补发并回报补发计数；较早设备只能使用固件默认策略，
结果会标记 `firmwareDefault`。第二跳开关只作用于本轮观看连接，两轮都用 200 ms Datagram 组帧窗口。

**读结果：** 首帧从启用网损回执到浏览器首次绘制；其余播放指标只算预热后的采样段。
端到端延时从手机采样到 Canvas 绘制，在无注入时先校时、停止网损后再复核；不可校准或漂移超出
两次误差预算时不发布延迟分位。及时绘制率用“阈值内绘制数 /（片源目标 FPS × 采样秒数）”，
分母是目标而非发送端实测帧数。自 Hub 0.6.15 起，相邻绘制间隔严格超过 200 ms 记一次卡顿，累计整个间隔，包含采样首尾；导出含门限和相对绘制时间。此前版本的历史数据使用 250 ms，不能直接混合比较。
接收 / 解码 / 绘制计数、P50/P95/P99、等待关键帧丢弃、恢复耗时、四向 UDP 限速丢队列及随机丢包数均可导出。
补发分片数指交给 QUIC 的次数，不能直接当作成功补回的帧数；上行计数不可得时为 null。网络计数覆盖预热和采样。
测试页面最多保留最近 24 轮，JSON 不包含房间令牌或画面，可重新导入最后一轮配置。
退出、取消、换设备或超时会解除网损。首版不测跨公网握手、音频播放质量或 TCP/HTTPS 公平对照。

本机用真实 QUIC 发布端、Hub 和 Chromium 做过对照：无注入时两种传输均绘制了 H.264 帧；
分别把手机→Hub、Hub→浏览器设为 100% 丢包，目标方向没有转发包，该轮没有绘制帧，
也没有请求 HTTPS 视频。恢复无注入后重新收到画面；停止、关页释放、导出和重新导入配置均通过。
这验证的是评测入口，不是 K50 公网条件下某种协议性能更好的证据。

MI6 同机两跳实测的固定运动片源、五种网损配置和自动对照步骤见
[实机弱网评测](../tests/integration/weaknet_benchmark/README.md)。原始设备报告和房间凭据保存在仓库外。

**主视频 Datagram 的自适应编码。** Hub 0.6.14 根据出站分片在缓存中的等待、已跳过的
分片和关键帧请求，为声明 `adaptiveVideoBitrate` 的手机选择 700、420、260 或 180 kb/s。
只在主 Datagram 是唯一视频观看者时降低目标；恢复时逐档升回。被控端 0.1.96 还会按
已编码的 AVC 字节适度跳过未来采样。低档位可能降低实际更新帧率或文字清晰度。
这不改变 QUIC 拥塞控制、逐跳补发或浏览器组帧规则，也不更改 HTTP 控制端接口。

MI6 同机中继、Mac Chrome、固定 30 Hz 滚动画面的观看端单跳对照中（3 种子，
3 秒预热、15 秒采样；本段历史数值使用旧版 >250 ms 口径），下行抖动时新旧 Datagram 累计卡顿中位数为 2.11 / 12.36 秒；
640 kb/s 窄带时为 0.34 / 9.18 秒。同期固定码率 Stream 分别为 4.00 / 3.23 秒，
但绘制 FPS 更高；在独立的“正常→受损→恢复”样本中 Stream 全程卡顿也更少。
这里比较的是完整方案，不能推导为同一编码序列下 Datagram 一定优于可靠流。

## 设备接入约定

1. 使用 TLS 上的 raw QUIC，协商 `moq-transport-22`。在 MoQT `SETUP` 中发送 `AUTHORIZATION TOKEN`，Token Type 为 `0`，内容为创建房间时得到的 `deviceToken` 的 ASCII 字节。令牌绑定到房间与已登记的设备，不放在 URL 中。
2. 在 `remote/<roomId>/device` 发布 `catalog` 和 `results`。Catalog 的 `control` 至少包含 `controlSessionId`、`commandsNamespace`、`commandsTrack`、`resultsTrack`。其中 `controlSessionId` 采用与房间 ID 相同的字符规则；`commandsNamespace` 必须为 `remote/<roomId>/control/<controlSessionId>`，轨道名分别为 `commands`、`results`。
3. Hub 根据 Catalog 发布 `commands`。设备从 group 1 按升序订阅。设备把 `{"type":"ready","version":1,"instanceId":"…"}` 写到 `results` 的 group 0。Hub 收到后原子切换房间路由；未就绪的连接不会抢占旧设备。
4. `commands` 每个 group 放一条 JSON 消息，`seq` 等于 group 编号。动作消息含 `type:"action"`、`seq`、`instanceId`、`controlSessionId`、`requestId`、`path:"/api/v1/actions/tap"` 和原始 `body`。无动作时 Hub 发 `type:"ping"`，该消息只含公共信封字段，无需应答。
5. 设备从 `results` 的 group 1 起连续写入 `{"type":"result","instanceId":"…","requestId":"…","httpStatus":200,"body":{…}}`，一条结果占一个 group。`instanceId` 与 `requestId` 对应原动作。

### 可选实时媒体轨

设备持续在上行 `catalog` 发布完整快照，根字段 `timescale` 为 `1000000`。
根字段 `media` 的每条记录包含 `name`、`sourceId`、`transport`（`stream` 或 `datagram`）
和 `primary`；`tracks` 中必须有同名 MSF 描述，且声明 `role`（`video` 或 `audio`）
和 `isLive:true`。同一来源的各传输变体使用相同的 `sourceId` 和 `primary`。
每类最多一个主源，每个 Catalog 最多 8 条公开媒体轨。Hub 只接纳当前设备命名空间内的合法绑定，
从房间的 `remote/<roomId>/device` 按需订阅；未列入 `media` 的轨不公开。

- 视频：可靠流封装 `ai-control.screen.v1`；Datagram 封装 `ai-control.screen.fragments.v1`。
  编码器尚未给出 SPS 时可省略 `codec`。可靠流每组从 IDR 开始，增量帧留在同一 GOP。
- 音频：两种传输均使用 `ai-control.audio.v1`，声明 `codec:"opus"`、`samplerate:48000` 和
  `channelConfig:"2"`。可靠流允许约 60 ms 的音频组乱序窗口。

`videoSupported` / `audioSupported` 表示当前有供 HTTPS 接口使用的主可靠轨。
目录先于采集发布；设备按订阅需求开启或停止采集，Android 授权和能否立即产出首包仍以实际情况为准。
格式元数据变动不会重建已有媒体轨。

Hub 在读到主画面的可靠视频对象后，通过原有 `commands` 发送累计 `{"type":"videoConsumed","timestampUs":"…",…}`，与点击和保活共用序号。多个观看者只推进同一连接已读的最大视频 PTS。这个确认只表示 Hub 已读到视频对象；辅助视频及音频不占主画面的确认窗口。

#### 视频延时

手机接入时通过 Catalog 的 `control.videoClock:true` 声明校时能力；网页绘制主画面时才使用它。
前台有新视频画面时，网页最多每 5 秒发一次无正文的 `POST /clock`；动作忙或手势进行中时跳过。
Hub 复用设备的 commands/results 轨发送 `type:"clock"`，`id` 为命令 `seq` 的十进制字符串。
手机在 Android 事件线程直接回执 `type:"clock"`、`id`、`instanceId`、`receiveTimeUs` 和
`sendTimeUs`，与视频采样使用同源 `System.nanoTime()`，不等待动作执行。每房间一个在途，
间隔至少 2 秒，1 秒无有效回执只结束探测；迟到回执不参与后续探测。

浏览器从最近 30 秒选扣除手机处理时间后往返最短的样本，拒绝剩余往返超过 250 ms 的样本，
按四时间戳估算偏差，误差估计为剩余往返的一半（显示时另计 1 ms 取整余量）。
只统计实际绘制的帧，不把 Hub 收包或浏览器解码时间当作端到端。该估值包含编码、
传输、Hub 等待和解码，不包含输入响应、手机采样前的处理或浏览器物理扫屏时间。

MI6 与 Mac Chromium 实测中位数 38 ms（所见校时误差约 ±13 ms）；浏览器解码后
人为加 100 ms 等待时中位数为 134 ms。Hub 0.6.6 配旧手机 0.1.87 的视频、截图、
主屏操作正常，网页不发探测。23 项 Hub 中继用例及新旧客户端浏览器回归通过。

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

0.6.12：35 项原生远控回归、真实 Chromium 双跳转发用例、4 项浏览器组帧用例、
Web 类型检查和 Android 构建、单测、Lint 通过。配合手机原生发布器分别在两跳注入丢包，
浏览器校验原始关键帧组装结果并解码通过；未据此验证公网弱网性能。
已在 MI6 覆盖安装 Hub 0.6.12（56）与手机 0.1.92（93）。两房间重新上线，
摄像头与语音服务恢复；Chrome 实机 Datagram 播放 8 秒绘制 238 帧，
主动关闭媒体 WebTransport 后恢复 HTTPS，设备下发的播放器与本地构建一致。

```sh
python3 moq/prepare-deps.py
cargo +1.95.0 test --locked --features remote-control --bin camera-hub -- remote_control
```

测试使用本地 HTTPS 和真实 UDP/QUIC socket，覆盖截图后按帧点击、2 MiB 图片、超时与迟到回执、音视频按需订阅、GOP 内连续帧、视频消费确认、多观看者、跨房间隔离、连接替换/撤销和空闲保活。模拟设备发布 Catalog、编码对象及回执；这组测试不替代 Android 设备实测。

0.6.11 本地验证：33 项原生远控回归与 1 项真实 Chromium 双跳 Datagram 用例通过。
测试只先发送 80 KiB 帧的首片，观察到浏览器收到后才发送剩余分片；随后完成组帧，
并收到 Opus 包。另覆盖双观看者独立读取、最后订阅释放、重复片不续期、缓存上限、
GOP 淘汰、MTU 不兼容、关键帧请求鉴权与限频。3 项网页传输选项 / 回退回归、
Web 类型检查、APK 构建和 Lint 通过。两跳媒体补发均关闭。

已在 MI6 覆盖升级至 Hub 0.6.11（55）与手机 0.1.91（92），两端房间与 Hub 配置保留，
录屏、摄像头和语音服务恢复。Mac Chrome 实际 Datagram 播放 24 秒绘制 711 帧，
画布零隐藏，最大帧间隔 68.1 ms；HTTPS 与 Datagram 混合观看、松手前设置页滚动、
主屏和截图通过。主动关闭媒体 WebTransport 后约 249 ms 恢复 HTTPS 绘制。
手机 MIUI 锁屏权限已恢复，实际息屏后可解锁进入默认桌面。
未据此确认公网弱网、跨观看者出口公平或 Android 10+ 实机音频效果。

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

0.6.4 新增 3 项指南 / 契约回归，连同既有房间用例共 17 项通过。覆盖 HTTPS 限制、
控制令牌与设备令牌区分、跨房间隔离、管理员 Cookie 不替代令牌、删房撤权、
离线发现、就绪前不发布能力、连接替换后更新契约、引用闭包和 Host / Forwarded 不影响地址。
完整 OpenAPI 与运行时房间契约通过 OpenAPI 3.0 校验；网页离线复制、剪贴板拒绝提示、
无凭据禁用复制和完整 Hub 路由下的匿名指南读取通过。Rust 构建、Web 检查 / 构建、
APK 构建与 Android Lint 通过；未采集覆盖率百分比。

MI6 已安装 Hub 0.6.4（48），手机远控仍为 0.1.86（87）。仅用房间 Bearer 令牌完成
「读取指南 → 读取契约 → 截图 → 按所见截图点击『我的设备』→ 再截图确认」；
实机契约包含截图、视频和点击，不包含 Android 9 不支持的应用播放音频。
无登录状态 Chromium 的「更多 → 帮助 → 复制 AI 接入信息」通过，页面无脚本错误，
也没有管理员链接或会话 Cookie。覆盖升级保留原配置、证书、房间与登录会话，
摄像头 / 组件 / 语音服务恢复。使用 ADB 设置测试前置画面，结束后恢复熄屏设置；
上述结果不代表已支持中继解锁，也未扩大跨网络、手机 Chrome 和 Android 10+ 音频验证范围。
