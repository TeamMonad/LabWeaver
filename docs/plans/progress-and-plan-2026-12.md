# LabWeaver 交付进度与工作计划（2026-12-06）

本文件是主代理维护的进度与计划快照，供仓库内查看；规格仍以 `docs/plans/labweaver-platform-delivery-plan.md`
（M7–M12、V0/V1 场景表）和 `docs/plans/labweaver-v3-plan.md` 为准。完成报告写在提交说明里，不另写交接文档。

## 分支

| 分支 | 内容 | 状态 |
|---|---|---|
| `refactor/labweaver-v3` | 集成分支：V0（M7）全部修复 + M8 平台基础 + 镜像源配置 | 已合并 `m8-int`、`mirror-permanent` |
| `m8-int` | V1 集成分支，M8 开发主线（dev 当前运行其 HEAD `d5136f2a9`） | 已合入集成分支 |
| `mirror-permanent` | 站点键驱动的节点 registry mirror 与 Harbor proxy-cache（默认关闭） | 已合入集成分支，未在集群启用 |

`maint`、`handler-rename`、`m8-*`、`m8b-*`…`m8f-*`、`m8g-testfix` 的提交都已并入 `m8-int`。

## 已完成

### V0（M7）— 已上线 prod
- 三个 stage 运行同一组镜像 digest（sourceCommit `4e0877d8`，dev→test→prod 提升）。
- 节点/GPU 管理权在 prod；runsc handler 改名 `labweaver-task`，旧 RuntimeClass 已删除。
- dev 8 轮、test 2 轮验收：六 suite、CLI verifier、S1–S7、V0-1..V0-15、浏览器全量走查、GPU 场景；
  prod smoke 两次通过（含 handler 改名后）。
- V0 已知限制（未在 V0 修复）：V0-13 pi+Strata 工具调用不稳定（test 5 次中 1 次）；
  沙箱启动后首条白名单出网请求可能超时；已准入任务在项目配额被占满后等待且无原因显示；
  命令完成后约 60 s 仍显示「排队中」；用量按项目分组显示 UUID；prod 无 Credits 发放页面。

### M8 平台基础 — dev 已部署 `d5136f2a9`，第 4 轮验收中
- 账号（单建/CSV 导入、首次登录只改密码、无邮箱账号）、组织与组织管理员、政策版本与同意、
  通知与公告、审计、SSH key、个人访问令牌（PAT）、站点设置、反馈、用户手册分章 `/help/:chapter`。
- 禁用语义：网关对已禁用账号的所有 `/api/v1/*`（含 session/CSRF）持续返回 401 `account_disabled`；
  已打开的终端/VNC/隧道以 4401 `account_disabled` 关闭；停用未完成时启用返回 409 `account_disabling`；
  被禁用账号的 PAT 永久失效（文档已说明）。
- 契约修复：V0 形态的 project receipt 在当前 Project 形态下重放；具体 409 诊断码
  （`username_taken`、`ssh_key_duplicate`、`org_rule_duplicate`、`organization_not_empty`）。
- dev contracts suite 146/146 通过（2026-12-05）。

## dev 第 4 轮验收（digest `d5136f2a9`）— 未全绿

| 项 | 结果 | 待修 |
|---|---|---|
| contracts / sandbox / vm / gpu / network suite | 146/0、168/0、2/0、1/0、2/0 通过 | — |
| web suite | 481 通过，1 个文件无法收集：`tests/m8.spec.ts` 读 `/workspace/docs/usage/student.md` EACCES | `web-test-runner` 镜像里 `docs/usage` 文件权限（源文件 0600） |
| CLI verifier | VM `lw vm ssh` 失败：`tunnel_upstream_unavailable`（1011）；Hubble 记录 `virt-api` → VM TCP 22 被 `POLICY_DENIED`，launcher IP 被归为 `reserved:world` | VM SSH 网络路径（保留只允许 `virt-api` → 22 的规则） |
| 场景 | 终端 4401 `account_disabled` 两次通过；禁用期间 504 次请求全部 `account_disabled`；`account_disabling`、旧 PAT 失效、offboarding 拆上游 4401、公告跨会话撤回、V1-6/7/8 均通过；VNC 首次关闭为 `1005` 空 reason，重复通过 | VNC 偶发 `1005`（疑似门户在网关 close frame 之前先处置了 socket） |
| 浏览器 | 11 通过 3 失败：已打开的 profile 页在 reload 时跳 Keycloak 登录；终端/VNC 面板被外壳整体替换，面板内没有「账号已停用」提示和手册链接 | `AppShell`/面板生命周期；跨标签页禁用诊断 |

## 集群上的临时/手工状态（未进部署配置）

这些是为了绕过 2026-12-04 起的上游故障做的临时设置，故障恢复后应逐项撤回：

1. `deploy/versions.lock.yml`：`ubuntu-24.04-docker` 的 Docker apt 仓库指向清华镜像；新增
   `ubuntu_apt_mirror`（清华 Ubuntu）作为该镜像的临时 apt 源。`snapshot.ubuntu.com` 2026-12-05 起对所有节点返回 5xx，
   没有镜像提供 pin 的时间戳快照；archive key 校验与全部 Docker pin 未变。`ubuntu-24.04` 基础镜像的 snapshot pin 未动。
2. BuildKit builder `lw-v3-dev-1795396025547220123`：直连出网（无代理）+ 四个本地只读镜像源
   `127.0.0.1:5006`（mcr）、`5007`（gcr.io）、`5008`（docker.io）、`5009`（CUDA）；`5008`/`5009` 是 transient systemd 单元，
   重启后不会自动恢复。`registry-1.docker.io` 与 `gcr.io` 从所有节点直连超时。
3. `.158`：gVisor 以 CPU-only 运行（`nvproxy` 关闭，备份在 `/root/runsc-nvproxy-backup-20261205/`），
   因为 runsc release-20260914.0 不认驱动 580.196.07；回退命令
   `python3 /var/tmp/lw-v3-node-config.py runtime --gpu-node` + 守护式重启 containerd。
   `.158` 上 gVisor 内的 CUDA 在回退前不可用（原生 GPU 容器不受影响）。
4. Kueue 控制器替换 Pod 处于 ImagePullBackOff（`registry.k8s.io` 重定向到不可达的 `asia-east1-docker.pkg.dev`），
   旧 Pod 仍提供一个 Ready webhook 端点；Kueue Deployment 已恢复 `imagePullPolicy: Always`、去掉了临时 nodeSelector。
5. 已按用户确认移除的失效代理：`cert-manager` Deployment、两个 worker 的 containerd
   （`containerd.service.d/99-proxy.conf`）、`.63` 的 CRI-O（`crio.service.d/99-proxy.conf`）。
   `.63` 曾因 kubelet DiskPressure 驱逐 MetalLB/node-exporter，清理陈旧 cargo `targets/` 后恢复 3/3。
6. 沙箱 docker pull-through mirror（`lw-registry/docker-mirror`）上游为 `site.dockerUpstream: https://docker.1ms.run`；
   worker 的 `docker.io`/`ghcr.io` containerd mirror（1ms.run）是手工文件，不在 bootstrap 管理内。

## 镜像源永久化（`mirror-permanent`，已合入，默认关闭）

- `site.registryMirrors`：registry → 有序 HTTPS mirror 列表；完整 bootstrap 写 worker 的
  `/etc/containerd/certs.d/<host>/hosts.toml` 和 CRI-O 的 `/etc/containers/registries.conf.d/99-labweaver-v3-mirrors.conf`。
- `site.harborProxyCache`：为启用的上游（`docker.io`、`gcr.io`、`ghcr.io`、`mcr.microsoft.com`）创建私有
  Harbor proxy-cache 项目 `harbor-proxy-<upstream>`，BuildKit 镜像项指向 `<registry>/harbor-proxy-<upstream>`。
- 启用前必须在集群验证：Harbor Core 在创建 endpoint 时能连通各上游；digest pin 的 `FROM` 能经 proxy 项目拉取。
  拟写入受保护 `v3-bootstrap.yaml` 的形状见 `deploy/site.example.yaml`。

## 计划

1. **M8 收尾**（当前）：修复上表四项 → 重建 → 在最终 digest 上全量重跑六 suite、CLI verifier、M8 场景与浏览器走查
   → `lw-reviewer` 体验审查。
2. **M8 上 test → prod**：dev→test promote 与验收 → 用户试用放行 → prod（prod 当前仍跑 V0 digest `4e0877d8`）。
3. **M9–M12**：按 delivery plan 顺序执行，M10 起 `--features full`；V1 经 dev→test→用户放行→prod。
4. **V1 场景归属**：M8：V1-5..V1-8；M9：V1-9..V1-13；M10：S8、S10、S11、V1-1..V1-3、V1-14、V1-15；
   M11：V1-16、V1-17；M12：S9、V1-4、V1-18..V1-20 与 V1-6 全量复测。

## 约束

- 本地 Git 是版本真源；集成分支 `refactor/labweaver-v3`。受保护项不提交：
  `deploy/helm/labweaver/values.schema.json` 的删除、`docs/reviews/`、`.private/`、`.auth/`、`.env`。
- 每个里程碑结束写完成报告（提交说明 + 发给用户）：改了什么、实际测试结果、未验证风险。
