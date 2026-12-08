# 协作约定

## Git 与同步

- 仓库为 `gengwenguan/camera-hub`，MI6 LinuxDeploy
  `/home/android/work/camera-hub` 是维护者的提交工作区。
- 本地只编辑、构建、验证，不直接 commit/push。用户要求提交时，
  将核对后的源码按文件清单同步到 MI6，在 MI6 提交和推送，再让本地从 origin 拉取。
- 同步和提交前检查两端状态、分支与 HEAD，保留其他人的未提交修改；
  删除文件逐项核对，不复制 `.git`、缓存、设备配置、证书、密钥、录像或原始运行资料。
- 沿用 MI6 维护者身份；缺少仓库身份时只在提交命令环境传入
  `GIT_AUTHOR_*`、`GIT_COMMITTER_*`，不修改全局 Git 配置。
- SSH 复用已有授权；真实设备地址和凭据不写入源码、文档或示例。
- 关联个人项目 ai-control-agent、libmaix 使用相同流程；构建镜像不能替代 Git 提交仓库。

## 构建与资料

- Web 修改在 `web-src/`，按既有流程生成 `web/` 构建输入。
- 保留 Hub 自用证书、ACME/DNSPod 配置与现有设备运行数据；设备私钥不作为源码同步材料。
- 原始日志、截图、录音和验证中间产物放仓库外；公开文档使用脱敏示例。
