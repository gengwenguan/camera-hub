# MI6 两跳视频弱网对照

手机 App 与 Hub 可以部署在同一台 MI6；用 Mac Chrome 打开专用评测房间。第一跳、第二跳的模拟器仍是两条独立 QUIC 连接。这个拓扑便于隔离差异，不能模拟两台无线设备之间的所有竞争。

1. 按 [房间设置说明](../../../docs/remote-control.md#弱网评测hub-0613) 创建临时房间，备份被控端原房间配置。保持相同编码配置、录屏状态和屏幕亮度；避免来电、自动熄屏、通知或手动操作。
2. 在被控端浏览器打开这里的 `motion.html`。它按单调时钟绘制 30 Hz、4 秒一循环的滚动列表和移动标记；每约 4 秒向同源 `POST /tick` 发送实际更新率、遗漏的更新数、可见性及视口大小。可用只监听回环的本机 HTTP 服务及 ADB reverse 提供页面；此通道不搬运被测视频。网页 Canvas 为 720×1280，实际编码尺寸以接收端输出为准。
3. 在仓库外建立仅本机用户可读的 JSON，内含 `origin`（Hub HTTPS 源）、`room`、`token`（本轮控制令牌）；不要把文件或含令牌的 URL 放进命令历史、报告或仓库。
4. 安装 Python Playwright 并使用支持 WebTransport、H.264 WebCodecs 的 Chrome。执行：

   ```sh
   python3 tests/integration/weaknet_benchmark/run.py \
     --access /path/to/private-room.json --output /path/to/private-results
   ```

   默认按种子 73、109、137 重复，每轮预热 2 秒、采样 12 秒。每个种子打乱工况顺序并轮换协议顺序。相同工况与种子限制的是模拟器规则，不是令两条协议遇到逐包相同的网络轨迹。真实拥塞控制、帧尺寸、补发和 ACK 会改变包序。测试始终固定主视频轨，不订阅声音、不允许回退到 HTTPS 视频。

| 工况 | 前向主要注入 | 要回答的问题 |
|---|---|---|
| `clean` | 无注入 | 两条链路能否稳定达到片源帧率？ |
| `up_wifi` | 手机→Hub 23±16 ms、1% 随机丢包、2.4 Mb/s | 第一跳波动的影响？ |
| `down_cell` | Hub→观看者 37±26 ms、1.5%、2 Mb/s | 最后一跳波动的影响？ |
| `dual` | 上行 24±16 ms、0.8%、1.8 Mb/s；下行 35±22 ms、1.2%、1.6 Mb/s | 两跳影响叠加时是否更适合放弃迟帧？ |
| `queue` | 下行 48±22 ms、0.5%、640 kb/s、48 KiB 队列 | 链路接近饱和时画面是落后还是停住？ |

完整四方向参数（含 ACK 返回方向）见 `run.py:CASES`。主指标是 200 ms 内绘制数 / 目标帧数、采样至 Canvas 绘制 P95，以及相邻绘制严格超过 200 ms 的次数、总时长（含窗口首尾；等于 200 ms 不计）。从 Hub 0.6.15 起导出门限和逐帧绘制偏移，旧版 >250 ms 汇总不可直接改称 >200 ms。延时只描述实际画出的帧；绘制并不保证某帧真正独占一次屏幕刷新。

`--arms stream old candidate` 可做第三组试验；用 `--candidate-bundle` 指定单独构建的接收器。仅在该测试页替换浏览器资源；确认改进后再更新普通观看页。正式结果不要开启分片插桩。每轮单独保存 JSON；对同一目录重启会跳过已有结果，变更配置或代码时必须换目录。

要单独定位接收端丢帧，可在安装过 `web-src` 依赖后，用 `node tests/integration/weaknet_benchmark/trace-bundle.mjs ingress /path/outside/checkout/trace.js` 生成诊断包，然后运行 `--arms old --old-bundle /path/outside/checkout/trace.js --packet-traces`。用 `ingress` 记录进入组帧器的分片头和“帧号已退休”标记；用 `eligible` 在已退休帧过滤后记录。记录点在 SDK 之后，看不到未到达浏览器的包或 SDK 更早丢弃的包。复查时不要把诊断轮混进未插桩的正式比较。

结束后恢复被控端原房间与熄屏时长、关闭临时片源、删除评测房间与临时端口映射，确认原业务服务恢复。

只对**观看端这一跳**施加网损时，也可以用普通房间的控制端令牌运行
`python3 tests/integration/weaknet_benchmark/last_hop.py --access /path/to/private-room.json --output /path/to/results`。
这会对单独启动的 Chrome 建立本机回环 UDP 转发，仅改变它自己的 WebTransport 媒体与反向 ACK，
不需要访问房间管理接口、不更改房间设置，也不会模拟手机到 Hub 的网络。票据、TLS、媒体订阅、
解码和校时仍为真实连接；页面的开始/结束由这个本机转发器响应，网络数据来自其 UDP 计数。
稳态默认三种子、预热 3 秒、采样 15 秒。另用 `--cases swing --seeds 211 --warmup 3 --duration 37`
测同一会话从正常（8 秒）到下行抖动（15 秒）再恢复（17 秒），不重建 QUIC。两个评测器的
网损规则相似，但随机数实现、注入位置和真实底层链路不同，不能把它们的数字直接当作同一批样本。

固定源 CDN 对照以不可变的 Annex-B H.264 访问单元作为输入，两条轨道都忽略码率与额外 IDR 请求，使用相同 GOP、内容字节与采样时钟。参考场景定义见 `cdn_profiles.py`；浏览器每轮可导出帧时间复核卡顿。不要以标称码率相同代替逐帧内容一致，也不要把可控手机端的自适应收益算为 CDN 协议收益。

- [RFC 8868 §§4.1–4.5](https://www.rfc-editor.org/rfc/rfc8868.html#section-4)：时延、独立/相关丢包、按排空时间定义的队列与允许/不允许乱序的有界时延波动。
- [RFC 8867 §5.1](https://www.rfc-editor.org/rfc/rfc8867.html#section-5.1)：相对参考容量 1.0→2.5→0.6→1.0 的阶跃。短测按比例缩短时间，不等价于足时长 RFC 测试。
- [RFC 8869 §§2–3](https://www.rfc-editor.org/rfc/rfc8869.html#section-2)：蜂窝与 Wi-Fi 切换可造成暂时中断、排队和突发释放。具体中断时长为实验选择，不是规范默认。
- [MMSys 2013 移动吞吐数据集](https://skuld.cs.umass.edu/traces/mmsys/2013/pathbandwidth/)：使用公交原日志的下载字节和采样间隔重放吞吐包络；原始数据不是 UDP 丢包轨迹，也不是今天 5G 用户的统计分布。

可在装有 Chrome、Python Playwright、OpenSSL、shasum 和项目 Rust 工具链的 Mac 上复跑，
无需 MI6 或真实房间。在 `ai-control-agent/moq` 和本仓 `moq` 分别执行已提供的
`prepare-deps.py`。将本次报告的 `fixed-2m.h264` 和 `source-manifest.json` 放在同一目录：

```sh
python3 tests/integration/weaknet_benchmark/cdn_fixed.py \
  --agent-root /path/to/ai-control-agent --clip-dir /path/to/report \
  --output /path/to/new-results --cases clean iid1 burst1 short_queue --seeds 73 109 137
```

运行器独立创建回环证书和测试房间，将不可变 AU 送入真实手机 Rust 发布栈，并在浏览器校验每个送解码的 AU 哈希。
`up_iid1` 仅整形第一跳，`both_iid1` 各跳独立整形；`long_step` 保留 40/60/80 秒三个变档点。
受控结果不能和已经受公网底层路径限制的 MI6 现场样本合并平均。

固定源结果的 `latencyMetrics` 同时导出 P50/P95/P99、送入 WebCodecs 到 Canvas 的耗时，
以及按时间加权的画面年龄。画面年龄是“当前仍显示的那帧距其源发布时间有多远”；
`freshTimePercent` 统计年龄不超过 200 ms 的时间比例，没画面和冻结在旧帧上的时间均计入分母。
这样可以区分“已画出的帧很快”与“多数时间有新画面”。某个年龄分位落在无画面区间时为 null。
固定片源的起点是编码后 AU 的计划发布时间，不含离线编码、Android 采集或屏幕物理刷新。

使用 `--protocols datagram` 可只跑一臂；`--receiver-bundle /path/outside/checkout/candidate.js`
仅替换测试浏览器的接收模块。每轮记录 bundle SHA-256，候选必须用新目录保存结果。
两臂仍校验源内容和每个送解码 AU 的哈希，不允许降码率或丢源帧来制造不等画质的协议优势。
另用 `--candidate-bundle` 可增加第三臂并轮换顺序。`--continue-on-error` 将未完成轮次及其阶段
记入 `excluded.jsonl` 后继续。汇报须同时列出这些轮次：源时序失效不构成协议坏结果，
但播放中连接结束属于失败；不能用完成轮次的中位数掩盖它，也不能将它改记成正常零帧。

发送策略对照用 `cdn_sender.py`，参数同样需要 `--agent-root`、`--clip-dir`、`--output`，
另有 `--modes stream baseline key-copy gop-gate guarded-copy`。每一轮都重新创建 Hub、
设备发布会话、观看会话及证书；种子固定网损规则，模式顺序轮换，`ledger.jsonl` 记录全部结果与失败。
源帧仍是同一不可变文件，不接受降码率或额外 IDR 请求。

这些策略仅存在于测试构建的 `datagrams_experiments.rs`：
- `key-copy`：完整 IDR 的原片交出后再交一份相同 ID/字节的副本；每 GOP 一份，
  最多保留 48 KiB 引用，片从入缓存起满 160 ms 或新 GOP 到来即放弃。副本同样占用 QUIC 拥塞窗口。
- `gop-gate`：本观看者发现分片在本地被淘汰后，停止发送依赖它的预测帧，等完整新 IDR 恢复。
  一旦已经跳过某个预测帧，迟到的旧 IDR 尾片不能恢复那条已断的参考链。
- `guarded-copy`：组合上述两项。

正常 Hub/APK 不编译这些策略，不通过环境变量改变生产行为。只有重复评测明确证明收益后才考虑提取为正式策略。

缓存与重组等待可分开做消融实验：
`node tests/integration/weaknet_benchmark/window-bundle.mjs /outside/checkout/receiver350.js`
构建只在测试页使用的 350 ms 接收器（16 帧上限保持不变）。
`cdn_sender.py --modes stream baseline sender350 both350 --receiver350-bundle /outside/checkout/receiver350.js`
分别运行 Stream、200/200 ms、350/200 ms、350/350 ms。
测试 Hub 的 `CDN_FIXED_AGE_MS` 只接受 200 或 350，统一控制视频缓存过期、发送可用期和修复截止时间；
音频保持 120 ms，重传次数和内存上限不变。普通构建始终使用 200 ms。
每轮核对 Hub 输出的实际窗口值、接收器哈希和固定源哈希。
主要指标沿用 200 ms 及时帧率和时间加权画面新鲜度，同时报告完整停顿、零画面和迟到帧，
不能用延长修复窗口后少量成功帧的 P95 代替整段播放体验。

下行单片纠错实验（只影响测试 Hub 和显式替换的浏览器包）：

```sh
node tests/integration/weaknet_benchmark/xor-bundle.mjs /outside/checkout/xor.js
python3 tests/integration/weaknet_benchmark/cdn_sender.py \
  --agent-root /path/to/ai-control-agent --clip-dir /path/to/fixed-source-report \
  --output /path/to/new-results --cases clean iid1 iid5 burst1 both_iid1 \
  --seeds 1103 1129 1151 --modes stream baseline xor12 --xor-bundle /outside/checkout/xor.js
```

每帧按最多 12 片分组；大帧交错分组，每组额外一个 XOR 校验对象。首发数据片不等校验，
过期、缺原片或路径大小不足时不强发校验。接收器只有在同一组恰好缺一片时恢复，按 PTS 和 SHA-256
验证交给解码器的原 AU。校验片和选择性补发都消耗真实拥塞预算。可选 `--one-erasure`
仅用于确定性机制检查：在两臂的同一接收位置删去指定原片，不能用它代替 UDP 网损测评。
比较时必须分开公布已画帧延迟、全观看窗画面新鲜时间、>200 ms 停顿、额外字节及无效轮数。

完整参考帧预算实验使用 `cdn_sender.py --modes stream baseline budget-gate`，接收器保持普通
200 ms / 16 帧版本。`budget-gate` 只编译在测试 Hub：先检查同 AU 的全部分片已在共享缓存中，
按片号交出不可变原片；每观看者根据最近 250 ms 的首发字节 / 时间、乘 0.8 余量，估算能否在
入缓存后 140 ms 内发完整 AU。首次或空闲后 IDR 允许探测；预计发不完或已部分过期则停止
该参考链，等待新 IDR。不改变源帧、源码率、GOP，也不添加副本或校验。
回调没有 ACK 带宽、在途字节或远端缺片信息，这个估计只反映交给 QUIC 的机会；
预留 60 ms 不保证实际端到端 ≤200 ms。完整帧等待可能增加延迟，不能据此声称可靠保护已完成。
候选必须单独使用新目录，与同期普通两臂按场景 / 种子配对。`CDN_BUDGET_PROBE` 记录
接纳 / 拒绝 AU、断链次数和首发字节；上线仍看整段新鲜时间、完整卡顿及单种子退步。

2026-12-16 的四工况、三种子、三臂预算矩阵已完成：41 次尝试、36 个有效组合，
5 次源时序无效单列并补测，12 轮零绘制保留。候选没有弱网场景取得三种子全部同向改善；
burst1 / seed 73 的新鲜时间相对普通 Datagram 下降 17.11 pp，因此未默认启用或部署。
short_queue 虽减少下行字节，两种 Datagram 三轮均无绘制。该结果与其他主机 / 批次不混算，
也不能把有效采样完成表述为全量 E2E 体验通过。完整报告和原始资料保存在仓库外。

若子进程无法写 Cargo 缓存，先单独完成发布器和 Hub 测试构建，再给 `cdn_fixed.py` 或
`cdn_sender.py` 传 `--publisher-bin /path/to/debug/examples/cdn_replay`
和 `--hub-test-bin /path/to/debug/deps/camera_hub-<hash>`。后一项必须是启用
`remote-control` 的测试二进制，不是普通 Hub。两项均为可选，默认构建入口保持原样。
运行器仍每轮启动独立进程、证书和房间，结果记录二进制 SHA-256；源码变化后必须重新构建。
