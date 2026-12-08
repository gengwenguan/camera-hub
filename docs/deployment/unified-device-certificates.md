# 设备本地私钥与统一证书同步

Hub 新增专用证书管理 Token、HTTPS info/sync、外部 CSR 签发和 DNS 引用管理。客户端 TLS 私钥只在设备生成和保存，新接口仅返回证书链。所有设备共用一份证书 Token，它与代理、QQ、管理员会话独立。

在 Hub 的 DDNS 页面查看接入地址、复制 Token、查看登记服务和暂停/删除。先配置 DNSPod 主域与凭据、启用 DDNS worker 和进程内证书自动续期；Hub 自用 ACME 首先恢复 8443，随后为登记设备签发。端口沿用部署的 TLS bind。

设备填写 Hub HTTPS 地址（例如 `https://hub.example.com:8443`）、Token、子域名标签（例如 `camera-01`）。其他设备处于与 Hub 相同的家庭公网 `/64`；客户端检查稳定地址与前缀，提交实际 IID。主域通过 info 获取，不能从 Hub URL 推断。

## 接口与权限

| 接口 | 权限 |
| --- | --- |
| `GET /api/v1/device-services/info` | HTTPS + 专用 Bearer |
| `POST /api/v1/device-services/sync` | HTTPS + 专用 Bearer |
| `GET /api/v1/device-services` | HTTPS + 管理员会话；no-store 概览与 Token |
| `POST /api/v1/device-services/token` | HTTPS + 管理员会话；显式重置 Token |
| `POST /api/v1/device-services/manage` | HTTPS + 管理员会话；device_id / service_id / action（enable、disable、delete） |

info 返回 protocol_version=1、base_domain、hub_device_id、hub_ipv6、ipv6_prefix；无可用稳定地址时网络字段为 null。它不返回凭据。

sync 示例：

```json
{
  "protocol_version": 1,
  "device_id": "camera-01",
  "service_id": "camera",
  "domain": "camera-01.example.com",
  "ipv6_iid": "0000:0000:0000:0101",
  "csr_pem": "<完整 PKCS#10 PEM>",
  "registration_revision": null,
  "installed_version": null,
  "last_installation": null
}
```

首次登记不填 revision；后续保存响应的 registration_revision，修改域名、公钥或 IID 时必须携带当前修订。CSR 必须签名有效且仅有一个 SAN，完整匹配登记域名。域名限制为主域下一个合法标签。

修订不匹配时返回 409 `revision_conflict`，并附当前 `registration_revision`、`domain` 和 `ipv6_iid`。
客户端保存当前修订，重新读取实际本机地址后再同步自己的目标，不能回写缓存中的旧 IID。
同设备某个已登记服务携带正确修订修改 IID 时，Hub 在同一事务更新该设备所有服务的 IID，
并递增相关登记修订；证书域名与公钥未变时保留证书缓存。

202 返回待签发状态和 Retry-After；200 返回 certificate.state=ready、version、changed、not_after_epoch、renew_at_epoch，changed=true 时包含 chain_pem。时间均为 Unix 秒；版本为 `sha256:` 加链中每张 DER 的四字节大端长度和 DER 内容的 SHA-256。PEM 换行不影响版本。

同步响应另有 `management: {state, error, error_kind, retry_at_epoch}`。当前证书仍有效时
返回 ready，并独立携带续期失败状态；设备展示错误而保留旧 HTTPS。待签发响应兼容保留
`certificate.error`。`retry_after_seconds` 与 Retry-After 按真实重试时间返回：
首次通常 30 秒，失败退避最长一天；有有效证书时最长一小时。
错误类别为 temporary、configuration 或 rate_limited。

签发重试从配置的初始间隔开始指数退避，加最多 20% 正向抖动，上限一天；
明确凭据/权限错误至少一小时，CA 返回的 Retry-After 是最低等待时间，可超过一天。
失败计数、类别和下一次尝试时间持久保存；成功后清零，配置变更或恢复管理重置退避。
12 小时正常检查与设备一小时同步周期保留，普通同步不会提前重试失败签发。

设备校验域名、公钥、有效期和版本后原子安装；后续同一请求上报实际 installed_version 及 `last_installation: {"attempted_version":"sha256:...","ok":true,"error_code":null}`。安装失败保留旧生效版本，按退避重试，不连续领取/报告循环。

401 表示 Token 失效；403 service_disabled 表示管理员暂停；409 表示域名或修订冲突；503 表示 DDNS 或证书自动续期尚未配置。Cookie 不能代替设备 Bearer，设备 Token 不能访问管理操作。

## 状态、缓存和迁移

DDNS 页先展示自动续期状态、每个服务的有效期/续期起点/安装回执/最近同步，
接入地址与 Token 默认收在“接入新设备”中；没有设备时自动展开。
有效证书与续期失败分别显示，最近同步超过两小时提示“同步信息较旧”，不代表业务离线。
暂停仅停止 Hub 管理，删除移除登记并按引用清理 DNS，均不吊销已签证书。
Hub 本机 TLS 结合证书有效期判断，过期拒绝新连接；已有连接不强制终止。

登记、CSR、公钥指纹、证书、订单 URL 与签发目录持久保存在证书 state 目录的 device-services.json（0600），不接受设备私钥。重复同步复用登记及当前匹配证书；续期复用已保存 CSR。进行中的 ACME 订单恢复原 URL，域名或公钥变更的旧结果不能覆盖新登记。

AAAA 使用 Hub 当前稳定前缀 + 实际设备 IID。多个同设备服务共享域名和 IID；Hub 自用域名只能由识别为 Hub 本机的设备引用。设备创建的记录保存在 DDNS managed_records，普通表单不能覆盖；删除最后一个引用后由原 DDNS 删除日志重试清理。预先手工配置的记录不被收养或误删。

仍有设备登记时，DDNS 表单不能更换管理主域，即使全部登记引用的是已有手工记录。
管理员应先清理登记再修改主域；登记和主域更新共用锁，避免并发保存产生无法恢复的旧域名引用。

旧 V831 WebSocket 证书包协议继续兼容未迁移设备。域名登记进入新 CSR 通道后，Hub 停止该域名的旧 key 下发。迁移设备复用能读取的原本机私钥，否则生成新的本机密钥；旧证书仍可服务直至新证书安装。确认实际 HTTPS 握手及新版本后，管理员可清理旧域名私钥缓存；运行材料不提交源码。

2026-12-07 已在 MI6 部署 0.5.32，保留原配置、自用证书及管理员会话。
实测专用 Bearer 的 info 请求成功，缺失/错误 Bearer 和管理员 Cookie 均不能代替设备凭据；
设备 Bearer 不能访问概览、重置或服务管理接口，明文设备接口返回 426。
手机同机接入已经完成 DNS-01 签发、独立公钥证书安装、9443 受信任握手和安装回执，
同域名 Hub 8443 与手机 9443 的公钥不同。

camera-rust ARM 版本已部署，三字段配置和原私钥复用通过；修正默认 CSR CN 后，
真实签发、安装回执、443 HTTPS 与 8444/8445 WSS 受信任握手通过，收到实况和音频媒体数据。
Hub DDNS 页面实际显示手机和摄像头两个已安装服务。
以上本地构建与实机验证分开记录；本轮复用原有 AAAA，新自动记录增删、
断电恢复、真实前缀变化及到期续期仍待后续实机验收，
不为测试反复强制生产签发。

2026-12-08 已覆盖部署 0.5.33 / code 39，运行中引擎和 Web 资源与构建哈希一致。
签发失败退避、CA 等待时间、独立续期错误和有效期判断已接入，相关本地测试通过。
两项服务保留原登记、Token 和已安装版本；实机 HTTPS、手机 JPEG、摄像头视频/音频 WSS
及 DDNS 桌面/窄屏页面复验通过。自然续期、断电和前缀变化的实机边界仍如上述。
