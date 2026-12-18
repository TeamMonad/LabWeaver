# LabWeaver V1 暂停交接

**2026-12-14，UTC。按用户要求暂停（时点记录，现状见下一行 2026-12-18 更新）。** 构建进程已退出，临时虚拟机及其卷已回收。保留现有服务、镜像、缓存、有效备份和复验数据。收到继续指令后再操作；本文件不是部署或切流授权。

**2026-12-18 更新：** `984a4a990c4bdf690d93bc5e9f2f3c9544ee8c9d` 为初次上线里程碑（历史版本）；其后已合入当前发布 `8ba8f5df122c19ecf32d665b2f73bad93a77dc5c`，新增站点保留网段（`reservedCidrs`）逻辑。现行入口、演示内容与登录凭据的安全获取方式见下节「现行入口、演示与登录」；下方章节保留暂停时点历史记录，仅作证据追溯，不作为现行入口依据。

## 版本与现场

| 范围 | 暂停时的事实 | 接手注意 |
| --- | --- | --- |
| `develop` | 交接前最后代码提交 `a935f1615ec9aab6642067a708611ec4f6c8128e`。Rust 跟随 `stable`，本轮使用 rustc 1.100.1。 | 代码已合入，不代表已部署。后续以明确冻结的源码版本构建。 |
| dev 正在运行 | `19c7f6ac1a`，以 `e9e3c08113` 的 14 个镜像加 6 个权限修复镜像组成。Helm 业务/基础设施修订 58/150，53 条迁移。上次检查 11/11 就绪、8 个业务 Pod 零重启、7 个内部 HTTPS 检查通过。 | 只用于首轮验证，**不得提升**。清单 SHA-256：`5a0c10b2dfc9c3770ad5f315416f4c9ddcab18e58fdcb1e4c12f3d54bb547bea`。 |
| dev 未部署候选 | `c8fa771ee3d237e6946ce03004efadf777d92b20`，64 条迁移。10:57 UTC 停在 **8/23 份构建回执**，没有新 `digests.json`。 | 不可 apply。此版本还不含后续身份入口保护、VM 模板显式核准及归档前备份工具。 |
| test / prod | 上次记录的旧应用基线为 `7d3f1fd506`（49 条迁移），本轮未提升。生产入口与共享 Keycloak 未切换。 | 恢复时重读实际镜像、数据库和流量状态，不能用主树旧回执推断线上版本。 |

首轮 Helm rev57 因宿主 SQL 文件的 `0600` 权限导致非 root 容器无法启动，门户却仍返回 200。已在 `containers/Containerfile.cluster` 修复只读安装；rev58 重跑迁移后 53 条原记录未变。以后必须同时核实各服务端点、镜像摘要和真实业务，不只看门户。

## 现行入口、演示与登录

| 阶段 | 入口 | 用途 | 演示内容 |
| --- | --- | --- | --- |
| dev | https://dev.labweaver.2018wzh.top | 演示、联调 | 课程「LW 编程入门」：https://dev.labweaver.2018wzh.top/experiments/courses/01a278f5-2227-7b80-906b-55eaa0785f6b（含 C 入门、C++ 入门、xv6 RISC-V 三个实验）；研究项目「科研演示 · 环境传感数据」（工作区已停机，仅项目成员可访问；dev 专用测试账号直查项目/成员/工作区均返回 404，创建者归属未在线验证）。 |
| test | https://test.labweaver.2018wzh.top | 验收 | 种子课程「LW 编程入门」：https://test.labweaver.2018wzh.top/experiments/courses/01a27bfd-da1b-72b0-a08a-1c985c1b328b（验收种子，测试账号未入课）；无研究演示项目。 |
| prod | https://portal.labweaver.2018wzh.top | 正式 | 无演示课程、研究项目或演示账号；仅发布平台模板（工作区模板页），登录走正式校园统一认证。 |

登录用户与安全获取方式（Git 只存索引，不存任何密码、令牌或私钥）：

- 普通师生与研究者：经门户登录进入 Keycloak，再走校园统一认证（dev/test 为校园 mock）。
- dev/test 专用测试账号（非个人账号）：`user-1`、`user-2`（普通用户，无平台管理角色）与校园 mock 的 `campus-student`（学生）、`campus-staff`（教师）。凭据只保存在主机受控文件 `/home/wzh/.local/share/labweaver/handoff/demo-test.md`（父目录 `0700`、文件 `0600`，由受保护输入在内存提取生成）；仅在受控终端查看，禁止复制到 Git、聊天、工单或日志，禁止改账号或重置密码。文件遗失时不要回写 Git，应从受保护输入重新生成最小条目。
- 特权账号仅引用受保护来源，不复制凭据：管理员 `admin` 见 `rebuild-inputs` 受保护目录下 `v3-<stage>.json` 的 `adminPassword` 字段，经门户官方浏览器登录；验证消费者 secret 见同目录 `cli-consumer-<stage>.json`。prod 管理员见 `v3-prod.json`，不在任何交接文件中出现。
- 2026-12-18 只读核对结果：三阶段入口与演示课程链接均返回 200；dev/test 的 `user-1`、`user-2` 经 OIDC discovery 与 `GET /api/v1/me` 核对为 `active`、无平台管理角色、协议已接受；校园 mock 账号经只读接口核对为启用（未走浏览器登录）；dev 的 `user-2` 以 student 身份实际访问演示课程（`viewerRole=student`），test 种子课程尚无测试账号入课。8ba8f5df12 的保留网段已在 dev/test 通过官方 API 验证：三段（`10.200.0.0/24`、`10.200.32.0/19`、`10.200.64.0/18`）的子网与静态路由负例均以确切重叠错误拒绝，合法段 `172.17.0.0/24` 被接受并已清理（注：三段位于 Pod 池 `10.0.0.0/8` 内，配置层已单独核对三段生效）；prod 已实证：三段配置已加载、16 Pod 就绪、14 项 HTTPS 检查通过、迁移至 70 条、smoke 通过，生产未建样例。本次核对未修改账号、未接受协议、未读取 prod 凭据。

## 已有验收证据

- **dev 首轮**：`contracts` 67/67、`sandbox` 93/93，Job 分别为 `lw-dev-test-1797243220627803749`、`lw-dev-test-1797243631564857120`。临时库已清理，验证账号映射、凭据和计费设置未变。其余八套未在本候选上通过；换版本后十套均需重跑。
- **普通师生**：两个独立浏览器身份建课、邀请入课、使用项目私有模板、编译运行 C++17、冻结提交并评测。部分正确 75、超时 0、全部正确 100；人工 7/10，发布后学生看到 107/110。发布前看不到评测结果，直接读任务返回 404、导出返回 403。教师 API 原件 167 字节含 UTF-8 BOM，Chrome 下载 164 字节，丢了 BOM。已关闭邀请码、删除工作区并释放共享卷，无活动 Pod、Job 或 PVC；保留专用师生、课程、成绩供复验，暂不归档。
- **新版代码与隔离测试**：`c8fa771ee3` 已修正 CSV 字节保真、首次同意协议后仍报错、任课教师缺课程模板选项、删除后作业仍可进入，并加入课程额度、预约审批/撤回/占位清理、站点条件更新、设备授权及密钥轮换。`cargo check --workspace --all-targets`、契约生成、SDK 构建、Web 类型检查通过；Rust 定向 28 项，部署脚本 46 项，Web 212 + 72 项通过。jsdom Canvas、项目上下文测试有 DNS/Vue 警告，不能代替浏览器复验。
- **数据库**：隔离 PG 17.6 用真实迁移执行 49→64、53→64，重放均新增 0；真实签名身份教学 13/13、作业生命周期 1/1。另有课堂配额/预留 6/6、站点并发写入与 600 秒条件恢复 1/1。只读投影和跨域拒绝已验证。禁止清库或修改已落地迁移。
- **研究者与 BYOK**：本机 qengine + 原生 pi 已用普通用户完成资源选择、用量分析、工件发布、下载与逐字节核对，删除后回收并撤销临时令牌。早先版本的结果不是新版验收；新工作区须 `piEnabled=true` 且 `ready`。仅本机使用用户自备密钥，不向集群或容器分发，不使用 Ollama。
- **恢复演练**：test 的 PostgreSQL PITR 已核对恢复点前后标记、审计和 Credits，RPO 上界 105.880 秒、RTO 89.660 秒；测试保留卷加密恢复后文件与完整清单哈希一致；隔离 Headscale 恢复后两台设备无需重新授权即可双向通信。`deploy/cluster_pre_barman.py` 和 `deploy/cluster-pre-barman-drill.py` 已在断网 PG17 验证加密恢复、拒绝错误口令/损坏/中断等，另用旧版 49 条迁移实测 135 张表、20 个角色和授权一致。**未备份真实生产数据库**，正式 NFS 和业务工件恢复仍需联调。

## 第一阻塞：虚拟机与实验网络

1. dev 原有云盘与新导入的官方 Ubuntu 24.04 平台盘 `9662c2e1-38e0-4a6b-90bb-2aa63156f328` 均出现非人为退出，SSH 1011。官方原盘 SHA-256 `ffe6203da54deeb6db5d2a98a83f9ec8e55f149d3f7ba622e1abe5fa966ee3d6`，虚拟大小 3.5 GiB，`ubuntu`、`guestAgent=false`，只在首次启动注入公钥。上传 PAT 已撤销，复测 401，临时文件已删。VMI 先 Failed 后删除，QEMU 报 `crashed` 早于 launcher 终止；compute 退出 0 不能证明 QEMU 正常。NoCloud ISO 内有正确配置，部分实例双口 Up 后仍退出。
2. 隔离原生 VMI 使用同一官方 `containerDisk`、单网卡，`.97`、`.158` 均完成 NoCloud、主口、默认路由、平方和 `338350` 和正常关机。`.158` 改用 CDI 直接导入的 `lw-nfs-data` 8 GiB RWO 文件系统卷，单网卡也在 17 秒后自然崩溃，内存事件无 OOM。无需第二网卡或应用控制器就能复现；**尚不能判定 NFS 是根因**。
3. `.158` 的 `local-path` 对照已绑定并进入 Running，因暂停主动终止，**未完成 175 秒观察，不能计为通过或失败**。VMI、DV、PVC、PV、Pod、Cilium 端点及独立命名空间均已回收，观察进程为零。恢复后优先重做这次单变量对照：相同官方盘、2 vCPU/4 GiB、BIOS、8 GiB RWO、单口、双向隔离、无凭据，观察运行至少 175 秒并正常关机。记录 QEMU 子进程退出、内存事件、实际 cache/io/discard；若本地稳定，再用全新 NFS 盘仅改 `cache: writethrough` 对照，不改现有卷、节点或全局 CNI。
4. 首轮容器 sshd 已监听，公钥投射在 55.52 秒内消失，但 SSH 隧道漏了 Pod 名后缀 `-0`。设备 OIDC S256、审批、DNS 与跨项目 API 双向 404 通过；空成员项目引用不存在的组，Headscale 拒绝整份策略，设备无对端，审计未命中。候选已修复，独立 Headscale 0.29.7 对空组、普通成员、管理员及撤权均返回 200。仍需实测容器/VM SSH、密钥生效和撤销、设备通信、跨项目数据面拒绝及审计，不得以配置已同步代替登录结果。

## 恢复工作顺序

### 1. 固定构建输入，别混用两轮回执

- 发行工作树 `../LabWeaver-wt/v1-safeops`：`.tmp/cluster/frozen-19c7f6ac1a/` 保存 19c 的 24 份文件及 CLI、SDK 和 xtask；`.tmp/cluster/dev/` 只有新候选部分回执。8 项为 `resource-service`、`sandbox-service`、`supervisor-service`、`access-gateway`、`web`、`test-runner`、`web-test-runner`、`migration`。其中两个 runner 只有回执，其余六项已独立核对 Harbor。尚缺 15 项，禁止手工拼接清单。
- 停止时控制节点根盘可用约 138 GiB（20.53%），高于 17.5% 保护线约 20.35 GiB。恢复前重查空间和 DiskPressure，原保守整批预算 24 GiB；不足时先核对实际可复用层，不全局清理。复用指定暖 builder `lw-v3-dev-1795396025547220123`；MCR 镜像服务 `127.0.0.1:5006` 的监督记录为 exited，先核验再按需恢复，仅监听回环。
- 将后续修正纳入同一个冻结 SHA，隔离半成品，按锁文件生成契约、SDK、pi 和 CLI 双入口，运行 `cargo xtask cluster build --stage dev --features full`。核实 23 个组件的来源、linux/amd64、远端摘要、非 root 读取权限和完整清单。构建期间不改发行树、不在同一阶段跑套件。PyTorch 为额外构建，未实测 P40 前不得发布对应模板。

### 2. 只部署 dev，验证完整用户路径

- 完整构建通过后才执行 `cargo xtask cluster apply --stage dev --features full`。用 `deploy/cluster-bootstrap.py` 的 `vpn-inspect` 重新取得计划；如存在旧字段所有权，按当前 UID/RV 和备份空窗核准 `vpn-upgrade`，只迁移预定策略和备份镜像字段。再执行 `LABWEAVER_BOOTSTRAP_STAGE_ONLY=1 cargo xtask cluster bootstrap --stage dev`。核查新权威 Secret 只初始化一次、原键可用、旧副本退出、路由/DNS/审计正常。不要复用旧审批、强制接管字段或删除准入策略。
- 套件与 CLI 串行使用验证身份，避免凭据文件或 VM 名额冲突。运行 `cargo xtask cluster test --stage dev --suite <名称>`，依次为 `contracts`、`sandbox`、`workspace`、`experiment`、`credits`、`network`、`vm`、`gpu`、`recovery`、`web`。运行 `python3 -I deploy/cluster-cli-verify.py --stage dev --vm-image <已验证的镜像 ID>`，不得跳过 VM。核对工作区容器和 VM 同节点、共享目录双向写入 UID 1000、冲突放置拒绝和用户端下载。
- 用保留的普通师生核对 Chrome 下载与原件逐字节一致、仅列任教课程、删除后按 `canRestore` 在原版本重建且保留提交、成绩和次数；另用新用户验证首次同意无需刷新。用独立浏览器会话，不混用管理员登录。专用三人课堂验证并发上限 2、第三位排队后自动进入、预留 2→1→0、取消不复活。仅在无其他活跃课的独占窗口，凭 `If-Match` 临时设 600 秒并按版本恢复，核对真实终端活动、空闲停机和通知。
- 从包含 `9e286fe572` 的版本运行 `cargo xtask seed builtin --stage dev` 及 `cargo xtask seed samples --stage dev`，先 `--check` 核对缺项。实际完成图形桌面、C/C++、xv6、工具调用和导出。普通 VM 必须先验证 SSH 与 virtiofs 再显式传 `--vm-image`；V100 还须同盘同组真实直通证据。路由教学盘已离线构建、未上传，不能用普通盘代替。先单独申领模板，再核准磁盘 SHA、模板版本和评分器完整 digest，指定已批准容量的组织课程 `--routing-course`。核验正确配置满分、失信证据转人工复核而不是零分。

### 3. 入口、test 和生产门禁

- `85ede8e672` 包含 Keycloak 回环监听及 NGINX 真实 TCP 来源限制。只靠 Cilium 无法隔离同节点宿主；新增同 Pod 转发器的两节点临时演练通过，临时 VIP 已释放。正式服务端预演通过但仍为旧布局，`keycloakProtected=false`。完成独立风险审批后，依次执行 `entry-inspect`、`entry-keycloak-check`、`entry-keycloak-prepare`，重取入口/Service/Deployment 三修订再批准 `entry-keycloak-upgrade`。确认旧副本在新副本就绪前保留、OIDC 与会话正常，分阶段切换门户；从独立真实来源核对登录和终端审计 IP。失败不自动回退到开放端口或旧信任策略。
- dev 全部通过才执行 `cargo xtask cluster promote --from dev --to test --features full`，test 单阶段引导、`python3 -I deploy/cluster-verification.py --stage test --seed-profile`，重跑全部套件、真实场景和恢复演练。核实历史 30 个 deleting 会话、30 个失败资源和未绑定 PVC 的收敛，禁止清库。独占窗口完成临时组织配额、到期、批量 Credits 重放、余额门禁与冲正；再运行 `python3 -I deploy/cluster-load-test.py --stage test --environments 100`。记录 100 个独立账号的真实 Ready 数、排队与释放时延、末段结算及无重复扣费；恢复池、计费设置，清理临时账号与资源。
- 生产 `business-db` 上次检查为双副本 Ready、更新策略 `unsupervised`，**无已确认的生产 Barman 备份**。先落实独立盘与密钥托管、受控只读加密备份并断网还原；重新确认主备 WAL 回放和归档容量，`.97` 是当时唯一可容纳默认 180 GiB 仓库的工作节点。按审批执行 `barman-supervise`，注册 sidecar 后人工核对备库再批准切主；实证首份全备、连续 WAL 与恢复链。测试恢复点不是生产备份。
- test 放行且以上保护齐备，才允许完整生产引导、`cargo xtask cluster promote --from test --to prod --features full`、`cargo xtask cluster smoke --stage prod`。核实各部署副本、摘要、门户、登录、终端、正式费率与课程付款绑定，按授权启用计费。未配置 SMTP、统一认证和异地存储，不能宣称已启用。未验证的硬件、管理操作及其它样例单独列明，不得按已验收处理。

## 保留与清理边界

- VM 取证在 `../LabWeaver-wt/v1-machine/.tmp/machine/`：`19c7f6ac1a/` 为 CLI，`lw-dev-vmi-check-28c56fbebbeb/observations.json` 为双机基线，`lw-dev-vmi-check-00c2cafcb0e8/observations.json` 为 NFS，`lw-dev-vmi-check-d9e8e6ad3c1d/withdrawal.json` 为暂停撤场记录。此类本地文件不随 Git 交付。
- 保留专用复验项目、师生及成绩、标准盘和限权盘、已核实的恢复点。test 保留卷加密快照 `959799680067155853ab97ae6a81e568a42c11e33c1602ccf18fffc80fdd8f31` 不早于 2026-12-21 08:20:40 UTC 再按保留策略复核，原项目已删，不会自动清除。
- 凭据只从受保护输入取得，禁止放入仓库、参数、交接文档或日志。不同阶段不共用令牌；管理员操作经正式网页登录，临时 PAT 用后撤销并核验 401。不要改动受保护文件、降级基础设施或用停用鉴权、绕过隔离来放行。dev/test 演示与测试账号凭据只存于受控本地文件 `/home/wzh/.local/share/labweaver/handoff/demo-test.md`（`0600`），本文件只保留非敏感索引与获取方式，见「现行入口、演示与登录」。
