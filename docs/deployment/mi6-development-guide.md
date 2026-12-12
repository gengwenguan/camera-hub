# MI6 手机开发连接与软件部署指南

核对日期：2026-10-27。适用场景：在 Mac 上创建和开发新项目，将软件部署到当前 MI6 手机运行。

当前 camera-hub 的主要开发链路是：**Mac 编辑与构建 → ADB 安装 Android APK → Android 前台服务启动 Rust 核心 → 浏览器/API 验证**。SSH 则用于进入手机上的 LinuxDeploy Linux 环境，管理源码、执行 Linux 构建和 Git 操作。

新项目需要长期在手机运行、访问麦克风或其他 Android 硬件时，建议采用 Android App 作为服务宿主。只需要普通 Android 页面时，直接开发 Kotlin App 即可；已有 Rust 服务时，可参考本项目的 APK 内置可执行文件方案。

## 1. 当前实机环境与连接地址

以下信息来自当日 ADB、SSH 和 HTTPS 的只读检查：

| 项目 | 当前值 | 用途 |
| --- | --- | --- |
| 手机 | 小米 6，设备代号 `sagit` | 实机运行与验证 |
| Android | Android 9，API 28 | 确定兼容性与权限行为 |
| MIUI | V11 | 自启动、电池与后台设置 |
| 芯片平台 | `msm8998` | Snapdragon 835 平台 |
| Android ABI | `arm64-v8a`，同时支持部分 32 位 ABI | 当前项目只打包 ARM64 |
| 手机 IPv4 示例 | `192.0.2.18` | 文档地址，使用时替换为实际局域网地址 |
| 手机域名示例 | `phone.example.com` | 使用时替换为本地配置中的 ADB、SSH 和 HTTPS 入口 |
| 网络 ADB 示例 | `phone.example.com:5555` | 安装 APK、Android shell、日志与诊断 |
| SSH 示例 | `android@phone.example.com:22` | 进入 LinuxDeploy；实际连接按本地配置 |
| LinuxDeploy | Ubuntu 20.04 LTS，AArch64/glibc | Linux 工作区和工具环境 |
| 当前 App 包名 | `site.gwghome.camerahub` | Android 应用身份 |
| 已安装版本 | `0.5.20`，`versionCode=26` | 当日设备端查询结果 |
| 手机 Web 本机入口 | `http://127.0.0.1:8080` | 在手机浏览器打开 |
| 电脑访问服务示例 | `https://phone.example.com:8443` | 使用时替换为实际 HTTPS 入口 |

当前连接检查已经确认：

- `adb devices -l` 显示 MI6 为 `device`，可执行 Android shell 查询。
- 使用实际配置运行 `ssh -6 -o BatchMode=yes android@phone.example.com` 可进入 LinuxDeploy。
- `EngineService` 的 `isForeground=true`，其下存在 Rust 主进程和 worker。
- 公网 HTTPS `/health` 返回 `ok=true`、`service=camera-hub`。
- 当前 Debug APK 支持 `run-as` 读取自身私有目录，麦克风权限和 AppOps 已允许。

本次文档核对没有重新构建、安装、重启手机或更改线上配置。下文的安装、USB 初始化、端口转发和新项目示例是操作指南。

## 2. ADB、SSH 与业务访问分别连接什么

```mermaid
flowchart LR
    MAC["Mac 开发机"]
    ADB["Android 系统<br/>ADB :5555"]
    LD["LinuxDeploy<br/>SSH :22"]
    APP["Android App<br/>EngineService"]
    RUST["APK 内置 Rust 服务<br/>Android Bionic ABI"]
    WEB["浏览器 / API<br/>HTTP :8080 · HTTPS :8443"]
    GIT["LinuxDeploy 源码工作区<br/>/home/android/work/camera-hub"]

    MAC -->|"adb install / shell / logcat"| ADB
    ADB --> APP
    APP --> RUST
    MAC -->|"ssh -6"| LD
    LD --> GIT
    MAC -->|"HTTPS"| WEB
    WEB --> RUST
```

| 需要完成的事情 | 使用的连接 |
| --- | --- |
| 安装、更新 APK，查询 Android 版本或应用权限 | ADB |
| 查看 Android App 与 Rust 子进程、导出 App 日志 | ADB |
| 编辑手机 Linux 工作区、运行 Git、执行 Linux 工具 | SSH |
| 使用网页功能、检查业务 API | HTTPS，或 ADB 转发后的本机 HTTP |
| 让软件在手机后台持续运行 | App 的前台服务与 MIUI 后台策略 |

SSH 登录后的 `/home/android` 属于 LinuxDeploy 环境；App 数据属于 Android 的 `/data/user/0/<包名>`。两者的用户、目录和原生库环境不同。SSH 可用不等于 APK 服务已启动，APK 服务正常也不需要 LinuxDeploy 主服务在线。

本项目还保留部分旧证书续期调度，原生 ACME 的最终切换受 DNSPod 权限限制。新项目无需复用这套调度；当前环境的迁移状态见[独立 ACME 部署说明](independent-acme-deployment.md)。

## 3. 从 Mac 连接 MI6

### 3.1 复用当前网络 ADB

在 Mac 终端执行：

```sh
export ANDROID_HOME="$HOME/Library/Android/sdk"
export PATH="$ANDROID_HOME/platform-tools:$PATH"
export ADB_SERIAL="phone.example.com:5555"

adb connect "$ADB_SERIAL"
adb devices -l
adb -s "$ADB_SERIAL" shell getprop ro.product.model
adb -s "$ADB_SERIAL" shell getprop ro.build.version.release
adb -s "$ADB_SERIAL" shell getprop ro.build.version.sdk
```

成功时设备列表中的状态为 `device`。后续命令始终带 `-s "$ADB_SERIAL"`，避免误选模拟器或其他手机。

如果处于同一局域网，可以使用当日实测的局域网地址：

```sh
adb connect 192.168.1.18:5555
export ADB_SERIAL="192.168.1.18:5555"
adb -s "$ADB_SERIAL" shell getprop ro.product.model
```

局域网地址应以手机当前 Wi-Fi 信息或 `ip -4 addr show wlan0` 为准。更换路由器或 DHCP 租约后，旧地址可能失效。

### 3.2 网络 ADB 不可用时，通过 USB 初始化

当前手机是 Android 9，使用传统 USB 授权后切换 TCP ADB 的方式。Android 11+ 的“无线调试配对码”流程不适用于这台手机。

1. 用可传输数据的 USB 线连接 Mac 与手机。
2. 手机启用开发者选项和 USB 调试；连接时在手机上确认此电脑的调试授权。
3. 运行 `adb devices -l`，找到 USB 设备序列号，写入 `USB_SERIAL`。
4. 确认手机与电脑网络可达，再切换到 TCP 端口。

下面使用 Bash 的 `read -r` 输入真实 USB 序列号：

```bash
read -r -p 'USB 设备序列号: ' USB_SERIAL
adb -s "$USB_SERIAL" shell getprop ro.product.model
adb -s "$USB_SERIAL" tcpip 5555
adb connect 192.168.1.18:5555
adb -s 192.168.1.18:5555 shell getprop ro.product.model
```

完成网络连接后再拔 USB。`adb tcpip` 会切换调试连接模式；是否能在重启后保留取决于手机现有配置，不应假定永久有效。调试端口只在已有可信网络或隧道中使用，不为新项目新增公网路由器端口映射。

### 3.3 SSH 进入 LinuxDeploy

当前无交互连接已通过验证：

```sh
ssh -6 -o BatchMode=yes -o ConnectTimeout=8 \
  android@phone.example.com 'id'
```

进入交互式终端：

```sh
ssh -6 android@phone.example.com
```

在同一局域网也可尝试：

```sh
ssh android@192.168.1.18
```

当前 Mac 已具备可用的 SSH 认证；换一台开发机时，需要配置自己的 SSH 公钥或使用现有账户登录凭据。密码、私钥和 Android ADB 授权密钥不写入源码仓库，也不从文档复制。

### 3.4 SSH 可用、直接 ADB 不可用时

可以在一个独立终端建立 SSH 转发：

```sh
ssh -6 -N -o ExitOnForwardFailure=yes \
  -L 15555:127.0.0.1:5555 android@phone.example.com
```

另一个终端连接：

```sh
adb connect 127.0.0.1:15555
export ADB_SERIAL="127.0.0.1:15555"
adb -s "$ADB_SERIAL" shell getprop ro.product.model
```

此方法要求手机 adbd 已监听 5555，且 LinuxDeploy 能访问该监听；它不会代替首次 USB 调试授权。当前实测的连接是直接网络 ADB，这条隧道作为备用操作方法。

## 4. 当前项目的电脑构建环境

当前 Mac 工作区：

```text
/Users/bytedance/work/camera-hub
```

| 工具或配置 | 当前项目要求 |
| --- | --- |
| JDK | 17 |
| Android SDK | `$HOME/Library/Android/sdk` |
| SDK Platform | `android-35` |
| Build Tools | `35.0.0` |
| NDK | `28.2.13676358`，r28c |
| Gradle Wrapper | `8.11.1` |
| Android Gradle Plugin | `8.9.2` |
| Kotlin | `2.1.20` |
| Rust | 原生构建脚本固定使用 `1.95.0`（APK 0.5.34 起含 draft-22 远控入口） |
| Rust Android target | `aarch64-linux-android` |
| Python | 原生构建脚本要求 3.12+ |
| 原生构建工具 | CMake、Ninja、make、pkg-config、curl |
| Web 构建工具 | Node.js、npm；修改 Web 源码时使用 |

当日这些关键本机工具和 SDK/NDK 路径均存在。`sdkmanager` 未在默认 PATH 中，可通过 `$ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager` 调用。

新开发机按缺失项安装即可：

```sh
brew install openjdk@17 cmake ninja pkg-config python rustup
export JAVA_HOME="/opt/homebrew/opt/openjdk@17/libexec/openjdk.jdk/Contents/Home"
export ANDROID_HOME="$HOME/Library/Android/sdk"
export PATH="$ANDROID_HOME/platform-tools:$ANDROID_HOME/cmdline-tools/latest/bin:$PATH"

sdkmanager "platform-tools" "platforms;android-35" \
  "build-tools;35.0.0" "ndk;28.2.13676358"
sdkmanager --licenses

rustup toolchain install 1.95.0
rustup target add aarch64-linux-android --toolchain 1.95.0
```

以上以 Apple Silicon Mac 和已安装 Android SDK Command-line Tools 为前提；Intel Mac 的 Homebrew/JDK 路径需使用实际安装位置。首次构建还需要访问 Gradle、Android Maven 仓库、Cargo 和原生依赖下载源。

### 4.1 Android API 与 ABI 的区别

本项目 `compileSdk=35`、`targetSdk=35`、`minSdk=27`，仍可在 Android 9/API 28 上安装。`compileSdk` 是编译所用 API，`minSdk` 才是最低安装系统版本。

原生构建脚本使用 `aarch64-linux-android26-clang`，但内置 ONNX Runtime 要求 API 27，所以 APK 最低版本仍设为 27。复用完整推理依赖时，应保留这个限制。

以下产物不能混用：

| 运行位置 | 原生目标 | C 运行库 |
| --- | --- | --- |
| Mac Apple Silicon | `aarch64-apple-darwin` | Darwin |
| MI6 LinuxDeploy Ubuntu | `aarch64-unknown-linux-gnu` | glibc |
| MI6 Android APK / Termux | `aarch64-linux-android` | Bionic |

“都是 ARM64”不代表可直接执行。新 APK 内的 Rust、FFmpeg 和动态库都必须匹配 Android ABI。

## 5. 当前 camera-hub 的构建与 APK 安装流程

### 5.1 构建

如果修改了 Web，先生成 Rust 嵌入的网页产物：

```sh
cd /Users/bytedance/work/camera-hub/web-src
npm ci
npm run build
```

只修改 Kotlin 或 Rust 时，不需要单独重建未变化的 Web。

执行 Android 构建与已有检查：

```sh
cd /Users/bytedance/work/camera-hub/android
export JAVA_HOME="/opt/homebrew/opt/openjdk@17/libexec/openjdk.jdk/Contents/Home"
export ANDROID_HOME="$HOME/Library/Android/sdk"

./gradlew :app:testDebugUnitTest :app:lintDebug :app:assembleDebug
```

`preBuild` 会调用 `android/build-native.py`，完成 Rust Android 交叉编译与原生资源准备，随后由 Gradle 打包 APK。无需另行执行旧 LinuxDeploy 部署脚本。

构建输出：

```text
android/app/build/outputs/apk/debug/app-debug.apk
```

较大的原生下载与编译缓存放在：

```text
~/.cache/camera-hub-android/
```

### 5.2 检查 APK 身份、版本和签名

```sh
cd /Users/bytedance/work/camera-hub
export APK_FILE="$PWD/android/app/build/outputs/apk/debug/app-debug.apk"
export ANDROID_HOME="$HOME/Library/Android/sdk"

"$ANDROID_HOME/build-tools/35.0.0/aapt" dump badging "$APK_FILE"
"$ANDROID_HOME/build-tools/35.0.0/apksigner" verify --print-certs "$APK_FILE"
shasum -a 256 "$APK_FILE"
```

核对包名、版本、ARM64 ABI 和签名。更新已有应用时保持同一签名密钥，并正常递增 `versionCode`。当前安装的是 Debug APK；正式发布项目应配置并持久保存自己的发布签名密钥。

### 5.3 覆盖安装

```sh
export ADB_SERIAL="phone.example.com:5555"
adb -s "$ADB_SERIAL" install -r "$APK_FILE"
adb -s "$ADB_SERIAL" shell dumpsys package site.gwghome.camerahub
```

安装命令应返回 `Success`。`-r` 更新应用并保留数据。签名不一致时不能直接覆盖；应找到同一签名的构建产物，避免通过卸载丢失配置、模型和录像。

需要打开首页时：

```sh
adb -s "$ADB_SERIAL" shell am start \
  -n site.gwghome.camerahub/.MainActivity
```

首次安装在 App 中设置登录密码、启动本机服务并完成权限授权。已运行服务的覆盖更新由恢复逻辑尝试拉起，但必须再次验证健康状态和所需硬件。

`am start -W` 在 MIUI 上可能长时间等待。Activity 启动等待结果不能代替服务/API 验证。

### 5.4 检查实际安装的 APK

如需核对电脑 APK 与设备上的 `base.apk`，下面的 Bash 流程将设备 APK 临时拉到仓库外：

```bash
DEVICE_APK_PATH="$(adb -s "$ADB_SERIAL" shell pm path \
  site.gwghome.camerahub | tr -d '\r' | sed -n 's/^package://p')"
test -n "$DEVICE_APK_PATH"
VERIFY_DIR="$(mktemp -d /tmp/mi6-apk-verify.XXXXXX)"
adb -s "$ADB_SERIAL" pull "$DEVICE_APK_PATH" "$VERIFY_DIR/base.apk"
shasum -a 256 "$APK_FILE" "$VERIFY_DIR/base.apk"
rm "$VERIFY_DIR/base.apk"
rmdir "$VERIFY_DIR"
```

该流程适用于本项目的单 APK 安装。两个 SHA-256 应一致；采用 split APK 的新项目需要分别检查各安装包。

## 6. 验证服务与读取日志

### 6.1 不依赖手机公网地址的本机调试

把电脑 `18080` 转发到手机 `8080`：

```sh
adb -s "$ADB_SERIAL" forward tcp:18080 tcp:8080
curl --connect-timeout 3 --max-time 10 -fsS \
  http://127.0.0.1:18080/health
```

电脑浏览器也可打开：

```text
http://127.0.0.1:18080
```

这里的 `127.0.0.1` 指电脑，ADB 将请求送到手机。手机浏览器中的 `127.0.0.1:8080` 则直接指手机。

调试结束后：

```sh
adb -s "$ADB_SERIAL" forward --remove tcp:18080
```

ADB HTTP 转发适合网页和 API 调试；它不转发 WebRTC/QUIC 等 UDP 媒体连接。此类功能需要手机与电脑之间实际可达的网络路径。

### 6.2 当前公网 HTTPS 检查

```sh
curl --connect-timeout 8 --max-time 15 -fsS \
  https://phone.example.com:8443/health
```

应返回 JSON，包含 `ok=true`、`service=camera-hub` 和非负 `uptime_seconds`。健康接口不需要登录；业务管理接口使用登录会话。

本机浏览器、ADB 转发和公网域名使用不同 Origin，登录 Cookie 不会自动共享。当前 App 已使用系统浏览器，首次使用需要设置密码并登录，不能沿用历史 WebView 自动登录假设。

### 6.3 服务、进程和日志

```sh
adb -s "$ADB_SERIAL" shell dumpsys activity services \
  site.gwghome.camerahub
adb -s "$ADB_SERIAL" shell ps -A -o PID,PPID,NAME
adb -s "$ADB_SERIAL" shell run-as site.gwghome.camerahub \
  tail -n 200 files/engine/logs/engine.log
adb -s "$ADB_SERIAL" logcat -d -t 300
```

Rust 日志由 `ProcessBuilder` 重定向到 App 私有日志，不能只依赖 `logcat`。导出日志到电脑：

```sh
adb -s "$ADB_SERIAL" exec-out run-as site.gwghome.camerahub \
  cat files/engine/logs/engine.log > /tmp/mi6-engine.log
```

`run-as` 适用于当前可调试 APK，普通 Release APK 通常不允许。新项目发布版应提供自己的日志查看或导出入口。

### 6.4 麦克风与业务功能验证

```sh
adb -s "$ADB_SERIAL" shell dumpsys package site.gwghome.camerahub
adb -s "$ADB_SERIAL" shell appops get \
  site.gwghome.camerahub RECORD_AUDIO
```

有录音权限不等于录音链路正常。camera-hub 更新后还需在 Web 语音页面确认状态恢复到 `listening`；若为 `audio-error`，使用 App 的“授权 / 恢复语音”并重新检查。

当前项目的只读业务检查入口：

```bash
cd /Users/bytedance/work/camera-hub
python3 -m venv /tmp/camera-hub-health
/tmp/camera-hub-health/bin/python -m pip install websocket-client
read -rs -p 'Web 登录密码: ' CAMERA_HUB_TEST_PASSWORD
export CAMERA_HUB_TEST_PASSWORD
/tmp/camera-hub-health/bin/python tests/integration/deployment_health.py \
  --base-url https://phone.example.com:8443 --device camera-01
unset CAMERA_HUB_TEST_PASSWORD
```

脚本检查组件、媒体增长、录像和已启用功能，详情见[集成测试说明](../../tests/integration/README.md)。它不代替真实麦克风识别、红外接收或浏览器解码验收。

`tests/integration/android_app.py` 会清除应用数据，仅用于独立模拟器，不在正式 MI6 上执行。

## 7. 软件怎样在 Android App 中运行

本项目的 App 是 Rust 服务宿主，主要职责为：

- `EngineService`：前台通知、Rust 进程启动、健康检查、异常恢复和停止。
- `EngineConfig`：私有目录、端口、环境变量与启动命令。
- `HardwareBridge`：Android 麦克风、红外、TTS 与网络能力。
- `EngineRestoreReceiver`：开机和 APK 替换后的恢复入口。
- `MainActivity` / `EngineActivity`：服务、密码、权限和浏览器入口。

核心流程：

```text
用户启动服务
  → Android EngineService 成为前台服务
  → 准备私有目录和硬件桥接
  → ProcessBuilder 执行 APK 内置 ARM64 Rust 程序
  → Rust 监听 HTTP/HTTPS，按需启动 worker
  → EngineService 检查 /health，处理停止或故障恢复
```

Rust 和 FFmpeg 以 `libcamera_hub_exec.so`、`libffmpeg_exec.so` 命名后纳入 APK 的 native libraries。这里的文件实际是 ELF 可执行程序，`.so` 名称用于 APK 打包；它们通过 `ProcessBuilder` 启动，不是通过 JNI 加载。

当前 Gradle 配置使用：

```kotlin
jniLibs.useLegacyPackaging = true
jniLibs.keepDebugSymbols += setOf(
    "**/libcamera_hub_exec.so",
    "**/libffmpeg_exec.so",
)
```

Android 安装器将其放入 `applicationInfo.nativeLibraryDir`。从该目录执行原生程序，避免依赖从 App 可写目录执行文件的旧方案。新项目复用时需保留打包方式，并验证最终 APK 中的可执行文件没有被当作普通共享库错误处理。

### 7.1 数据和运行资源

当前 App 目录：

```text
/data/user/0/site.gwghome.camerahub/
├── files/
│   └── engine/
│       ├── camera-hub-data/       # 录像、图片、语音数据
│       ├── camera-hub-state/      # 业务配置、会话和证书状态
│       ├── models/                # 推理模型
│       ├── logs/engine.log        # Rust 服务日志
│       ├── tmp/
│       └── hardware.sock         # Android 硬件桥接
└── shared_prefs/                 # App 端口、密码与恢复策略等
```

应通过 `Context.filesDir` 获取目录，不硬编码随机变化的 `/data/app/...` 安装路径。卸载或清除 App 数据会删除私有配置和资源；覆盖安装通常保留。

### 7.2 长期后台运行

在 MIUI 中完成：

1. 允许新 App 自启动和后台活动。
2. 电池策略设为“无限制”或相应不限制选项。
3. 允许应用通知；需要录音时允许麦克风。
4. 在 App 中启用所需的开机恢复策略。
5. 验证锁屏、关闭界面和 APK 更新后的服务状态。

当前 App 关闭页面或浏览器后，前台服务继续运行；手动停止会取消运行意图。系统强行停止 App 后不能依靠应用自行恢复。

当前恢复策略按 2、4、8、16、30 秒重试，最多连续 5 次，稳定 5 分钟后重置。Android 9/10 已授权时可在本项目恢复流程中重新启用录音；较新 Android 的后台麦克风条件不同，需按系统版本处理。

新项目只声明实际使用的前台服务类型和权限，不要为普通页面或网络请求复制全部麦克风、红外和推理配置。

## 8. 新项目的推荐落地步骤

### 8.1 创建独立项目与应用身份

示例新项目名称采用 `mi6-demo`；这些名称和端口是新项目建议值，尚未部署到当前手机。

| 配置项 | camera-hub 当前值 | 新项目示例值 |
| --- | --- | --- |
| Mac 源码目录 | `/Users/bytedance/work/camera-hub` | `/Users/bytedance/work/mi6-demo` |
| LinuxDeploy 工作区（如需要） | `/home/android/work/camera-hub` | `/home/android/work/mi6-demo` |
| applicationId / namespace | `site.gwghome.camerahub` | `site.gwghome.mi6demo` |
| HTTP | `8080` | `9080` |
| HTTPS / QUIC（如需要） | `8443` | `9443` |
| TTS 内部端口（如需要） | `49081` | `59081` |
| IR 内部端口（如需要） | `49182` | `59182` |
| Rust 可执行文件名 | `libcamera_hub_exec.so` | `libmi6_demo_exec.so` |
| App 私有运行目录 | `files/engine/` | 新 App 自己的 `files/engine/` |
| 自定义 Intent action 前缀 | `site.gwghome.camerahub` | `site.gwghome.mi6demo` |

不同包名自动拥有不同的 Android UID 和私有数据目录。HTTP/TCP 和 QUIC/UDP 监听端口也要分别确认可用；此处端口是避开 camera-hub 的候选值。

创建 Android Studio 工程时，选择 Kotlin，最低 Android API 不高于手机的 28。若复用本项目整套原生推理库，采用 `minSdk=27`、`arm64-v8a`。

首个版本先实现：独立安装 → 首页 → 必要权限 → 服务启停 → `/health` → 日志。只有需要时再加入 Rust、模型、FFmpeg、红外或公网证书。

### 8.2 已有 Rust 服务时的原生构建模板

以下示例假定新仓库已提供 `mi6-demo` Rust binary 和 `Cargo.lock`，Android 工程将 `app/build/generated/native` 注册为 `jniLibs` 输入：

```sh
cd /Users/bytedance/work/mi6-demo
export ANDROID_HOME="$HOME/Library/Android/sdk"
export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/28.2.13676358"
export MI6_NDK_TOOLS="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/darwin-x86_64/bin"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$MI6_NDK_TOOLS/aarch64-linux-android26-clang"
export CC_aarch64_linux_android="$CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER"
export AR_aarch64_linux_android="$MI6_NDK_TOOLS/llvm-ar"
export CARGO_TARGET_DIR="$HOME/.cache/mi6-demo-android/cargo"

cargo +1.94.1 build --locked --release \
  --target aarch64-linux-android --bin mi6-demo

mkdir -p android/app/build/generated/native/arm64-v8a
cp "$CARGO_TARGET_DIR/aarch64-linux-android/release/mi6-demo" \
  android/app/build/generated/native/arm64-v8a/libmi6_demo_exec.so
```

在新 App 的 Gradle 配置中，注册生成目录并采用与上文一致的打包方式：

```kotlin
sourceSets["main"].jniLibs.srcDir(
    layout.buildDirectory.dir("generated/native")
)
packaging {
    jniLibs.useLegacyPackaging = true
    jniLibs.keepDebugSymbols += "**/libmi6_demo_exec.so"
}
```

正式工程把构建与复制封装为自己的 native build task，并由 `preBuild` 依赖，参考 camera-hub 的 `buildNative`。若 Rust 使用 C/C++ 或其他原生库，需要一并交叉编译和打包 Android 版本；上述模板只覆盖 Rust binary。

App 从自身 `nativeLibraryDir` 启动 `libmi6_demo_exec.so`，以自己的私有目录作为工作目录，明确设置端口和日志。不要继续读取 camera-hub 的环境变量、密码、证书、配置或模型目录。

### 8.3 安装新 App 与本机验证

新 Android 工程完成后：

```sh
cd /Users/bytedance/work/mi6-demo/android
export JAVA_HOME="/opt/homebrew/opt/openjdk@17/libexec/openjdk.jdk/Contents/Home"
export ANDROID_HOME="$HOME/Library/Android/sdk"
./gradlew :app:testDebugUnitTest :app:lintDebug :app:assembleDebug

export ADB_SERIAL="phone.example.com:5555"
export NEW_APP_PACKAGE="site.gwghome.mi6demo"
adb -s "$ADB_SERIAL" install -r app/build/outputs/apk/debug/app-debug.apk
adb -s "$ADB_SERIAL" shell am start \
  -n "$NEW_APP_PACKAGE/.MainActivity"
```

在新 App 中启动服务后，验证假定由新项目实现的 `9080/health`：

```sh
adb -s "$ADB_SERIAL" forward tcp:19080 tcp:9080
curl --connect-timeout 3 --max-time 10 -fsS \
  http://127.0.0.1:19080/health
adb -s "$ADB_SERIAL" shell dumpsys activity services \
  "$NEW_APP_PACKAGE"
adb -s "$ADB_SERIAL" forward --remove tcp:19080
```

纯 Android 页面 App 不需要 HTTP 服务和上述端口转发；直接验收页面与功能即可。需要 Web 服务时，再明确选择只监听 loopback，还是允许局域网访问。

手机的麦克风、扬声器和红外是共享物理资源。新项目在同一台 MI6 上测试这些硬件时，需要安排使用时段，避免两个 App 同时持续采集或控制同一设备。

## 9. Git 和 LinuxDeploy 工作区

### 9.1 当前项目的既定规则

camera-hub 的权威提交工作区是：

```text
MI6 LinuxDeploy: /home/android/work/camera-hub
```

既定流程为：

1. Mac 编辑、构建和验证。
2. 核对两端 Git 基准与未提交变更。
3. 按确认过的文件清单传输源码到 MI6。
4. MI6 执行最终核对、`git commit` 和 `git push`。
5. Mac 从远端同步提交状态。

源码同步不包含 `.git`、构建缓存、密钥、模型和设备数据。新项目可自行选择 Git 提交中心；如果延续当前协作方式，使用独立 `/home/android/work/mi6-demo`，不要把两个项目放进同一个仓库。

本地变更已与 MI6 的新提交内容一致、且无其他本地修改时，可使用 `git pull --ff-only` 同步。仍有本地编辑时应先核对差异并处理，避免盲目覆盖。

### 9.2 旧脚本的实际行为

`scripts/dev/mi6-deploy.sh` 是 **LinuxDeploy Linux 服务** 的开发部署工具：

| 子命令 | 行为 |
| --- | --- |
| `sync` | MI6 工作区必须干净，然后在 MI6 执行 `git pull --ff-only` |
| `build` | 上述同步后，在 MI6 构建 Linux release binary |
| `push` | 同步、Linux 构建、运行旧 Linux 安装器并重启 Linux 服务 |
| `status` / `log` | 检查旧 Linux 服务端口、环境文件和日志 |

这里的 `push` 是部署动作名称，不是 Git push，也不是 APK 安装。`sync` 不会把 Mac 未提交文件同步到 MI6。

当前 APK 开发不使用该脚本安装软件。`deploy/mi6/install.sh` 会处理旧 Linux 服务、标准端口和自启动配置，不作为新 Android App 的安装入口。

如果新项目只需在 LinuxDeploy 中运行 Linux 程序，可以通过 SSH 构建 `aarch64-unknown-linux-gnu` 产物并使用独立数据目录和端口。需要 Android 权限、系统麦克风或普通 APK 分发时，优先使用 App 方案。

## 10. 常见问题定位

| 现象 | 首先检查 |
| --- | --- |
| `adb devices` 没有 MI6 | 手机网络、当前 IP、TCP ADB 是否启用；用 USB 授权恢复 |
| ADB 显示 `unauthorized` | 在手机确认调试授权；不能通过 SSH 隧道绕过授权 |
| ADB 显示 `offline` | 对目标执行 `adb disconnect` 后重新 `adb connect`，再确认设备状态 |
| SSH 超时但 ADB 正常 | LinuxDeploy 的 SSH 是否启动；IPv6 网络与域名解析；尝试局域网地址 |
| APK 提示版本不兼容 | `minSdk` 是否超过 28、是否包含 `arm64-v8a` |
| `INSTALL_FAILED_UPDATE_INCOMPATIBLE` | 已安装 APK 与新 APK 的签名不同 |
| `INSTALL_FAILED_VERSION_DOWNGRADE` | `versionCode` 低于当前安装版本 |
| Rust 无法启动、缺少动态库 | Android Bionic ABI、NDK 构建、APK 原生库内容与 `LD_LIBRARY_PATH` |
| HTTP 连接被拒绝 | App 服务是否启动、监听端口、新项目与旧服务是否冲突 |
| 电脑打不开 `127.0.0.1:9080` | 地址指向电脑；应访问手机地址或使用 ADB forward |
| 页面可以打开但媒体不通 | ADB HTTP 转发不提供 UDP；检查实际媒体网络、ICE/QUIC 与证书 |
| 前台服务在线但语音报错 | 麦克风权限、AppOps、语音状态、硬件路由；使用 App 恢复入口 |
| 关闭界面后服务消失 | MIUI 自启动、电池策略、前台通知及应用恢复策略 |
| `run-as` 报不可调试 | 安装的是 Release APK；使用应用自身日志导出入口 |

不要因为 SSH 失效就判断 APK 已停止，也不要因为 `/health` 正常就认定麦克风、录像或新功能全部正常。

## 11. 可复制给新项目 AI 助手的环境说明

下面的文字可直接作为新项目的开发上下文：

```text
目标是在现有小米 6 手机上运行一个独立的新 Android App。

开发机是 macOS，Android SDK 位于 $HOME/Library/Android/sdk。
参考工程位于 /Users/bytedance/work/camera-hub。
MI6 是 Android 9 / API 28 / MIUI V11，设备代号 sagit。
Android 原生目标使用 aarch64-linux-android，APK ABI 使用 arm64-v8a。
不能把 LinuxDeploy/glibc 或 macOS 的 ARM64 二进制直接装进 APK。

优先使用本地配置中的 ADB，文档示例为 phone.example.com:5555。
先执行 adb devices -l 和设备型号查询确认连接。
所有设备命令显式使用 adb -s，避免操作模拟器或其他手机。
同一局域网内的 IPv4 从本地配置获取，文档地址 192.0.2.18 不能用于实际连接。

SSH 入口使用本地配置，文档示例为 android@phone.example.com:22；按实际网络选择 IPv4/IPv6。
SSH 进入 Ubuntu 20.04 LinuxDeploy，主要用于 Linux 工具和源码/Git。
Android APK 服务不依赖 LinuxDeploy 主服务运行。

现有 App 的包名为 site.gwghome.camerahub，HTTP 8080、
HTTPS/QUIC 8443，内部 TTS 49081、IR 49182。
新 App 使用独立包名、端口、数据目录、自定义 action 和日志。
可采用 site.gwghome.mi6demo、HTTP 9080；端口启用前确认可用。
不要覆盖、卸载、清除现有 camera-hub 的数据或调整其旧服务。

需要复用 Rust 服务宿主时，阅读参考工程的：
android/README.md
android/build-native.py
android/app/build.gradle.kts
android/app/src/main/AndroidManifest.xml
android/app/src/main/java/site/gwghome/camerahub/EngineService.kt
android/app/src/main/java/site/gwghome/camerahub/EngineConfig.kt
android/app/src/main/java/site/gwghome/camerahub/HardwareBridge.kt

参考工程使用 JDK 17、SDK 35、NDK 28.2.13676358、
Rust 1.95.0、Python 3.12+，完整原生库要求 minSdk 27。
App 通过前台服务启动 nativeLibraryDir 中的 Rust ELF 可执行程序，
程序命名为 lib<name>_exec.so 以纳入 APK 打包。
业务数据放在新 App 自己的 Context.filesDir 内。
只复制实际需要的能力；纯 Kotlin App 不需要引入 Rust 或推理依赖。

部署采用电脑构建 APK → adb install -r → 打开新 App并启动服务
→ 检查安装版本、签名、前台服务、日志和实际业务。
需要 Web 调试时使用 adb forward，将电脑临时端口转发到手机服务端口。
需要长期后台运行时配置 MIUI 自启动、电池无限制和必要权限。

camera-hub 的 scripts/dev/mi6-deploy.sh 是旧 Linux 服务部署工具，
不用于新 APK 安装；其 sync 也不会上传电脑未提交源码。
新项目开始时明确自身 Git 提交中心。若沿用现有项目方式，
Mac 编辑构建，独立 MI6 LinuxDeploy 工作区提交与推送。
密码、私钥、证书、手机配置和模型缓存不入 Git。
```

## 12. 依据与相关文件

当日实机证据由 `adb devices`、`getprop`、`dumpsys package`、`dumpsys activity services`、`run-as`、`appops`、SSH `id`/`os-release` 和 HTTPS `/health` 获取。源码基准为 `6b9e818de746884769f75b20febf2679ce4960f6`。

| 文件 | 可核对的内容 |
| --- | --- |
| [Android 使用与构建](../../android/README.md) | App 独立运行、端口、后台策略、构建与当前浏览器入口 |
| [Android Gradle 配置](../../android/app/build.gradle.kts) | 包名、版本、API、ABI、原生打包和 `buildNative` |
| [原生构建脚本](../../android/build-native.py) | Rust/NDK 版本、交叉编译、依赖、缓存与生成目录 |
| [Android Manifest](../../android/app/src/main/AndroidManifest.xml) | 权限、前台服务类型、Activity 与恢复 receiver |
| [EngineConfig](../../android/app/src/main/java/site/gwghome/camerahub/EngineConfig.kt) | 私有目录、端口、nativeLibraryDir 和环境变量 |
| [EngineService](../../android/app/src/main/java/site/gwghome/camerahub/EngineService.kt) | 进程监督、前台服务与录音恢复 |
| [恢复 receiver](../../android/app/src/main/java/site/gwghome/camerahub/EngineRestoreReceiver.kt) | 开机和 APK 替换恢复 |
| [工程与 Git 规则](../README.md) | MI6 权威工作区、源码与缓存边界 |
| [旧 MI6 开发脚本](../../scripts/dev/mi6-deploy.sh) | SSH 参数、远端 Git 同步、Linux 构建与安装 |
| [旧 LinuxDeploy 适配器](../../deploy/mi6/README.md) | 旧服务目录、80/443 和自启动行为 |
| [集成测试](../../tests/integration/README.md) | 真机只读验证与模拟器测试范围 |
| [语音和媒体排查记录](../diagnostics/2026-10-20-voice-and-media.md) | Android 9 的更新恢复与音频链路经验 |

Android 官方参考：[ADB](https://developer.android.com/tools/adb)、[前台服务](https://developer.android.com/develop/background-work/services/fgs)、[应用签名](https://developer.android.com/studio/publish/app-signing)。这些链接供后续查询平台规则；本文的当前项目结论以实机检查和仓库源码为依据。
