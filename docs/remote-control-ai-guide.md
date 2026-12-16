# Hub 中继：房间 AI 接入指南

本文由 Hub 的固定模板、统一 OpenAPI 契约和当前房间状态生成。无需 Hub 管理员账号；
使用提供者交给你的本房间控制端令牌，所有请求必须经 HTTPS。
不要把手机直连指南中的地址替换成 Hub 后照搬：中继当前仅支持下述能力。

## 当前状态

{{STATE}}

```json
{{CONTEXT}}
```

`apiBase`、`guideUrl`、`openapiUrl` 均相对于你获取本文档时使用的 Hub HTTPS 源站
（包含非默认端口）。保持同一源站，不从响应的 Host 或代理头推导其他地址。
`observedAt` 是 Hub 生成本说明的时间；这不是持续推送的状态。
`permissionState: unknown` 和 `deviceVersion: null` 表示当前中继协议未上报这些信息，
不能解释为已授权。每次上线或 `instanceId` 改变后重新获取状态、指南和 OpenAPI。

## 当前声明的接口

以下路径相对于 `apiBase`。OpenAPI 仅包含本房间控制端接口，不提供管理权限。

| 方法 | 路径 | operationId |
| --- | --- | --- |
{{OPERATIONS}}

离线时只保留状态、指南与 OpenAPI 接口。在线时按设备声明筛选截图、视频、音频及动作。
`tapSupported`、`swipeSupported`、`globalActionsSupported` 分别表示点击、滑动和
返回 / 主屏 / 最近任务；旧版手机仅声明点击。能力声明不代表此刻已获得 Android 无障碍、
录屏或音频权限，实际调用仍可能返回不可用。

## 接入顺序

网页可在「音视频传输」里选择 MoQ。协议客户端用 `POST /media/ticket` 得到观看入口，
订阅返回的 `namespace` / `catalogTrack`，持续读取可靠完整快照；按 `sourceId` 选择来源，
从同一来源的 `transport` 变体选择轨道。使用快照的 `name` 订阅，移除的轨要取消订阅，
未变化的轨可继续使用。空目录可继续监听；状态和票据不用于推断轨道名。
Hub 收到一个视频分片或 Opus 包即可转发，不等待整帧，也不解码。每个观看者独立排队，
音频优先于视频；这不保证不同观看者之间的全局发送顺序或带宽。支持补发的版本会在各跳
分别尝试补齐视频分片；补不齐时由浏览器等待下一张完整关键帧，或用 `POST /media/keyframe` 请求。
Hub 0.6.14 与支持 `adaptiveVideoBitrate` 的设备在单人观看主 Datagram 视频时可下调编码码率，
降低积压、改善连续性；恢复后逐级升档。没有面向控制端的任意码率设置接口。
默认仍为 HTTPS；主媒体无法持续播放时可自动回退。混用两种传输的观看者会使手机
同时发送可靠媒体与 Datagram，增加上行带宽，编码仍复用一次。

1. 从提供者的链接取 Hub HTTPS 源站、房间号与控制端令牌。浏览器控制链接中的
   `#token=…` 是 URL 片段，HTTP 客户端不会自动把它变成认证信息。
2. 将令牌放入 `Authorization: Bearer <controllerToken>` 请求头。
   不使用设备令牌、Hub 登录 Cookie 或手机直连密钥，也不要把令牌加进 API URL。
3. 获取 `/status`、`/guide` 和 `/openapi.yaml`（或 `/openapi.json`）。
   确认 `connected`；为 false 时等待设备上线并重新获取契约。
4. 若支持截图，获取 `/screen/latest.jpg`，检查 HTTP 成功及 `Content-Type: image/jpeg`，
   查看图像，保留同一响应 `X-Frame-Metadata` 中的 `instanceId`、`frameId`、`screenEpoch`。
5. 根据刚看到的图像和当前契约选择点击、滑动或系统按键。等待结果，然后重新截图确认。

只执行使用者授权的操作。契约提供 `/actions/swipe` 时，可用相同的 `from` 和 `to`
执行定时原地按住，例如 `durationMs: 700`。实时按住和拖动由视频网页的独立控制通道处理。
中继 HTTP 接口不支持输入文字、解锁、UI 树、应用列表或文件访问；不要猜测调用手机直连接口。

## HTTP 示例

弱网评测限管理员创建的专用房间。仅在房间返回 `evaluation:true` 且用户要求评测时，
使用房间契约的 `/evaluation` 和本轮 `/evaluation/{run}`，或打开 `/phone-evaluation`。
普通房间不会开放这些操作。评测不向普通视频接口回退，runId 与观看票据只用于本轮。

把源站和令牌替换为提供者给出的值；不要禁用 TLS 证书验证。

```sh
export HUB_ORIGIN='https://hub.example.com:8443'
export ROOM_TOKEN='<controllerToken>'
export API_BASE="$HUB_ORIGIN{{API_BASE}}"
curl --fail-with-body -H "Authorization: Bearer $ROOM_TOKEN" "$API_BASE/status"
curl --fail-with-body -H "Authorization: Bearer $ROOM_TOKEN" "$API_BASE/guide"
curl --fail-with-body -H "Authorization: Bearer $ROOM_TOKEN" "$API_BASE/openapi.yaml"
curl --fail-with-body -D frame.headers -o frame.jpg \
  -H "Authorization: Bearer $ROOM_TOKEN" "$API_BASE/screen/latest.jpg"
```

只有截图成功且你已查看 `frame.jpg` 后才构造动作。失败响应正文是 JSON，不能当作图片。
将以下字段替换为这张截图的真实引用；`requestId` 每次新动作使用新值。
`point.x` 和 `point.y` 从图像左上到右下均为 0–1，不使用网页上的像素坐标。

```json
{
  "requestId": "tap-unique-001",
  "instanceId": "<这张截图的 instanceId>",
  "frameId": "<这张截图的 frameId>",
  "point": {"x": 0.4, "y": 0.6}
}
```

将构造的 JSON 保存为 `tap.json`，然后执行：

```sh
curl --fail-with-body -X POST -H "Authorization: Bearer $ROOM_TOKEN" \
  -H 'Content-Type: application/json' --data-binary @tap.json "$API_BASE/actions/tap"
```

视频画面可使用所见帧的 `instanceId` 和 `screenEpoch` 替代 `frameId`。
两种引用仅传一种。当前契约列出 `/actions/swipe` 时，可用同样的引用传入：

```json
{
  "requestId": "swipe-unique-001",
  "instanceId": "<这张截图的 instanceId>",
  "frameId": "<这张截图的 frameId>",
  "from": {"x": 0.8, "y": 0.5},
  "to": {"x": 0.2, "y": 0.5},
  "durationMs": 300
}
```

`durationMs` 为 50–5000 的整数，默认 300；滑动超时预算为该时长加 5 秒。
当前契约列出 `/actions/global` 时，用当前状态的 `instanceId`、新的 `requestId` 和
`action: "BACK"`、`"HOME"` 或 `"RECENTS"` 调用，无需帧引用。每个房间所有动作
共用一个执行槽，等待前一个动作完成再发下一个。

视频与音频是独立的长度前缀二进制 HTTP 流，格式见 OpenAPI 的 `MediaStream`，
不能作为普通 MP4 或直接放入 `<video src>`；AI 的基础操作循环优先使用截图。
`videoClockSupported` 为 true 时，`POST /clock` 可用于估算视频采样到绘制的延时；
截图和动作不依赖此接口。探测忙、超时或未校准时仍可继续控制，无需立即重试。

`dragDatagramSupported` 是网页持续拖动能力，`/control/ticket` 只供该交互通道使用。
自动化客户端仍用本指南的 HTTPS 点击和单次滑动接口。
Hub 也可为支持视频或音频的房间签发短时 WebTransport 观看票据。只用普通 HTTP
工具的客户端继续使用 `/screen/video`、`/screen/audio`，无需调用票据接口。

## 失败与恢复

- `401`：房间或控制端令牌不正确；向提供者核对，管理员登录不能替代房间令牌。
- `403 https_required`：改用提供者指定的 HTTPS 地址。
- `503 device_offline`：设备未就绪，稍后重新读取状态；不可据缓存状态发送动作。
- `501`：本次连接未声明该能力；重新读取指南和契约。
- `409`：连接实例或画面引用已变；重新取图并判断，不套用旧坐标。
- `429`：已有请求执行或媒体订阅达到上限；先等待正在执行的请求。
- 截图 `504 snapshot_timeout` 可重新抓图，系统权限或采集暂不可用以错误正文为准。
- 动作 `502/504 action_outcome_unknown`、网络中断或没有拿到回执：**不要自动重放动作**。
  请求可能已经执行，先重新观察画面并让使用者决定是否发起新动作。

指南和 OpenAPI 不包含令牌。房间删除后原令牌立即失效；拿到完整控制链接或
AI 接入信息的人可控制该房间，分享前确认接收者。
