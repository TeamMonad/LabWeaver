# LabWeaver 平台交付计划（V0 + V1）

## Context

目标：把 LabWeaver 做成可在 `lw-prod` 交付使用的产品，分两次提升到生产。
- **V0**：
  - Sandbox：REST、MCP、文件、执行、终端、工件；sudo、rootless Docker 和特权 Docker 均为可选项。
  - 网络：命名出网策略，以及 Multus/Kube-OVN 附属网络与拓扑编辑。
  - VM：基于 KubeVirt，提供 VNC 和串口控制台，可用 `lw vm ssh` 隧道登录。
  - GPU：独占、时间片和 VM 直通三种模式；按机器分组，并可在页面上切换模式。
  - 队列任务：Kueue + gVisor。
  - 镜像目录：支持 Harbor 登记、上传归档和 lxc-images 导入。
  - 用量报表。
  - 界面：上述能力在 Supervisor 中的管理界面，以及项目门户中的 VM、网络和任务页面。
- **V1**：账号与组织、资源池与申请、Credits 计费、通知与审计、Workspace 与模板、原生 pi、实验网络（Headscale）、Experiment 教学与评测、多集群目录、`/mcp/resources` 与 `/mcp/workspaces`、Supervisor 运维、监控告警、备份恢复、门户内置手册。

V1 的接口与行为细节以仓库 `docs/plans/labweaver-v3-plan.md` 步骤 9–15 为准。本计划只写覆盖它的改动；两者冲突时以本计划为准。V0 规划的第 1–7 轮决定和 V1 第 1–13 轮决定都已写入本计划。

## 产品定位（M0 写入 `docs/requirements/README.md`）

**一句话**：运行在学校自有服务器上的 AI 与实验算力平台。项目、配额、镜像与审计只有一套，同时服务三类场景：
- 校内 AI 应用的代码执行沙箱；
- 科研 Workspace（容器 + VM + GPU + 私有网络）；
- 课程实验（每人一个环境、冻结提交、确定性评测）。

**目标对象**（按优先级）：
1. 平台管理员（学校、学院或实验室 IT）：把异构的旧硬件（P40、V100、裸机 KVM）变成可分配、可计量、可审计的资源；在一个界面中管理节点分组、GPU 模式、镜像、出网策略、队列和配额。
2. 校内 AI 应用开发者：通过 REST/MCP 为模型提供有状态沙箱（文件、终端、工件、密钥注入、可选 Docker），数据不出校。
3. 科研用户：自助获得容器、VM、GPU 与私有网络拓扑，排队运行 GPU 批任务，用原生 pi 协作。
4. 教师、助教与学生：教师发布带 VM 或网络拓扑的实验；学生使用个人或小组环境、冻结提交，获得确定性评分；提供成绩册与申诉。

**差异化**（依据）：
- **全自托管并复用旧 GPU。** E2B 的开源运行时可以自托管，但只支持 CPU（https://docs.e2b.dev/faq/gpu-support）。Daytona 开源版用 Docker Compose 部署，GPU 沙箱属于其云服务（https://www.daytona.io/docs/en/oss-deployment 、https://www.daytona.io/docs/en/gpu-sandboxes/ ）。LabWeaver 运行在本校 Kubernetes 上，以独占、时间片、VM 直通三种方式共享现有 GPU，并配有配额与 Credits。
- **一个资源模型覆盖容器、完整 VM、GPU、附属网络与队列任务。** 操作系统、网络和安全课程需要 VM 与网络拓扑；nbgrader 面向 notebook 评分（https://nbgrader.readthedocs.io/en/latest/user_guide/what_is_nbgrader.html ）；HAMi 只解决 GPU 切分（https://project-hami.io/docs/faq ）。
- **按风险分层隔离**：
  - AI 生成的代码运行在 Pod 用户命名空间内的非特权容器中；
  - 不可信的批任务运行在 gVisor 中；
  - 需要内核或特权的实验使用 KubeVirt；
  - 特权 Docker 只授予指定项目。
- **Agent 原生但不越权。** 提供 REST/MCP 与原生 pi；模型不持有集群权限，也不生成数值成绩。
- **教学保真。** 提交冻结，每次评测一个 Job，结果协议固定；平台故障不记零分。

**边界**：不做网页聊天产品、支付网关、Slurm、跨集群调度和完整的 CTF 赛事运营；不提供按显存切分 GPU（时间片没有显存隔离，页面上明示）。

## V1 产品决定（逐轮确认）

### 账号、项目与配额（V1 第 1 轮）
- **账号来源**：
  - 管理员在 Supervisor 中创建账号，支持 CSV 批量导入，字段为学号或工号、姓名、邮箱、角色。账号首次登录时强制修改密码；忘记密码由管理员重置。
  - 对接学校统一身份认证：用户首次登录时自动建号。
  - 不开放自助注册。
- **项目**：不为用户自动建个人项目。用户自行创建项目，新项目使用默认配额：4 核 CPU、8 GiB 内存、50 GiB 存储、1 台 VM、0 块 GPU。
- **超出配额**：用户在门户提交配额申请（资源量、使用期限、理由），管理员在 Supervisor 审批。批准后配额自动调整，到期自动收回。
- **CPU 不超分**：requests 等于 limits。
- **容量目标**：峰值同时运行 100 个环境。

### 容量、统一认证与教学角色（V1 第 2 轮）
- **容量**：
  - 规格保持 1 核及以上，CPU 不超分，同时运行上限约 55 个环境。容量不足时，新建请求保持 Pending，并显示原因"集群资源不足，等待中"；资源释放后自动启动。不显示排队序号，因为没有可靠来源。
  - 峰值 100 个环境时，超出部分等待。
- **统一认证**：
  - 使用 OIDC，通过 Keycloak 的身份代理（identity brokering）接入。
  - 真实 IdP 的信息尚未提供。dev/test 用同一 Keycloak 中的独立 realm `lw-<stage>-campus-mock` 模拟上游 OIDC IdP，用于验收。
  - 生产接入真实 IdP 列为上线前的部署步骤，需要学校提供 issuer、client 凭据和属性映射；未提供时，生产只用管理员建的账号。
- **教师角色**：
  - 首次通过统一认证登录时，按 IdP 属性授予 realm 角色 `teacher`；属性所用的 claim 和取值在 Supervisor 中配置。之后由管理员在 Supervisor 调整（mapper 的 syncMode 为 IMPORT，以后登录不会覆盖管理员的修改）。
  - CSV 导入时，由角色列决定。
  - 只有 `teacher` 和 `platform_admin` 能创建课程；助教由教师在课程内指定。
- **课程名单**：支持三种方式加入课程。
  - 学工号 CSV：未登录过的学生先作为待加入成员，首次登录后自动加入。
  - 邀请码或邀请链接：教师可关闭邀请或重置邀请码。
  - 从目录中搜索添加。
- **临时配额到期**：不强制停止已有资源，只拒绝新建与重启。到期前 3 天发站内通知；到期后项目页显示超额。
- **学生实验环境**：空闲 1 小时自动停止，数据保留，学生可以再次启动。课程归档时立即删除学生环境；提交与成绩永久保留。
- **应用访问入口（已核实）**：cert-manager 已为 dev、test 签发 `access-gateway-public` 证书，包含 `*.dev.runtime.labweaver.2018wzh.top` 和 `*.test.runtime.labweaver.2018wzh.top`（ClusterIssuer `labweaver-acme`）。Gateway 配置里已有 `runtime_base_domain`；按 v3 计划，生产对应 `*.runtime.labweaver.2018wzh.top`。

### 科研 Workspace 体验（V1 第 3 轮）
- **环境访问方式**：
  - 发布 HTTP 服务：第 7、8 轮已取消；环境内的网页应用通过实验网络访问。
  - 容器 SSH：经 `lw` 隧道连接，支持本地 VS Code Remote-SSH。
  - 容器桌面：XFCE + noVNC。
  - 不提供 JupyterLab 和 code-server。
  - VM 继续提供 VNC、串口和 `lw vm ssh`。
- **模板**：平台模板库由管理员维护。教师和项目成员可以基于模板另存私有模板，在项目内或课程内共享。
- **首发内置模板**（5 个）：
  - PyTorch GPU（容器，P40）；
  - Ubuntu 24.04 VM（可选 V100 直通）；
  - 三节点网络实验（路由器 VM + 2 台主机 VM，附属网络拓扑）；
  - xv6 / 操作系统内核实验（容器 + QEMU）；
  - CTF Web 靶场（攻击机 + 靶机，隔离网络）。
- **删除**：立即永久删除，需输入名称二次确认，不设回收站。删除前可以打包下载：容器目录打成 tar.gz，VM 停机后导出系统盘 qcow2，均通过工件下载。
- **pi 模型**：用户自带 key（BYOK），pi 预填学校模型服务地址，平台不提供密钥。
- **GPU 使用规则**：只靠项目 GPU 配额和队列约束，不限制单次运行时长，也不因空闲自动停止。

### 课程实验与评分（V1 第 4 轮）
- **评分方式**：自动评分加人工评分项。教师为实验定义人工评分项（名称、满分、说明，例如"实验报告 20 分"），教师或助教在提交详情页逐项打分并写评语。总分 = 自动分 + 人工分。LLM 不参与打分。
- **内置评分模板**（教师不写代码即可配置；自定义评分镜像始终可用）：
  - 输入输出比对：教师上传测试点（输入和期望输出），按通过的测试点计分。支持 C/C++、Python、Java，每个测试点限制时间和内存。
  - 运行测试命令：教师提供测试文件和命令（如 `pytest`、`make test`），按通过的测试数计分。
  - 系统配置检查：只读 SSH 登录学生 VM，检查文件内容、服务状态和监听端口。
- **成绩可见性**：每个实验单独设置。默认"教师发布成绩后可见"，可改为"评测完成即可见"。发布前学生只看到提交和评测状态。
- **评测次数**：默认不限。教师可按实验设置每人（每组）上限；教师重评不计入。
- **迟交**：只标记迟交，不自动扣分，由教师手动调整（保持现状）。
- **延期**：教师可为个别学生或小组单独延长截止时间，记录原因和操作人。
- **课程组织**：
  - 课程标注学期，列表可按学期筛选。
  - 新学期复制已有课程：复制实验、评分设置和模板，不复制成员、提交和成绩。
  - 课程归档后只读；按第 2 轮决定立即删除学生环境，保留提交与成绩。
  - 分班：一门课分成多个班，助教只能查看和批改自己负责班级的提交与成绩，教师可看全部。
- **小组**：学生在教师设定的人数范围内自行组队，组队截止后锁定；教师可在任何时候调整。

### 课程环境与教学辅助（V1 第 5 轮）
- **学生环境所在项目**：
  - 学生开始实验时，平台自动为每个学生（小组作业为每个小组）建一个课程项目。付款项目是课程的付款项目，配额按实验模板自动设置。
  - 这些项目从课程页进入，不出现在个人项目列表中，配额从课程配额中分配（见第 11 轮）；课程归档时随环境一起删除。
  - 成员：本课教师为 owner，学生（或组员）和本班助教为 editor。第 4 题要求教师和助教能直接操作终端和 VNC，而 viewer 不能操作终端，所以不按选项原文把他们设为 viewer。成员关系由 Experiment 经 Supervisor 项目接口维护；助教换班时同步更新。
- **课程上限**：教师可以自由创建课程。课程默认最多同时运行 100 个学生环境，GPU 为 0；需要更多时走第 1 轮的申请审批流程（带期限）。
- **课堂预留**：
  - 教师为上课时段申请预留（例如每周二 14:00–16:00，40 个环境），管理员批准。
  - 时段内，这部分容量只分配给该课程的新环境，其他项目的新环境排队。
  - 已在运行的环境不会被强制停止，页面如实显示"已预留 40，当前可用 32"。
- **教师和助教访问学生环境**：教师和本班助教可以随时打开学生的终端、VNC 和文件，学生页面不显示提示。每次连接仍记入审计（操作者、时间、资源），管理员可查。
- **重置与版本更新**：
  - 学生可以"重置环境"：二次确认后按当前实验版本重建，个人修改丢失；重置前可以打包下载。
  - 教师发布新版本后，新开始的学生使用新版本。已开始的学生看到"有更新"，查看变更和重启影响后自行升级。
  - 教师也可以对全班强制升级，需提前通知学生。
- **代码相似度检测**：不提供。

### Credits 与通知（V1 第 6 轮）
- **上线即扣费**：
  - V1 上线前，管理员在首次启用向导中确认费率和课程付款绑定，并给至少一个账户发放 Credits，然后开启计费。
  - 余额 ≤ 0 时拒绝新建和重启。已在运行的资源继续运行并记为欠额；停止、删除、下载不受限制（v3 14.6）。
- **Credits 来源**：只由管理员手动发放，支持批量发放（勾选多个项目，或上传 CSV：项目, 数量, 原因）。不做每月自动发放。
- **费率**：首次启用向导预填建议值，管理员逐项确认后才生效。
  - 1 Credit = 1 vCPU·小时；内存 0.1 / GiB·小时；存储 0.001 / GiB·小时。
  - P40 独占 10 / 小时；P40 时间片 2 / 小时；V100 直通 20 / 小时。
  - 写入管理员手册的估算：1 核、2 GiB、20 GiB 的学生环境，运行时每小时约 1.2 Credits（计算），存储无论运行与否都计费，每周约 3.4 Credits。100 人的课程每人每周运行 2 小时、共 16 周，约需 3,840（计算）+ 5,376（存储）≈ 9,200 Credits。
- **学生可见**：学生看到自己环境的运行时长、用量和消耗的 Credits，看不到课程余额和其他学生的明细（v3 14.8）。教师看到课程余额、总用量和每个学生的用量。
- **通知渠道**：
  - 站内通知中心：顶栏铃铛加未读数。
  - 部署时配置了学校 SMTP 的，同时发送邮件，并开启 Keycloak 自助找回密码。没有 SMTP 时只发站内通知，密码仍由管理员重置。
- **通知事件**：
  - 配额申请、课堂预留申请的审批结果；管理员收到待审批提醒。
  - 评测完成、成绩发布、申诉答复。成绩发布前，"评测完成"只告知状态，不含分数（遵守第 4 轮的可见性设置）。
  - 截止前 24 小时仍未提交的学生。
  - 环境因空闲被停止、实验有新版本、教师将对全班强制升级。
  - 余额低于项目 owner 设置的阈值、余额降到 0：通知 owner、课程教师和管理员。
  - 管理员发布的维护公告：全站横幅加通知。
  - 第 2 轮已定：临时配额到期前 3 天提醒。

### 对外访问、账号与审计（V1 第 7 轮）
- **访问范围**：门户、Keycloak 和实验网络入口对公网开放，不限制来源地址段（现状）。
- **HTTP 服务公开**：暂不提供，第 3 轮"发布 HTTP 服务"中的"可改为公开"取消。改为：
  - 每台机器（环境中的容器和 VM）分配一个独立 IP。
  - 普通用户通过自建 Headscale（官方 Tailscale 客户端）接入实验网络，访问权限由 Headscale ACL 控制。
  - WireGuard 只供管理员使用。
  - 细节见第 8 轮。
- **使用规范与个人信息说明**：首次登录时展示《使用规范》和《个人信息处理说明》，用户同意后才能使用。两份文本由管理员在 Supervisor 编辑，保留历史版本；更新后用户下次登录需重新确认。平台记录每个用户同意的版本和时间。
- **审计**：
  - 范围：登录和登出；所有管理操作和资源变更；终端、VNC、SSH 和文件连接（含来源 IP）；教师和助教进入学生环境。
  - 管理员可以查询全部记录，项目 owner 可以查询本项目的记录。保留 365 天（网络安全法第二十一条要求网络日志不少于六个月）。
  - 原列出的"公开 HTTP 服务访问汇总"随该功能取消；实验网络的审计内容见第 8 轮。
  - 来源 IP：入口 haproxy 目前只做 TCP 转发，不使用 PROXY 协议，后端看不到真实 IP。修复方式写入 M9。
- **账号停用**：管理员在 Supervisor 停用账号（支持 CSV 批量），之后：
  - 立即停止该用户为唯一 owner 的项目、以及该用户课程环境中正在运行的资源，并注销该用户在 Headscale 中的全部设备。
  - 在其他项目中只移除其成员资格；资源属于项目，不受影响。
  - 该用户为唯一 owner 的项目和唯一教师的课程保留 90 天，期间管理员可以转给他人。到期前 14 天提醒管理员（配置了 SMTP 时同时发邮件给本人）；到期后删除。
  - Supervisor 另外列出超过 180 天未登录的账号，供管理员处理。
- **镜像漏洞扫描**：导入和构建的镜像由 Harbor 自带的 Trivy 自动扫描。镜像详情显示漏洞数量和列表，不阻止使用。
- **二次验证**：不要求，包括 platform_admin。计划默认开启 Keycloak 登录失败锁定（brute force detection），作为公网登录的基本防护。

### 实验网络（V1 第 8 轮）
- **机器 IP**：采用平台访问网络加子网路由。
  - Workspace 和课程环境中的每台容器和 VM 多接一块网卡，接入本 stage 的访问网络（Kube-OVN），获得固定 IP，重启后不变。
  - 机器内不需要安装软件。VM 内该网卡用 DHCP，平台镜像和 cloud-init 镜像自动配置。
  - 每个项目在访问网络中有自己的子网：项目之间隔离，同项目的机器互通。
  - 每个 stage 一个 Headscale。平台运行两个副本的子网路由，把访问网络公告给 Headscale。
  - Sandbox 会话和队列任务不分配 IP。
- **访问规则**：ACL 由平台按项目成员自动生成，成员变化后 1 分钟内生效。
  - 项目全部成员（owner、editor、viewer）都能访问本项目机器的全部端口。能连通不等于能登录：SSH 仍需机器内的密钥或密码，手册写明 viewer 能访问机器上的网页服务。
  - 课程：学生访问自己或本组的机器，教师和本班助教访问学生机器。
  - platform_admin 可以访问全部机器。
  - 机器不能主动连接用户设备，用户设备之间也不能互访。
- **管理员接入**：同样通过 Headscale。现有 `.63 wg0` 保持为宿主层运维通道（登录节点、kubectl），平台不管理。
- **设备**：
  - 用平台账号（Keycloak）登录 Headscale，设备每 90 天需要重新登录。
  - 门户"我的设备"中可以查看和删除自己的设备，管理员可以查看和删除全部设备。账号停用时删除其全部设备。
- **机器名称**：`<机器名>.<项目名>.labweaver.internal`（dev、test 分别多一级 `dev`、`test`），连接 Headscale 后可用；门户同时显示 IP。
- **不装 VPN 客户端时**：
  - 保留网页终端、VNC、文件管理和 `lw` 隧道（SSH、VS Code Remote-SSH）。
  - 取消"发布 HTTP 服务"，并删除 runtime 通配域名的全部入口配置：Gateway 监听、TLSRoute、证书中的通配名、`runtime_base_domain` 和 `runtimeBaseHostname`。
- **审计与连通方式**：
  - 子网路由记录每个新连接（用户、设备、目标 IP 与端口、时间），保留 365 天。
  - Headscale 和中继（DERP）经 443 接入。校外直连需要 UDP，实施时实测；不通时经 443 中继。

### 上线与运营（V1 第 9 轮）
- **资源与 Credits 申请**：并入第 1 轮的申请流程。用户（或为课程申请的教师）在门户提交"资源申请"，可同时填写配额、Credits 数量、期限和理由。批准后自动调整配额并发放 Credits，记为一次发放操作。审批人按第 10 轮的组织规则确定。管理员仍可直接批量发放。
- **界面语言**：只提供简体中文：界面、通知、邮件和手册均为中文。API 错误保留英文错误码，附中文说明。
- **投诉与举报**：全站页脚显示管理员配置的联系方式，并提供"反馈与举报"表单（可附带当前页面和资源）。提交后管理员收到待处理项，处理结果通知提交人。
- **备份**：
  - 每天全量备份一次，数据库连续归档，保留 7 天，可恢复到保留期内任意时刻。备份放在 `.97` 本地盘，与业务数据同一站点。
  - 部署时如果学校提供了异地 S3 兼容存储，每天同步一份加密副本；没有提供时只保留同站点备份，并在手册中写明。
- **维护**：不设固定窗口，按需维护。需要停止或重启用户环境的维护至少提前 24 小时公告（横幅加通知）。平台服务升级采用滚动更新，不影响运行中的环境。
- **上线方式**：直接对全部用户开放，不设试点期。
- **管理员层级**：增加组织管理员（学院、课题组），细节见第 10 轮。

### 组织与组织管理员（V1 第 10 轮）
- **层级**：最多两级：学院 → 课题组（或系、教研室）。学院管理员可以管理下属课题组，课题组管理员只管本组。
- **归属**：
  - 用户可以属于多个组织。每个项目和课程属于一个组织，创建时从自己所属的组织中选择。
  - 不属于任何组织的用户，其项目归"平台直属"，由平台管理员审批。
  - 加入组织的方式：管理员手动添加；CSV 导入（学号/工号, 组织）；统一认证用户首次登录时，按 IdP 属性（如院系）自动归入学院。
- **资源池与审批**：
  - 平台管理员给每个组织分配资源池（CPU、内存、存储、VM、GPU 上限）和 Credits；学院可以把自己的池再分给下属课题组。
  - 组织管理员在本组织池内审批项目和课程的资源与 Credits 申请，也可以直接划拨；批准的额度从组织池中扣除。超出组织剩余额度的申请自动转给上级组织或平台管理员。
  - 课堂预留（第 5 轮）仍由平台管理员审批，因为它占用全平台容量。
- **默认配额也计入组织池**：新建项目的默认配额（第 1 轮：4 核、8 GiB、50 GiB、1 台 VM）从组织池扣除；组织池用满后，本组织不能再新建项目。
- **组织管理员权限**：
  - 查看本组织（含下级组织）的项目、课程、成员、用量、费用和申请记录，可以导出 CSV。
  - 停止本组织项目中正在运行的资源，记入审计并通知项目 owner。
  - 进入本组织项目的终端、VNC 和文件，记入审计。
  - 不能创建或停用账号（仍由平台管理员负责）。
- **课程归属**：课程属于教师所在的学院（或其下级组织）。课程的资源与 Credits 申请由该组织管理员审批，用量计入该组织。

### 存储容量与课程配额（V1 第 11 轮）
- **存储**：使用 `.158` 的 3.6 TB 数据盘 `sdb1`，不格式化。
  - 磁盘现状：ext4，UUID `e89120dd-a32c-43b1-b6f0-457c30fa0b48`，实际为空（只用了 11 个 inode），未挂载，不在 fstab。
  - 按 UUID 挂载到 `/var/lib/labweaver/data`，写入 fstab，加 `nofail`。
  - 新建 NFS 导出 `/var/lib/labweaver/data/nfs`，只允许三个节点地址访问；新增 StorageClass `lw-nfs-data`，用于 VM 系统盘、镜像和 `network` 卷。
  - `.158` 的 Rawfile 池改放到这块盘上：bind mount `/var/lib/labweaver/data/rawfile` 到 `/var/lib/labweaver/rawfile`。
  - 现有 `nfs-rwx` 卷不迁移。
  - 不使用：`.97 sda`（读第 0 扇区报 I/O 错误，需要有人通过 iDRAC 检查）；`.63 sdb`（有约 2 TB 分区，内容无法识别）。
- **课程配额**：
  - 创建课程时，按项目默认配额（4 核、8 GiB、50 GiB、1 台 VM）从组织池扣除，作为课程配额，够少数学生先用；更多容量由教师走资源申请。
  - 每个学生的课程项目按实验模板从课程配额中分配，不再占用项目默认配额。
  - 课程配额用满时，新开始的学生环境保持 Pending，原因"课程配额已满，等待其他同学释放"；教师在课程页看到等待人数。
  - 第 5 轮的"100 个环境"只是并发上限。

### 日常使用细节（V1 第 12 轮）
- **空闲判定**（用于第 2 轮学生环境空闲 1 小时自动停止）：判定时段内没有网页终端、VNC、文件管理、`lw` 隧道和实验网络连接，并且 CPU 平均使用率低于 5%。监控数据缺失时不判定为空闲。
- **SSH 公钥**：
  - 用户在"个人设置"中登记 SSH 公钥，可以有多个。
  - 平台把本项目 owner 和 editor 的公钥放进本项目所有机器，成员变化后 1 分钟内生效；viewer 的公钥不放入。
  - 容器：内置镜像自带 sshd，读取平台维护的公钥列表。
  - VM：通过 qemu-guest-agent 动态更新；镜像没有 guest agent 时，只在创建时由 cloud-init 写入一次。
  - V0 的 `VmResourceSpec.sshAuthorizedKeys` 和 VM 表单中的公钥输入框在 V1 删除。
- **科研 Workspace**：不因空闲自动停止。项目页显示每台机器的运行时长和 Credits 消耗。
- **首发样例实验**（4 个）：xv6 系统调用（运行测试命令评分）、三节点路由（系统配置检查评分）、CTF Web 入门（提交 flag，运行测试命令评分）、C/C++ 编程练习（输入输出比对评分）。教师可以复制到自己的课程；这些样例同时作为 V1 上线验收用例。
- **API 访问**：
  - `lw login`（设备授权，30 天未使用需重新登录）。
  - 个人访问令牌：用户在个人设置中创建，最长 90 天，可撤销，只显示一次，供脚本和 CI 使用。
  - 外部应用继续由管理员在"应用接入"中登记 OAuth 客户端。
- **`lw` 命令行工具**：只提供 npm 包，用户自行安装 Node.js 22。没有 npmjs.org 发布凭据，因此包文件（`npm pack` 产物）放在门户"下载"页，附 SHA-256，用 `npm install -g <下载地址>` 安装。
- **用户手册**：内置在门户（顶栏"帮助"），按学生、教师、科研、管理员分章节，随部署版本一起构建；错误提示中的"下一步"链接到相应章节。

### 镜像与数据集（V1 第 13 轮）
- **项目成员自带镜像**：项目 owner 和 editor 除了用 Containerfile 构建容器镜像，还可以为本项目上传 OCI 镜像归档，或上传 qcow2/raw 磁盘作为 VM 镜像。
  - 单个文件不超过 50 GiB，上传时校验 sha256。
  - 镜像详情显示漏洞扫描结果，只显示，不阻止使用（第 7 轮）。
  - VM 镜像计入项目存储配额。
  - 管理员可以把项目镜像提升为全平台镜像。
- **共享数据集**：不提供平台级数据集。用户把数据上传到自己的项目卷，或在机器中自行下载。

## 已核实事实（2026-11-12 实测，实施依赖）

- **节点**
  - `.63`：控制面，CRI-O 1.35.11，内核 5.15，带 `NoSchedule`；宿主 Ollama `:11434`、Strata `:8080` 必须保留。
  - worker `.97`、`.158`：Ubuntu 22.04.5，内核 6.8，K8s 1.35.7，containerd 2.4.0，runc 1.5.1，cgroup v2，裸机 VT-x，有 `/dev/kvm`。
  - 访问方式：管理用本机 `/etc/kubernetes/admin.conf`；worker 用 `ssh dase@49.52.27.{97,158}`，可免密 sudo。
- **containerd 与 RuntimeClass**
  - handler：`runc`（默认）、`labweaver-sandbox`（`io.containerd.runsc.v1`，无 options）、`nvidia`；由 `deploy/ansible/files/v3-node-config.py` 写入 `/etc/containerd/labweaver-v3.toml`（imports）。
  - RuntimeClass：`labweaver-sandbox`（nodeSelector `labweaver.io/runsc-verified=true`）、`nvidia`。runsc 版本 `release-20260914.0`。
- **GPU**
  - `.158`：Tesla P40 24 GB，驱动 580.178.04（在 runsc nvproxy 支持表内；Pascal 在 nvproxy 下未测）。device plugin 为 `k8s-device-plugin v0.17.0` 的两个 DaemonSet，按 `labweaver.io/gpu-mode` 选择，参数 `--device-list-strategy=cdi-annotations`；时间片资源名为 `nvidia.com/gpu.shared`（replicas 10）。
  - `.97`：Tesla V100 SXM2 32 GB，绑 vfio-pci；KubeVirt `pciHostDevices` `10DE:1DB5`→`nvidia.com/Tesla_V100`。无 GRID 驱动，vGPU 不可用。
  - 两张卡都不支持 MIG。
- **KubeVirt 与快照**：KubeVirt v1.8.4、CDI v1.65.0，未开 featureGate；VMI 子资源包含 `vnc`、`console`、`portforward`。集群没有 VolumeSnapshot CRD。
- **存储**
  - StorageClass：`nfs-rwx`（`.158:/srv/nfs/k8s`，`rw,no_root_squash` 导出给 `49.52.27.0/24`）和 `local-path`。
  - Pod 用户命名空间不能挂 NFS（实测 `EINVAL`，与 Kubernetes 文档一致）；ext4、tmpfs 支持 idmap。
  - 根盘可用空间：`.97` 563 GB，`.158` 254 GB（与 NFS 共盘）。
- **PodSecurity**：项目 Namespace 为 `baseline`（由 stage VAP `worker-boundary` 强制）。server dry-run 结果：
  - baseline 接受：`hostUsers:false` + `procMount: Unmasked` + Localhost seccomp/AppArmor + tun 设备。
  - baseline 拒绝：`SYS_ADMIN`、seccomp `Unconfined`、`privileged:true`。
  - privileged PSA 接受：`privileged:true` + `hostUsers:false`。
- **用户命名空间**
  - kubelet 已启用 `UserNamespacesSupport`、`ProcMountType`。
  - 两台 worker 没有 `getsubids`，也没有 `kubelet` 用户，因此 kubelet 使用默认 ID 段：每 Pod 65536 个，起点 ≥65536。
  - 宿主已有 subuid：`dell:100000:65536`、`dase:165536:65536`、`labweaver-deploy:231072:65536`。
  - 已安装 `apparmor_parser`、`losetup`、`mkfs.ext4`。
- **出网**：`.97` 直连 pypi.org 返回 200；`.158` 不通。三个节点直连 Docker Hub 都超时，经 `http://49.52.27.95:7897` 可达（返回 401，说明可达）。
- **监控**：`lw-monitoring` 已部署 kube-prometheus-stack（operator、Prometheus、Alertmanager、kube-state-metrics）。
- **入口、VPN 与地址（2026-11-12 实测）**
  - 公网入口：`.63` 上 hostNetwork 的 haproxy（DaemonSet `labweaver-public-entry/labweaver-public-entry`，由 `deploy/cluster-bootstrap.py` 和 `deploy/ansible/roles/public_ingress` 管理）以 TCP 模式转发：80/443 到 Cilium Gateway VIP `10.99.0.140`，2222 到 `10.99.0.130`。
    - 不使用 PROXY 协议，access-gateway 还会删除 `X-Forwarded-For`，所以后端拿不到用户真实 IP。
    - Gateway 的 LoadBalancer Service 为 `externalTrafficPolicy: Cluster`。
  - DNS：`*.labweaver.2018wzh.top` 通配解析到 `49.52.27.63`；`*.dev.labweaver.2018wzh.top` 没有通配记录。
  - WireGuard：`.63` 的 `wg0` 地址为 `10.77.0.1/24`，监听 UDP 51820，有 3 个 peer（`10.77.0.2`、`.3`、`.10`）；两台 worker 也有 `wg0`。这是宿主层的管理通道。
  - 集群地址：
    - Service 网段 `10.96.0.0/12`；Cilium `cluster-pool` 为 `10.0.0.0/8`，kube-proxy replacement 开启，没有 kube-proxy DaemonSet。
    - 节点上有 Docker 网桥 `172.17–172.24.0.0/16`。
    - Kube-OVN 和 Multus 尚未安装（V0 M5 安装）。
  - Headscale：最新版 v0.29.7（2026-10-30）。
    - 策略：支持 grants（推荐）、ACL、tags 和 `autoApprovers`；`policy.mode` 可为 `file` 或 `database`。
    - OIDC：支持 Keycloak；策略中按邮箱、用户名或 provider identifier（`iss`+`sub`）引用用户，不能使用 OIDC groups。
    - 节点：`node.expiry` 默认为 0（不过期），带 tag 的节点不过期。
    - 数据库：官方推荐 SQLite，PostgreSQL 被标为 "highly discouraged"。
    - 内置 DERP 必须配置 `stun_listen_addr`（UDP）。
    - DNS：`dns.extra_records_path` 指向的文件变更后即生效；MagicDNS 的 `base_domain` 必须与 `server_url` 的域名不同。
    - 官方客户端支持 Linux、Windows、macOS、iOS 和 Android。
  - Harbor 已带 Trivy（`harbor-trivy-0`）；Keycloak bootstrap 没有开启事件记录。
  - 法规：网络安全法第二十一条第（三）项要求网络日志留存不少于六个月。
- **Strata**：`.63:8080`，OpenAI 兼容，模型 `Qwen-3.8-Flash-Next`；密钥为 `/etc/strata/api-key.env` 中的 `STRATA_API_KEY`（root-only）。
- **代码现状**
  - Resource 只接通 container/volume，`api.rs:274,494,704` 拒绝其他 kind。
  - `kubevirt.rs`、`task.rs`、`images.rs`、`gpu.rs`、`clusters.rs`、`attached_network.rs`、`billing/*` 只被测试调用；接入约束见 `services/resource-service/VM-TASK.md`。
  - watcher 用 `Api::all_with` 跨 Namespace 列举，而 worker 只有项目 RoleBinding，这就是 dev 沙箱卡在 `creating` 的原因；修复草稿在 `../LabWeaver-wt/v3-resource`，未提交。
  - `services/sandbox-service/src/store.rs:276` 发送的字段是 `diskGib`，契约要求 `diskGiB`。
  - `services/workspace-service` 不存在。
- **分支**
  - 主树 `refactor/labweaver-v3` @ `e6ce63cd`；有用户未提交的 `D deploy/helm/labweaver/values.schema.json` 和未跟踪的 `docs/reviews/`，不得还原或提交。
  - `v3-cluster` @ `7e0c549e` 领先 31 个提交，可以快进合入；另有未提交的 `deploy/cluster-cli-verify.py`、`docs/deployment/cluster-v3.md`，以及未跟踪的 `deploy/cluster-resource-diagnostics.py`。
- **V1 现状**
  - Experiment：`services/experiment-service` 已接线（路由由 catalog 循环注册，另有 `/internal/v1/billing-bindings`）。schema `experiment` 已有 courses、course_memberships、groups、group_members、labs、releases、assignments（含 preview、expires_at、status、billing_project_id）、submissions、evaluation_attempts、grade_adjustments、appeals、operations。evaluate 会创建 `kind: Task`，被 Resource 拒绝。
    - 开始作业（`CreateAssignment`）要求调用方传入一个自己有权限的 `projectId`，且该项目的付款项目必须等于课程的 `billingProjectId`（`store.rs:744-754`）。平台不会自动为学生建项目。
    - Release 已有 `opensAt`、`dueAt`、`lateUntil`、`assignmentMode`、`piEnabled`。缺少人工评分项、成绩发布控制、评测次数上限、延期、学期、分班、课程复制与归档。
  - Workspace：服务不存在；`migrations/workspace/0001_baseline.sql` 已有 template_versions、workspaces、resource_bindings、creation_progress、upgrade_previews、pi_sessions；契约在 `crates/contracts/src/workspace.rs`（含 `SshEndpoint`）。
  - Credits：`services/resource-service/src/billing/{ledger,metering,settings,queries,bindings}.rs` 已实现以下能力，但都没有挂到路由：账户与管理员 grant/transfer/adjust/reverse（`/api/v1/admin/credits/operations`）、用量区间 observe/settle（间隔超过 45 秒记为 unknown）、费率版本（`/api/v1/admin/rates`）、计费开关、项目流水/用量/扣费查询、`admit`（不预占，允许欠额）。
  - 身份：每个 stage 一个 Keycloak realm，`registrationAllowed:false`，没有 SMTP，没有外部 IdP。bootstrap 只建 `admin`（platform_admin）以及 dev/test 的 `user-N`。Supervisor 的目录 client 只有 `view-users`，不能创建用户。
  - Gateway：`runtime_base_domain` 只在 `access-gateway/src/config.rs` 的配置校验中使用（helm values `runtimeBaseHostname: dev.runtime.labweaver.2018wzh.top`），没有 HTTP 应用端点路由。`lw-ingress/labweaver-public` 已有 `runtime-{dev,test,prod}` 监听（TLS 直通到 access-gateway），dev 有 `runtime` TLSRoute，dev 和 test 的证书包含 runtime 通配名。
  - 通知：没有站内通知的表、接口或页面，也没有 SMTP。
  - 示例实验：`examples/{xv6-lab,cuda-lab,ctf-web-lab,security-controlled,linux-config-probe,linux-nginx}`，均为旧平台的 manifest 格式（2026-10-25 审查记录旧 validator 0/5 通过）。
  - 文档：`docs/usage.md` 只覆盖 Sandbox 和 Supervisor（会话、规格、项目与成员、应用接入）。

## Approach

里程碑依赖顺序为 M0→M1→M2→M3→M4→M5→M6→M7（V0 上线）→M8→M9→M10→M11→M12（V1 上线）。resource 包的 M3、M4、M5 改的是同一组文件，必须串行。M3 的契约合入后，gateway、sandbox、web 三个包可以与 resource 包并行，M7 之前全部合入。V1 中 M8–M11 按顺序开始，每个里程碑内各包并行；M12 的入口与备份（第 3、4 项）可在 M8 合入后提前进行。每个里程碑结束时代码树必须能构建，已有测试必须通过。

### M0 准备：模型、分支、约定、拆包

1. **模型**：把 `cfg://modelRoles` 的 `smol` 设为 `ljlvink/claude-opus-5-5:high`（会话级写入需用户批准，批准后询问是否保存）；把 `/home/wzh/LabWeaver/.omp/agents/lw-backend.md` 第 4 行改为 `model: "ljlvink/claude-opus-5-5:high"`（`.omp` 被 gitignore，不提交）。用一个只读 `task` 子代理回显所用模型来验证。子代理遇到供应商错误（503、OAuth refresh 失败）时，同一工作包重试一次；仍失败则由主代理在该工作包的工作树内亲自完成，不换模型。
2. **合入 v3-cluster**：
   - 在 `../LabWeaver-wt/v3-cluster` 审阅 `deploy/cluster-cli-verify.py`、`docs/deployment/cluster-v3.md` 的修改，提交。
   - 读 `deploy/cluster-resource-diagnostics.py`：只读且不打印 Secret 值时才提交，否则删除。
   - 主树执行 `git merge --ff-only v3-cluster`。若 git 因用户未提交的 `values.schema.json` 拒绝，停止并报告，不 stash、不还原。
3. **合入 watcher 修复**：在 `../LabWeaver-wt/v3-resource` 运行 `cargo check -p resource-service --locked` 和 `cargo clippy -p resource-service --all-targets -- -D warnings`，提交后合入主树。
4. **约定**：同一提交内修改以下文件。
   - `AGENTS.md` 第 22 行改为："用户代码视为不可信。普通用户容器为 Pod 用户命名空间（`hostUsers:false`）内的非特权 runc Pod；队列任务用 gVisor；需要内核/特权的实验用 KubeVirt VM。特权 Docker 只授予管理员指定的项目，且必须在 Pod 用户命名空间内。不提供宿主命名空间的特权容器。配额不足不降规格或换运行时。"
   - `docs/adr/0019-general-resource-and-sandbox-platform.md`：把"gVisor 容器"一句及 V0/V1 划分改为本计划的范围。
   - 新增 `docs/adr/0020-runtime-storage-isolation.md`，内容：三种运行时；Rawfile 本地工作区与 NFS（仅 VM）的划分；不提供宿主特权；节点分组与 GPU 模式由单一 node-admin stage 持有；残余风险（runc 共享内核；NFS `no_root_squash` 导出给整个 /24，任一 worker root 可读写全部 PVC；`.158` NFS 单点；Rawfile 卷节点本地）。
   - `docs/requirements/README.md`：写入上文「产品定位」，用户表增加"AI 应用开发者"。
   - `docs/adr/README.md`：链接 ADR 0020。
   - 把本计划复制为 `docs/plans/labweaver-platform-delivery-plan.md`；`docs/plans/labweaver-v3-plan.md` 顶部加一句"V0/V1 范围与运行时以 labweaver-platform-delivery-plan.md 为准"。
5. **拆包**：每个工作包一个工作树 `../LabWeaver-wt/<包名>`，从最新集成分支切出，分支同名。包内只做本包门禁检查；集成后由主代理串行合并，再统一运行 `cargo xtask contracts generate`、`pnpm --dir web contracts:generate` 并提交生成物。

| 包 | 代理 | 允许修改 |
|---|---|---|
| cluster | lw-backend | `deploy/**`、`xtask/src/cluster.rs`、`containers/**`、`docs/deployment/**` |
| runtime | lw-backend | `runtime-images/**`、`rust-toolchain.toml` |
| resource | lw-backend | `services/resource-service/**`、`crates/contracts/src/resource/**`、`crates/contracts/src/resource_catalog.rs`、`migrations/resource/**` |
| sandbox | lw-backend | `services/sandbox-service/**`、`crates/contracts/src/sandbox*.rs`、`migrations/sandbox/**`、`examples/sandbox-client/**` |
| gateway | lw-backend | `access-gateway/**`、`migrations/access/**` |
| web | lw-frontend | `web/src/**`（不含生成目录）、`web/tests/**`、`docs/usage/**`、`docs/usage.md`（M8.8 删除） |
| supervisor（V1） | lw-backend | `services/supervisor-service/**`、`crates/contracts/src/platform*.rs`、`migrations/platform/**` |
| workspace（V1） | lw-backend | `services/workspace-service/**`、`crates/contracts/src/workspace.rs`、`migrations/workspace/**` |
| experiment（V1） | lw-backend | `services/experiment-service/**`、`crates/contracts/src/experiment*.rs`、`migrations/experiment/**`、`examples/{xv6-lab,ctf-web-lab}/**`，删除其他旧样例目录 |

V1 中 runtime 包负责 `runtime-images/{pi,grader-templates}/**`；cluster 包负责 Headscale、`access-router`、Mailpit、备份、告警、公网入口与压测脚本；Credits 和资源池属于 resource 包。

共享文件 `migrations/catalog.yaml`、`crates/contracts/src/schema.rs`、`Cargo.lock`、`web/pnpm-lock.yaml` 由主代理在合并时串行整合。

### M1 集群底座（cluster 包）

1. **节点运行时**。新增 `deploy/ansible/playbooks/v3-user-runtime.yml`，由 `v3-bootstrap.yml` 在 `v3-node-prerequisites` 之后导入。只作用于 worker，必须可重复执行。
   - `deploy/ansible/files/v3-node-config.py` 在 `/etc/containerd/labweaver-v3.toml` 写入以下 handler：
     - `labweaver-user`：`io.containerd.runc.v2`，`SystemdCgroup=true`。
     - `labweaver-privileged`：同上，加 `privileged_without_host_devices = true`。
     - 已有的 `labweaver-sandbox`：加 options `TypeUrl="io.containerd.runsc.v1.options"`、`ConfigPath="/etc/containerd/runsc-labweaver.toml"`。只在 `labweaver.io/gpu-node=true` 的节点上，该文件写 `[runsc_config]` 的 `nvproxy = "true"`；其他节点文件为空表。键名按 gVisor 的 containerd 文档核对。
     - 写完后经现有 `cri-restart` 门重启 containerd（运行中的容器不受影响）。
   - seccomp：用 `deploy/ansible/files/` 中的脚本，从锁定的 moby `profiles/seccomp/default.json`（版本与 sha256 记入 `versions.lock.yml` 的 `security_profiles.moby_seccomp`）生成 `/var/lib/kubelet/seccomp/labweaver/user-nested.json`：在默认配置上追加一条无条件允许 `unshare,setns,mount,umount2,pivot_root,keyctl,add_key,request_key,clone,clone3` 的规则。不改动 `labweaver-allow-all.json`。
   - AppArmor：以 containerd 默认模板（`contrib/apparmor/template.go`）为基础，加入 `mount,`、`umount,`、`pivot_root,`，写成 `/etc/apparmor.d/labweaver-user-nested`（profile 名 `labweaver-user-nested`），用 `apparmor_parser -r -W` 加载。
   - 节点标签：
     - 两台 worker 打 `labweaver.io/user-runtime=true`；`.158` 打 `labweaver.io/gpu-node=true`。
     - 每次 bootstrap 在节点上绕过代理直连 `https://pypi.org/simple/pip/`：返回 200 则打 `labweaver.io/egress-direct=true`，否则删除该标签。
     - `labweaver.io/node-group` 只在缺失时设为 `general`。
   - RuntimeClass（bootstrap 的 `runtimeclass` action）：
     - `labweaver-user`：handler `labweaver-user`，nodeSelector `labweaver.io/user-runtime: "true"`。
     - `labweaver-privileged`：handler `labweaver-privileged`，nodeSelector 同上。
     - `labweaver-task`：handler `labweaver-sandbox`，nodeSelector `labweaver.io/runsc-verified: "true"`。
     - 保留 `nvidia`。旧的 `labweaver-sandbox` RuntimeClass 在 M7 删除。
   - kubelet 子 ID 配置不改，沿用默认（见 Assumptions 中的 S2 后备方案）。
2. **Rawfile**：新增 playbook `v3-rawfile.yml`，由 v3-bootstrap 导入。
   - `versions.lock.yml` 新增 `platform_foundation.openebs`：chart `openebs`（repo `https://openebs.github.io/openebs`），版本取执行时最新的 4.6.x 补丁版，记录 tgz 的 sha256，以及 `helm show chart` 注解 `helm.sh/images` 里全部镜像的摘要。
   - 安装到 Namespace `openebs`（PSA privileged）。values：
     - `engines.local.rawfile.enabled=true`；
     - `engines.local.lvm.enabled=false`、`engines.local.zfs.enabled=false`、`engines.replicated.mayastor.enabled=false`；
     - 关闭 hostpath provisioner（键名以锁定 chart 的 `helm show values` 为准；任何非 Rawfile 引擎无法关闭则停止并报告）；
     - Rawfile 存储池 `default`：`path: /var/lib/labweaver/rawfile/`、`reservedCapacity: "30%"`、`reservedCapacityMode: plain`；
     - 节点插件 nodeSelector `labweaver.io/user-runtime: "true"`。
   - StorageClass `lw-rawfile`：provisioner `rawfile.csi.openebs.io`，`volumeBindingMode: WaitForFirstConsumer`，`allowVolumeExpansion: true`，`reclaimPolicy: Delete`，parameters 为 `csi.storage.k8s.io/fstype: ext4`、`thinProvision: "true"`、`formatOptions: "-m 0"`。
   - 不部署 snapshot controller。
   - 监控：ServiceMonitor 抓取 rawfile 指标；PrometheusRule `lw-rawfile`：`rawfile_pool_remaining_capacity_bytes` < 20 GiB 为 warning，< 10 GiB 为 critical；`.158` 根盘可用 < 15% 为 critical。
3. **Kueue**：`v3-bootstrap.yml` 导入 `v3-kueue.yml`，只安装控制器。删除 `v3-kueue.yml` 中的 stage ResourceFlavor/ClusterQueue 渲染、`templates/v3-kueue-stage.yaml.j2` 及其输入变量（这些对象改由 Resource worker 管理，见 M5）。
4. **GPU device plugin**：`roles/gpu_device_plugin` 改为单个 DaemonSet `nvidia-device-plugin`（kube-system）。
   - 镜像 `nvcr.io/nvidia/k8s-device-plugin:v0.17.0`，摘要记入 `versions.lock.yml` 的 `platform_foundation.nvidia_device_plugin`。
   - 结构照搬上游 v0.17.0 helm 模板：
     - init 容器 `config-manager`（`ONESHOT=true`）；
     - sidecar `config-manager`（`ONESHOT=false`、`SEND_SIGNAL=true`、`SIGNAL=1`、`PROCESS_TO_SIGNAL=nvidia-device-plugin`）；
     - 环境变量 `NODE_LABEL=nvidia.com/device-plugin.config`、`CONFIG_FILE_SRCDIR=/available-configs`、`CONFIG_FILE_DST=/config/config.yaml`、`DEFAULT_CONFIG=exclusive`；
     - `shareProcessNamespace: true`，ServiceAccount 可 get/list/watch nodes。
   - 保留 `runtimeClassName: nvidia`、`--device-discovery-strategy=nvml`、`--device-list-strategy=cdi-annotations`；nodeSelector `labweaver.io/gpu-node: "true"`。
   - ConfigMap `nvidia-device-plugin-configs` 预渲染以下键：
     - `exclusive`（`version: v1`）；
     - `time-slice-N`（N ∈ {2,4,8,10,16}），每个为 `sharing.timeSlicing` 的 `renameByDefault: true`、`failRequestsGreaterThanOne: true`、`resources: [{name: nvidia.com/gpu, replicas: N}]`。
   - 迁移步骤：
     1. 给 `.158` 打 `nvidia.com/device-plugin.config=exclusive`；
     2. apply 新 DaemonSet，等待节点 allocatable 出现 `nvidia.com/gpu: 1`；
     3. 删除旧 DaemonSet `nvidia-gpu-device-plugin-{exclusive,shared}`、旧 ConfigMap `...-{exclusive,shared}-config` 和标签 `labweaver.io/gpu-mode`。
   - 该 role 只在两个标签缺失时设置，不再声明对它们的所有权。
5. **node-admin**（写在 `templates/v3-stage-isolation.yaml.j2`）：
   - ClusterRole `lw-node-admin`：nodes `get,list,watch,patch`；pods `list,watch`（需要按节点判断 GPU 占用）。ClusterRoleBinding `lw-<stage>-node-admin` 只为 bootstrap 变量 `labweaver_node_admin_stage`（默认 `dev`）指定的 stage 创建；其余 stage 的 bootstrap 删除自己的该绑定。
   - VAP `lw-node-admin-labels`：当请求者为 `system:serviceaccount:lw-<stage>:resource-worker` 且更新 Node 时，只允许 `labweaver.io/node-group`（值匹配 `^[a-z0-9]([a-z0-9-]{0,30}[a-z0-9])?$`）和 `nvidia.com/device-plugin.config`（值匹配 `^(exclusive|time-slice-(2|4|8|10|16))$`）两个标签变化；spec、taints、annotations 不得改变。
   - ClusterRole `lw-node-reader`（nodes `get,list,watch`）绑定到所有 stage 的 resource-worker。
6. **项目 Pod 准入**（同一模板）：
   - `worker-boundary`：项目 Namespace 的 `enforce` 允许 `baseline` 或 `privileged`；`privileged` 只在 Namespace 带 `labweaver.io/privileged-containers: "true"` 时允许；`warn`/`audit` 固定为 `baseline`。
   - 新增 VAP `lw-<stage>-project-pods`，绑定到带 `labweaver.io/stage=<stage>` 和 `labweaver.io/project-id` 的 Namespace，作用于 Pod CREATE：
     - 放行 KubeVirt 与 CDI 控制器创建的 Pod（写入前先用 `kubectl -n kubevirt` 和 `kubectl -n cdi` 读出 virt-controller 与 cdi-deployment 的 serviceAccountName，按 `system:serviceaccount:<ns>:<sa>` 精确匹配）。
     - 其余 Pod 必须满足：`hostUsers==false`，或 `runtimeClassName=='labweaver-task'`；不使用 host 网络、PID、IPC、hostPath、hostPort；`privileged` 只允许在 `runtimeClassName=='labweaver-privileged'` 且 `hostUsers==false` 时为 true；Localhost seccomp 只允许 `labweaver/user-nested.json`，Localhost AppArmor 只允许 `labweaver-user-nested`；`runtimeClassName` 必须属于 {`labweaver-user`,`labweaver-privileged`,`labweaver-task`}。
7. **Docker Hub 拉取缓存**（部署在 `lw-registry`）：
   - Deployment `docker-mirror`，镜像使用 `versions.lock.yml` 中已锁定的 `docker.io/library/registry:3.0.0@sha256:6c5666b8...`，移到新键 `platform_foundation.docker_mirror`。
   - 配置：`proxy.remoteurl: https://registry-1.docker.io`、`proxy.ttl: 168h`；存储为 PVC `docker-mirror`（100Gi，`lw-nfs-data`，见第 9 项）；环境变量 `HTTPS_PROXY=http://49.52.27.95:7897`，`NO_PROXY` 填集群网段。
   - Service `docker-mirror.lw-registry.svc:5000`，纯 HTTP（只读公共缓存，不带凭据）。
   - CiliumNetworkPolicy：入站只允许来自项目 Namespace 中带 `labweaver.io/docker-mode in (rootless,privileged)` 的 Pod；出站只允许 `49.52.27.95:7897` 和 DNS。
8. **bootstrap 校验**：扩展 `deploy/cluster_bootstrap_checks.py`，检查：三个新 RuntimeClass 及其 selector；两个 worker 上的 seccomp 与 AppArmor 文件；`lw-rawfile`；`lw-nfs-data` 可创建并挂载 1 GiB 测试卷；`.158` 的 `/var/lib/labweaver/data` 为 UUID `e89120dd-a32c-43b1-b6f0-457c30fa0b48` 的挂载点；Kueue 控制器 Ready；device plugin Ready 且 `.158` 的 `nvidia.com/gpu` 为 1；`docker-mirror` Ready。
9. **`.158` 数据盘**（第 11 轮；必须在第 2 项安装 Rawfile 之前执行）：新增 `deploy/ansible/playbooks/v3-data-disk.yml`，由 `v3-bootstrap.yml` 导入，只作用于 `.158`，可重复执行。
   - 前置检查：`blkid` 显示该 UUID 且 `TYPE=ext4`；否则停止并报告。不运行 `mkfs`、`wipefs`、`fdisk`。
   - fstab 增加 `UUID=e89120dd-a32c-43b1-b6f0-457c30fa0b48 /var/lib/labweaver/data ext4 defaults,nofail 0 2`，然后 `mount`。
   - 创建 `/var/lib/labweaver/data/{nfs,rawfile}`；fstab 增加 bind mount `/var/lib/labweaver/data/rawfile /var/lib/labweaver/rawfile none bind,nofail,x-systemd.requires-mounts-for=/var/lib/labweaver/data 0 0`。
   - `/etc/exports.d/labweaver-data.exports`：`/var/lib/labweaver/data/nfs 49.52.27.63(rw,sync,no_subtree_check,no_root_squash) 49.52.27.97(...) 49.52.27.158(...)`（三个节点地址，选项相同），执行 `exportfs -ra`。现有 `/srv/nfs/k8s` 导出和 `nfs-rwx` 卷保持不变。
   - StorageClass `lw-nfs-data`：provisioner `nfs.csi.k8s.io`，`server: 49.52.27.158`、`share: /var/lib/labweaver/data/nfs`，`reclaimPolicy: Delete`、`allowVolumeExpansion: true`。
   - PrometheusRule `lw-data-disk`：`/var/lib/labweaver/data` 可用空间低于 15% 为 warning，低于 5% 为 critical（node-exporter 文件系统指标）。

验收：`cargo xtask cluster bootstrap --stage dev` 通过 verify（环境变量按 `docs/deployment/cluster-v3.md`）。

### M2 运行时与镜像（runtime 包）

1. `rust-toolchain.toml` 增加 `targets = ["x86_64-unknown-linux-musl"]`。
2. **工具箱镜像**：新增 `runtime-images/toolbox/Containerfile`。
   - 构建阶段：使用已锁定的 `rust:1.97.1-alpine3.21`（`versions.lock.yml` 中 `gateway_builder` 的摘要），构建静态 musl 版 `lw-runtime`。
   - 从源码静态构建 bash 5.2 与 tmux 3.5（含 libevent、ncurses）。各源码包的 URL 和 sha256 记入 `versions.lock.yml` 的 `runtime_toolbox.*`。
   - 最终阶段是只含文件的镜像：`/opt/labweaver/bin/{lw-runtime,bash,tmux}` 和 `/opt/labweaver/share/terminfo/x/xterm-256color`。
3. **`lw-runtime` 改动**（`runtime-images/sandbox-runtime/src/`）：
   - 新增子命令 `install-toolbox <dest>`：把上述文件复制到 `dest`，root 所有，0755。
   - `serve` 启动时以 root 执行：
     - 若 `/etc/passwd` 中没有 uid 1000，追加 `sandbox:x:1000:1000::/home/sandbox:/bin/sh`，并在 `/etc/group` 追加 `sandbox:x:1000:`；已存在则沿用其用户名和 home。home 设为 0700、属主 1000:1000。
     - shell 选择：镜像有 `/bin/bash` 就用它，否则用 `/opt/labweaver/bin/bash`。
     - 子进程环境：`PATH` 取 PID1 自身的 `PATH`（即镜像 ENV，为空时用 `/usr/local/bin:/usr/bin:/bin`）后接 `:/opt/labweaver/bin`；`HOME`、`USER`、`LOGNAME` 取解析结果；`LANG=C.UTF-8`；终端加 `TERM=xterm-256color` 和 `TERMINFO_DIRS=/opt/labweaver/share/terminfo`。删除所有写死的 `/home/sandbox`。
   - sudo（环境变量 `LW_SUDO`）：
     - 为 `true` 时，要求 `/usr/bin/sudo` 存在、属 root 且带 setuid 位，然后写 `/etc/sudoers.d/labweaver`（0440，内容 `<用户> ALL=(ALL) NOPASSWD:ALL`）。不满足则以诊断码 `sudo_unavailable` 退出。
     - 为 `false` 时删除该文件。
   - `security.rs`：
     - `root_caps()` 不再设置 `PR_SET_NO_NEW_PRIVS`。
     - `drop_user()` 仅在 `LW_SUDO=false` 且 `LW_DOCKER_MODE=none` 时设置 no_new_privs；`file-helper` 总是设置。
     - `setgroups` 只保留用户的主组。
   - 用户环境变量：启动时一次性读入 `/run/labweaver/env/env.json`（由 Secret 挂载，`{"NAME":"value"}`，同时包含普通 env 与 secret env）并保存在内存；每个用户进程的环境 = 上述基础变量 + 该文件内容。任何值都不写入日志或执行记录。
   - Docker（环境变量 `LW_DOCKER_MODE`）：
     - `rootless`：
       - 写入 `/etc/subuid`、`/etc/subgid`：`<用户>:1:999` 和 `<用户>:1001:64535` 两行。
       - 以 uid 1000 启动 `dockerd-rootless.sh`，环境为 `XDG_RUNTIME_DIR=/run/user/1000`（0700）、`DOCKERD_ROOTLESS_ROOTLESSKIT_NET=slirp4netns`、`DOCKERD_ROOTLESS_ROOTLESSKIT_PORT_DRIVER=builtin`。
       - 参数 `--data-root /var/lib/lw-docker --registry-mirror http://$LW_DOCKER_MIRROR --insecure-registry $LW_DOCKER_MIRROR`。
       - 用户进程加 `DOCKER_HOST=unix:///run/user/1000/docker.sock`。
     - `privileged`：以 root 启动 `dockerd --group <用户主组 gid>`，使用相同的 data-root 和 mirror 参数；用户进程加 `DOCKER_HOST=unix:///var/run/docker.sock`。
     - 两种模式都受监管：退出后按 1s 到 30s 的指数退避重启，日志写 `/var/lib/lw-runtime/dockerd.log`。
   - 新增子命令 `selftest`，输出 JSON `{"user","uid","home","shell":"image|toolbox","sudo":"ok|unavailable","docker":"ok|unavailable","tmux":"ok"}`，各字段判定如下：
     - `sudo=ok`：`/usr/bin/sudo` 属 root 且带 setuid 位。
     - `docker=ok`：PATH 中有 `dockerd`、`dockerd-rootless.sh`、`rootlesskit`、`slirp4netns`，并且 `newuidmap`、`newgidmap` 属 root 且带 setuid 位。
     - `shell`：镜像有 `/bin/bash` 时为 `image`，否则为 `toolbox`。
   - 同步更新 `README.md` 的 Container contract 和 `tests/run_behavior.py`。
4. **基础镜像**：
   - `runtime-images/ubuntu-24.04/Containerfile`：
     - `FROM docker.io/library/ubuntu:24.04@sha256:<锁定>`；apt 源固定为 `https://snapshot.ubuntu.com/ubuntu/<锁定时间戳>`。
     - 安装 `sudo ca-certificates curl git bash tmux python3 python3-venv python3-pip fonts-noto-cjk locales`。
     - 创建 `/opt/venv`（属主 1000:1000），从带 hash 的 `requirements.lock` 安装 numpy、pandas、matplotlib、pillow、openpyxl、scipy、scikit-learn、seaborn、requests、pyarrow、python-docx、reportlab。lock 需按 cp312 manylinux x86_64 重新生成。
     - `ENV PATH=/opt/venv/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin`。镜像自带的 uid 1000 用户 `ubuntu` 直接被 runtime 采用。
   - `runtime-images/ubuntu-24.04-docker/Containerfile`：
     - `ARG BASE`，取上一个镜像的摘要。
     - 从 Docker 官方 apt 源安装锁定版本的 `docker-ce docker-ce-cli containerd.io docker-ce-rootless-extras docker-compose-plugin docker-buildx-plugin`；从 snapshot 源安装 `uidmap slirp4netns iptables fuse-overlayfs`。
     - 安装后执行 `chmod u+s /usr/bin/newuidmap /usr/bin/newgidmap`。原因：Debian/Ubuntu 可能改用文件 capability，而该 xattr 在镜像层中可能丢失。随后断言二者属 root 且带 setuid 位。
   - `runtime-images/cuda-check/Containerfile`：
     - 用 `nvidia/cuda:12.9.1-devel-ubuntu24.04@sha256:<锁定>` 编译 `vector_add.cu`，参数 `-gencode arch=compute_61,code=sm_61 -gencode arch=compute_70,code=sm_70`。程序计算 [1,2]+[3,4]，输出 `4 6`；任何 CUDA 错误都返回非零退出码。
     - 运行时基础镜像为 `nvidia/cuda:12.9.1-runtime-ubuntu24.04@sha256:<锁定>`。
     - 选择 12.9 的原因：CUDA 13 不再支持 Pascal/Volta 的离线编译。
   - `runtime-images/task-io`：新增子命令
     - `oci-from-rootfs <rootfs.tar.xz> <sha256> <out>`：先校验 sha256，再生成单层 linux/amd64 OCI layout。
     - `oci-check <archive> <out>`：接受 docker save 或 OCI tar；要求单一平台 linux/amd64，拒绝 foreign layer 和外部 URL；输出 OCI layout。
5. **构建入口**：`xtask/src/cluster.rs` 的 `COMPONENTS` 删除 `python-data`，按以下顺序加入：`toolbox` → `ubuntu-24.04` → `ubuntu-24.04-docker`（BASE 取上一步的摘要）→ `cuda-check` → `task-io`。删除 `runtime-images/python-data/`，以及所有 `python-data|python_data|python_data_image_digest|profiles\.seed` 引用（含 `container.rs`、`sandbox.rs`、`sandbox-service/src/{main,profiles}.rs`、web、deploy）。

验收：`cargo test -p sandbox-runtime --locked`；`cargo build -p sandbox-runtime --release --target x86_64-unknown-linux-musl`；`cargo xtask cluster build --stage dev` 推送全部镜像；随后执行 Verification 中的 S1–S3 spike。

### M3 Resource 核心（resource 包）

1. **契约**（`crates/contracts/src/resource/platform.rs`）：
   - `ContainerProfile` 改为 `{name, imageId: Uuid, cpu, memory, diskGiB: u32, sudo: bool, dockerMode: DockerMode, gpu: Option<GpuRequest>, nodeGroup: Option<String>, egressPolicy: String, maxTimeoutSeconds: u64}`，删除 `runtimeClass`、`imageDigest`、`egressExtra`。
   - `EgressEndpoint` 删除，所有调用方同步删除。
   - 新增 `enum DockerMode {None, Rootless, Privileged}`（snake_case）和 `GpuRequest {mode: exclusive|time_slice, count: u16}`。时间片要求 `count==1`。
   - `ContainerResourceSpec` 增加 `secretEnv: BTreeMap<String,String>`（只写）；读取时返回 `secretEnvNames: Vec<String>`。
   - `VolumeResourceSpec` 增加 `backing: local|network`，默认 `local`。`local` 使用 `lw-rawfile`，挂载它的容器与 VM 会被调度到同一节点。`network` 使用 `lw-nfs-data`，只有 VM 能挂；容器挂载返回 422 `volume_requires_vm`。
   - 每个 profile 都在 Resource 侧校验，规则与 owner 无关；删除 `api.rs:297-322` 中"Project owner 带 profile 返回 403"的分支，以及 `settings.default_profile`。
2. **Pod 渲染**（`container.rs::render_container`，StatefulSet 名 `r-<id>`）：
   - Pod 级：`hostUsers:false`、`automountServiceAccountToken:false`、`enableServiceLinks:false`；`securityContext.seccompProfile: RuntimeDefault`（rootless 模式由容器级设置覆盖）；`securityContext.sysctls=[{name:"net.ipv4.ping_group_range",value:"0 2147483647"}]`。
   - `runtimeClassName` 用 `labweaver-user`，特权模式用 `labweaver-privileged`。创建资源时读取该 RuntimeClass，把它的 `scheduling.nodeSelector` 合并进 Pod；RuntimeClass 不存在时返回 409 `capability_unavailable`。`AuthorizedProfile` 的 `runtime_class`、`runtime_node_selector` 和 `verify_runtime_class` 改为按这条规则实现，不再从 profile 取值。
   - `nodeSelector` 合并三项：`labweaver.io/user-runtime=true`；指定了 nodeGroup 时加 `labweaver.io/node-group=<g>`；出网策略不是 `none` 时加 `labweaver.io/egress-direct=true`。
   - init 容器 `toolbox`：镜像为 `settings.toolbox_image`，命令 `["/opt/labweaver/bin/lw-runtime","install-toolbox","/toolbox"]`，挂 emptyDir `toolbox` 到 `/toolbox`；runAsUser 0，capabilities drop ALL、add `CHOWN,DAC_OVERRIDE,FOWNER`。删除原有的 `workspace-init`。
   - 主容器 `runtime`：
     - 镜像取目录中的 digest；命令 `["/opt/labweaver/bin/lw-runtime","serve"]`。
     - 挂载：toolbox → `/opt/labweaver`（只读）；PVC 子路径 `workspace` → `/workspace`，`.lw-runtime` → `/var/lib/lw-runtime`，Docker 模式下另挂 `.docker` → `/var/lib/lw-docker`；Secret `r-<id>-env` → `/run/labweaver/env`（只读，0400）。
     - 环境变量：`LW_POD_UID`、`LW_MAX_EXPIRES_AT`、`LW_MAX_TIMEOUT_SECONDS`、`LW_SUDO`、`LW_DOCKER_MODE`、`LW_DOCKER_MIRROR=docker-mirror.lw-registry.svc:5000`。
   - 各模式的 securityContext（所有模式都是 runAsUser 0）：
     - `none`：
       - sudo=true：`allowPrivilegeEscalation:true`；caps drop ALL，add `AUDIT_WRITE,CHOWN,DAC_OVERRIDE,FOWNER,FSETID,KILL,SETGID,SETUID,SETPCAP,SETFCAP,SYS_CHROOT,NET_BIND_SERVICE`。
       - sudo=false：`allowPrivilegeEscalation:false`；caps add `CHOWN,KILL,SETGID,SETUID`。
       - seccomp 与 AppArmor 均为 RuntimeDefault。
     - `rootless`：caps 同 sudo=true 时；`allowPrivilegeEscalation:true`、`procMount: Unmasked`；seccomp Localhost `labweaver/user-nested.json`；AppArmor Localhost `labweaver-user-nested`；limits 加 `devices.kubevirt.io/tun: "1"`。
     - `privileged`：`privileged:true`、`allowPrivilegeEscalation:true`。项目限额 `privilegedContainers=false` 时返回 403 `privileged_not_authorized`；与 GPU 同用返回 422 `gpu_privileged_unsupported`。
   - 资源：cpu、memory 的 requests 等于 limits。`ephemeral-storage` limit 为 10Gi，用于容器可写层：sudo apt 安装的内容写在这里，工作区和 Docker 数据在 PVC 上。GPU：`exclusive` → `nvidia.com/gpu: count`，`time_slice` → `nvidia.com/gpu.shared: 1`。目标节点组里没有节点提供所需模式时返回 409 `capability_unavailable`，不降级。
   - PVC：`storage::workspace_claim` 使用 `settings.workspace_storage_class`（`lw-rawfile`）、RWO，容量为 `diskGiB`。
   - 同步更新 `validate_manifest` 与 `strip_server_defaults`。把 `security_and_labels_are_profile_owned` 改为按三种模式分别断言安全字段（属于安全不变量，保留）；`privilege_inputs_are_rejected` 增加 `hostUsers:true`、`procMount`、`privileged` 三种注入用例。
3. **settings**（`settings.rs`）：
   - 删除 `default_profile`、`volume_storage_class`。
   - 新增设置项：`workspace_storage_class`、`network_volume_storage_class`、`vm_disk_storage_class`、`toolbox_image`、`task_io_image`、`docker_mirror`、`builtin_images: [{name,kind,reference}]`、`project_defaults: ProjectLimits`、`node_admin: bool`、`secret_keyring_ref`。`secret_keyring_ref` 指向 KeyRing 文件，格式与 access-gateway 现用的加密密钥文件相同；`deploy/cluster_service_configs.py` 生成 32 字节随机密钥，写入 stage Secret。
   - 同步修改 `deploy/cluster_service_configs.py` 的渲染与 helm values。
4. **密钥**：
   - 迁移 `migrations/resource/0005_secret_env.sql`：表 `resource.secret_env(resource_id uuid PRIMARY KEY REFERENCES resource.resource_locations, key_id text NOT NULL, payload bytea NOT NULL, created_at timestamptz(3) NOT NULL)`。
   - 用 `auth` crate 的 `KeyRing` 加密，写法照搬 `access-gateway/src/store.rs::{encrypt,decrypt}`，associated data 为 resourceId。
   - operation intent 与幂等摘要中只保存 secret 的名字和 `HMAC-SHA256(key, value)`。
   - worker 在 apply StatefulSet 之前 apply Secret `r-<id>-env`，`env.json` = `env` 与解密后的 `secretEnv` 合并（名字重复时返回 422）。删除资源时删除 Secret 与表中对应行。
   - 名字规则：`^[A-Za-z_][A-Za-z0-9_]{0,63}$`；拒绝 `LW_*`、`LABWEAVER_*`、`LD_*`、`PATH`、`HOME`、`USER`；所有值合计不超过 64 KiB。
5. **Docker 模式出网**：`docker_mode≠none` 的资源，其 CNP 额外允许访问 `toServices` `lw-registry/docker-mirror` 的 TCP 5000；Pod 带标签 `labweaver.io/docker-mode=<mode>`。
6. **出网策略**：
   - 迁移 `0006_egress_policies.sql`：表 `resource.egress_policies(name text PRIMARY KEY, revision bigint NOT NULL, mode text CHECK (mode IN ('public','allowlist','none')), tcp_ports int[] NOT NULL DEFAULT '{80,443}', rules jsonb NOT NULL DEFAULT '[]', description text NOT NULL DEFAULT '', updated_at timestamptz(3) NOT NULL)`。
   - 预置两条策略：`public-web`（public，端口 80/443）和 `offline`（none）。
   - 编译规则（`network::sandbox_policy` 改为按策略生成，删除 `egress_extra` 路径）。三种模式都允许 DNS 和 `platform_endpoints`：
     - `public`：`toCIDRSet 0.0.0.0/0`，减去 `excluded_cidrs`，开放 `tcp_ports`；
     - `allowlist`：rules 为 `[{fqdn|cidr, ports:[u16]}]`；fqdn 规则编译为 `toFQDNs matchName` 加 DNS 规则 `rules.dns: [{matchPattern:"*"}]`；cidr 必须为公网，不得与 excluded 重叠，否则返回 422 `cidr_excluded`；
     - `none`：除 DNS 和平台端点外不允许任何出网。
   - 校验：名字为 DNS label；端口在 1–65535；最多 64 条规则。
   - API：
     - `GET /api/v1/egress-policies`：成员可读，只返回 name/mode/description。
     - `GET/POST/PATCH/DELETE /api/v1/admin/egress-policies[/{name}]`：platform_admin；PATCH 需要 If-Match；被 profile 或资源引用时 DELETE 返回 409，并附引用列表。
   - 每个资源记录 `egress_policy`（策略名）和 `egress_policy_revision`。策略 PATCH 后，worker 逐个重编译引用该策略的 CNP 并更新 revision。admin GET 返回 `affectedResources` 计数。
7. **镜像目录**：
   - 迁移 `0007_images.sql`：表 `resource.images(id uuid PK, name text, kind text CHECK (kind IN ('container','vm_disk')), source jsonb, project_id uuid NULL, digest text, data_source jsonb, status text CHECK (status IN ('importing','verifying','ready','failed','disabled')), capabilities jsonb, size_bytes bigint, failure jsonb, created_by jsonb, created_at, revision)`。`project_id` 为 NULL 表示全局镜像。
   - source 有四种：`{harbor:{reference}}`；`{upload:{format: docker_archive|oci_archive|qcow2|raw}}`，先返回预签名 PUT URL，客户端上传后调 `/complete`；`{lxc:{product,version}}`，取 simplestreams 的 `ubuntu:noble:amd64:cloud` 这类条目；`{builtin:{name}}`，worker 启动时按 `settings.builtin_images` 种入。
   - 导入流程（作为 import operation 执行）：
     - harbor：`images::verify_oci_manifest`，要求 linux/amd64。
     - upload 或 lxc 来源的容器镜像：
      - 在 Namespace `lw-<stage>-images` 起一个不入队的 Job：`runtimeClassName: labweaver-task`，nodeSelector 加 `labweaver.io/egress-direct=true`，不带 `kueue.x-k8s.io/queue-name`（因此不受 Kueue 管理）。Job 运行 `lw-task-io oci-from-rootfs|oci-check`。upload 来源从 Resource 签发的 S3 GET 地址读取；lxc 来源直接下载 `https://images.linuxcontainers.org/<path>`，并按索引中的 sha256 校验。生成的 OCI layout 写到 Resource 签发的 S3 staging PUT 地址。
      - worker 再用 `images/registry.rs::publish_oci_digest` 推送到 `harbor…/labweaver/catalog/<imageId>`。registry 凭据不进入 Job。
    - vm_disk：
      - 用同样的 Job 把 qcow2/raw（upload 来源，或 lxc 的 `disk.qcow2`）放进 S3 staging，并运行 `lw-task-io verify-disk`。
      - 校验通过后，以 Resource 签发的 S3 GET 地址作为 CDI `http` source，导入到 `lw-<stage>-images` 的 DataVolume `img-<id>`，再发布同名 DataSource。
      - 如果 CDI importer Pod 被 baseline 拒绝，把 `lw-<stage>-images` 改为 privileged PSA（该 Namespace 只运行平台 Job 和 CDI Pod）。
   - lxc 目录：`GET /api/v1/admin/images/lxc-catalog?kind=container|vm_disk`。Resource 读取 `https://images.linuxcontainers.org/streams/v1/images.json` 并缓存 1 小时，只列出 amd64 产品，返回 `[{product, os, release, variant, latestVersion, size, sha256}]`；`kind=vm_disk` 时只返回含 `disk.qcow2` 的版本。
   - 验证：
     - 容器镜像：在 `lw-<stage>-images` 用 `labweaver-user` 起一次性 Pod（`hostUsers:false`，无出网，带 toolbox init 容器），运行 `/opt/labweaver/bin/lw-runtime selftest`，结果写入 capabilities。
     - VM 磁盘：以 CDI 导入成功为准。
     - 任何一步失败都标记为 `failed`，保留可读的失败原因。
   - Namespace `lw-<stage>-images`：由 bootstrap 的 stage action 创建，PSA baseline，带标签 `labweaver.io/stage`；RoleBinding 把 `lw-resource-project` 绑给 resource-worker；CNP 只允许出网到 `platform_endpoints` 和 `images.linuxcontainers.org:443`。
   - API：
     - `GET /api/v1/images`：成员只看 ready 状态的全局镜像和本项目镜像。
     - `GET/POST/PATCH/DELETE /api/v1/admin/images[/{id}]`；`POST /api/v1/admin/images/{id}/complete`。被 profile、模板或资源引用时 DELETE 返回 409。
   - profile 校验：`sudo=true` 要求镜像 capabilities 中 `sudo=ok`；`dockerMode≠none` 要求 `docker=ok`。不满足时返回 422 `image_capability_missing`。
8. **节点与 GPU**：
   - `GET /api/v1/admin/nodes`：返回 `[{name, nodeGroup, ready, cpu:{allocatable,requested}, memory:{allocatable,requested}, rawfile:{remainingBytes}, egressDirect, gpu:[{model, mode: exclusive|time_slice|vm_passthrough, config, allocatable, allocated, holders:[{stage, namespace, pod, resourceId?}]}], adminStage}]`。`rawfile.remainingBytes` 从 Prometheus 指标 `rawfile_pool_remaining_capacity_bytes` 读取（通过 `settings.prometheus_base`）；没有样本时为 null，页面显示"不可用"。
   - `PATCH /api/v1/admin/nodes/{name}`，body `{nodeGroup?, gpuConfig?: "exclusive"|"time-slice-N"}`，需要 If-Match（Node resourceVersion）：
     - 只有 `settings.node_admin=true` 的 stage 可写，其他 stage 返回 409 `node_admin_elsewhere` 并说明哪个 stage 持有。
     - 改 gpuConfig 时，若任一 stage 有 Pod 请求 `nvidia.com/gpu*` 运行在该节点，返回 409 `gpu_in_use` 并列出占用者。
     - vfio 直通节点返回 422 `gpu_mode_fixed`。
     - 操作写入 `resource.admin_operations`（迁移 `0008_admin_operations.sql`：`id, kind, target, actor, body, status, failure, created_at`）。
   - `GET /api/v1/node-groups`：成员可读，返回 `[{name, nodes, gpu:[{model,mode,allocatable}]}]`。
   - 节点分组的 VM、容器、任务都通过 nodeSelector `labweaver.io/node-group` 调度。
9. **项目限额**：
   - 迁移 `0009_project_limits.sql`：表 `resource.project_limits(project_id PK, cpu, memory, storage_gib, gpu, vm_count, privileged_containers bool, revision)`；没有行时使用 `settings.project_defaults`。
   - 管理员读写 `GET/PUT /api/v1/admin/project-limits/{projectId}`，成员只读 `GET /api/v1/project-limits/{projectId}`。不放在 `/api/v1/projects/...` 下，因为该前缀由 Gateway 转发到 Supervisor。
   - `network::project_objects` 的 ResourceQuota 增加 `requests.nvidia.com/gpu`、`requests.nvidia.com/gpu.shared`、`requests.ephemeral-storage`；`privileged_containers` 决定 Namespace 的 PSA enforce 级别与 `labweaver.io/privileged-containers` 标签。
10. **错误码**统一放在 `diagnosticCode`：`capability_unavailable`、`image_capability_missing`、`privileged_not_authorized`、`gpu_privileged_unsupported`、`gpu_in_use`、`gpu_mode_fixed`、`node_admin_elsewhere`、`policy_in_use`、`cidr_excluded`、`volume_requires_vm`、`placement_conflict`、`egress_unavailable`、`sudo_unavailable`。

验收：`cargo test -p resource-service --locked` 与 `cargo clippy -p resource-service --all-targets -- -D warnings` 通过；部署 dev 后执行 Verification 的 S1–S4 和 V0-1..V0-4。

### M4 VM、控制台与 SSH 隧道（resource + gateway 包）

1. **VM kind**：
   - 契约 `VmResourceSpec {imageId, cpu: u32, memory, systemDiskGiB, firmware?: bios|uefi, dataVolumes:[{resourceId,name,readOnly}], sharedDirectories:[{resourceId,mountPath}], interfaces:[{name,networkId?}], sshAuthorizedKeys:[String], gpu?: {mode: vm_passthrough, count: 1}, nodeGroup?, egressPolicy, start: bool}`。
   - 映射到 `kubevirt::{VmSpec,VmBindings,VmPlan}`：`image_template_id` 改为目录 imageId，`data_source_*` 取 `resource.images.data_source`；系统盘使用 `settings.vm_disk_storage_class`（`lw-nfs-data`），从 `lw-<stage>-images` 中的 DataSource 克隆；GPU 走 `gpu::allocation` 生成 `devices.hostDevices`（`nvidia.com/Tesla_V100`）。
   - 挂载 `backing: local` 卷的 VM，nodeSelector 加 `kubernetes.io/hostname=<PV 所在节点>`（从已绑定 PV 的 `spec.nodeAffinity` 读取）。
   - `project_limits.vm_count` 超限返回 409 `quota_exceeded`。
   - virtiofs：若 VMI 因 feature gate 被拒，在 kubevirt role 新增列表变量 `kubevirt_feature_gates`，渲染到 CR `spec.configuration.developerConfiguration.featureGates`，只加入报错中给出的那个 gate。
   - Namespace `lw-<stage>-images`（M3.7 已创建）存放镜像的 DataVolume 和 DataSource。`lw-resource-project` 需要增加以下权限：
     - `cdi.kubevirt.io` 的 datasources 读写；
     - `datavolumes/source create`（跨 Namespace 克隆需要）；
     - `subresources.kubevirt.io` 的 `virtualmachineinstances/{vnc,console,portforward}` `get`。apply 后用 `kubectl auth can-i --as=system:serviceaccount:lw-dev:resource-worker` 核对；如果还需要 update，一并补上。
   - `api.rs`：`:274` 放行 vm/task/network；`:494` 允许 vm 的 start/stop/manifest；`:704` 对非 container 返回 409 `execution_unsupported`。
   - `worker.rs`：create 流程为项目对象 → DataVolume → VM（Halted）→ start=true 时 `VmClient::set_running(true)`；start/stop 调 `set_running`；delete 走 `advance_delete`。
   - `controllers.rs`：按项目 Namespace 增加对 VirtualMachine、VirtualMachineInstance、DataVolume 的 watch。状态投影：VM `printableStatus`、VMI phase 和 IP。
2. **控制台**：
   - 迁移 `0010_console_kind.sql`：`resource.terminals` 增加 `kind text NOT NULL DEFAULT 'shell' CHECK (kind IN ('shell','vnc','serial'))`，`tmux_session` 改为可空。
   - Resource 新增 `POST /api/v1/resources/{id}/consoles {kind: vnc|serial}`，返回 `{consoleId, connectUrl:"/connect/consoles/<id>"}`；内部接口 `/internal/v1/consoles/{id}/authorize` 和 `/internal/v1/consoles/{id}/stream`（WS，桥接 VMI 的 `vnc` 或 `console` 子资源）。owner/editor 可用，viewer 返回 403；每 60 秒重新授权。
   - Gateway 复制 `terminal.rs::{handoff,connect}` 为 `console.rs`：`POST /api/v1/consoles/{id}/connect`、`GET /connect/consoles/{id}`，二进制帧原样转发。
3. **SSH 隧道**：
   - 迁移 `0011_tunnels.sql`：表 `resource.tunnels(id uuid PK, resource_id, actor jsonb, ticket_sha256 text, expires_at, consumed_at)`。
   - Resource `POST /api/v1/resources/{id}/tunnels {port: 22}`（V0 只允许 22），返回 `{tunnelId, ticket, connectUrl:"/connect/tunnels/<id>", expiresAt}`。ticket 为 32 字节随机值的 base64url，30 秒内一次有效。内部 stream 接口桥接 VMI 的 `portforward/22/tcp`。
   - Gateway `GET /connect/tunnels/{id}`：要求 `Authorization: Bearer <用户 token>`（audience `labweaver-api`）和请求头 `X-Labweaver-Tunnel-Ticket`。按 `config.route("/api/v1/tunnels")` 找到 Resource，经其授权后转发二进制 WS。此路径不使用 Cookie。
   - CLI：`lw vm tunnel <id>` 把 stdin/stdout 接到 WS；`lw vm ssh <id> [-- ssh 参数]` 以 `ProxyCommand=lw vm tunnel <id>` 调用 ssh。加在 `examples/sandbox-client/` 现有 CLI 中，先读其 README 与入口，按现有命令结构实现。

### M5 任务、队列与附属网络（resource 包）

1. **Task kind**：
   - 契约 `TaskResourceSpec {imageId, argv, env, cpu, memory, gpu?: {mode: exclusive|time_slice, count}, timeoutSeconds (1..=86400), inputArtifacts:[{artifactId,path}], outputPaths:[String], nodeGroup?, egressPolicy, class: batch|build}`，映射到 `task::TaskSpec`。公开 DTO 不暴露 `evaluation`（仅供 V1 Experiment 内部路径使用）。
   - `TaskPlan::render`：`runtimeClassName: labweaver-task`；nodeSelector 包含 `labweaver.io/runsc-verified=true` 与节点组；GPU 请求 `nvidia.com/gpu` 或 `nvidia.com/gpu.shared`，并加 `labweaver.io/gpu-node=true`。
   - build 类：删除 `task.rs:607-612` 中的 `Unconfined`。改为在 gVisor 内运行 rootful buildkitd（`versions.lock.yml` 新增与 `buildkit_rootless` 同版本 v0.31.1 的 rootful 镜像，参数 `--oci-worker-no-process-sandbox`）。产物推送到 `harbor…/labweaver/projects/<projectId>/<name>`，登记为项目镜像（`resource.images.project_id`）并走 selftest 验证。
   - 取消：task 的 `POST /api/v1/resources/{id}/stop` 等同取消，调用 `TaskClient::advance_cancel`，phase 变为 Cancelled。
   - 新增 `GET /api/v1/resources/{id}/logs?tailLines=N`（text/plain，viewer 可读）；项目 Role 加 `pods/log get`。输出经 `output_receipts` 发布为工件，用现有 `GET /api/v1/resources/{id}/artifacts` 列出。
   - 增加对 Job、Workload 的 watch。
2. **Kueue 对象由 Resource 管理**：
   - 迁移 `0012_queue_quotas.sql`：表 `resource.queue_quotas(node_group text PK, cpu text, memory text, gpu int, gpu_shared int, revision)`，种子 `general` = `16`、`64Gi`、0、0。
   - stage leader 的 worker 负责收敛以下对象：
     - ResourceFlavor `lw-<stage>-<group>`，nodeLabels 为 `labweaver.io/node-group=<group>` 与 `labweaver.io/runsc-verified=true`；
    - ClusterQueue `lw-<stage>-tasks`：
      - `namespaceSelector: {matchLabels: {labweaver.io/stage: <stage>}}`，防止其他 stage 的 LocalQueue 使用它；
      - 一个 resourceGroup 覆盖 `cpu, memory, nvidia.com/gpu, nvidia.com/gpu.shared`，每个节点组一个 flavor，nominalQuota 取自上表；
      - `queueingStrategy: BestEffortFIFO`，不设 cohort；
     - 每个项目 Namespace 的 LocalQueue `tasks`（由 `network::project_objects` 调用 `project_local_queue` 创建）。
   - API：`GET /api/v1/admin/queues` 返回配额、各 flavor 用量和工作负载 `[{resourceId, project, phase, reason}]`；`PUT /api/v1/admin/queues/{nodeGroup}` 需要 If-Match。
   - 核对 `lw-<stage>-worker-bootstrap` ClusterRole 对 clusterqueues、resourceflavors 是否有 create/update/patch，缺少则补上。
3. **附属网络**：
   - 按 `docs/deployment/cluster-v3.md` Step 12 运行 `v3-attached-networks.yml`：先在 `.97` 做 canary，再到 `.158`；确认 Cilium 状态和现有 Pod 连通性不变。
   - 契约 `NetworkResourceSpec = {subnet:{cidr, gateway?, dns?, routes?}} | {link:{endpoints:[{resourceId,interfaceName};2]}}`，用 `attached_network::{compile_project, compile_link, apply_step, delete_observed, persist}` 实现。
   - `ContainerResourceSpec.interfaces:[{name,networkId}]` 渲染为 Multus 注解；VM 走 `VmInterface.network_id`。增加对 NAD、Subnet、Vpc 的 watch。
   - 沿用 `attached_network.rs` 的编译语义；V0 不给附属子网加 NAT 或出网。

### M6 Sandbox、路由、CLI 与页面（sandbox、gateway、web 包）

1. **Sandbox profile**：
   - `crates/contracts/src/sandbox.rs` 的 `SandboxProfile` 改为 `{name, revision, imageId, cpu, memory, diskGiB, sudo, dockerMode, gpu?, nodeGroup?, egressPolicy, maxTimeoutSeconds, idleDefaultSeconds, idleMaxSeconds, lifetimeDefaultSeconds, lifetimeMaxSeconds, maxActivePerSubject, enabled}`；删除 `runtime_class`、`image_digest`、`egress_extra` 和 `:65` 的硬编码检查。
   - 新建或修改 profile 时，先调用 Resource 新增的内部接口 `POST /internal/v1/container-profiles/validate`（服务 JWT；做 M3 中的 profile、镜像能力、策略存在性与 GPU 模式可用性校验），把返回的 422/409 原样转给调用方。
   - 迁移 `migrations/sandbox/0003_profiles_v2.sql`：按新结构重建 `profiles`/`profile_versions`，丢弃旧行（旧沙箱的清理见 M7.1）。
   - 启动时按 `settings.builtin_profiles` 补种（已存在则跳过）：
     - `ubuntu-24.04`：builtin 镜像 `ubuntu-24.04`，1 CPU、2Gi、5 GiB，sudo=true，dockerMode=none，出网 `public-web`；
     - `ubuntu-24.04-docker`：builtin 镜像 `ubuntu-24.04-docker`，2 CPU、4Gi、20 GiB，sudo=true，dockerMode=rootless，出网 `public-web`。
     - 两个 profile 的其余时限沿用现有值。imageId 通过 Resource 新增的内部接口 `GET /internal/v1/images/builtin/{name}` 解析（服务 JWT，只允许 sandbox 服务 client 调用）；解析不到时 readiness 失败。删除 `python_data_image_digest` 和 `profiles.seed`。
   - `CreateSandbox` 增加 `env`、`secretEnv`，规则同 M3.4。
     - `store.rs:276` 改为先构造类型化的 `contracts::resource::CreateResource` 再序列化，借此修正 `diskGiB`。
     - 幂等摘要中，secretEnv 的值替换为它的 HMAC-SHA256。密钥来自 sandbox 新增设置 `idempotency_hmac_key_ref` 所指的文件（32 字节随机值，由 `deploy/cluster_service_configs.py` 生成）。
     - MCP 工具 `sandbox_create` 增加同名参数。
   - 用量 API：
     - `GET /api/v1/admin/sandbox-usage?from&to&groupBy=consumer|project|subject|profile&format=json|csv`（admin）；
     - `GET /api/v1/sandbox-usage?from&to&groupBy=subject|project`（只返回调用方 consumer 自己的数据）。
     - 字段 `{key, sessions, executions, sessionSeconds}`，其中 `sessionSeconds = Σ(min(coalesce(deleted_at, now), to) − max(created_at, from))`，只计重叠部分。
2. **Gateway 路由**（helm values 中 access-gateway 的 routes，匹配规则见 `access-gateway/src/config.rs::route`）：
   - 转发到 Resource：`/api/v1/egress-policies`、`/api/v1/admin/egress-policies`、`/api/v1/images`、`/api/v1/admin/images`、`/api/v1/admin/nodes`、`/api/v1/node-groups`、`/api/v1/admin/queues`、`/api/v1/project-limits`、`/api/v1/admin/project-limits`、`/api/v1/consoles`、`/api/v1/tunnels`。
   - 转发到 Sandbox：`/api/v1/admin/sandbox-usage`、`/api/v1/sandbox-usage`。
3. **CLI**（`examples/sandbox-client`，默认输出 JSON）：
   - `lw sandbox create --profile <p> --env K=V --secret-env K=@file`
   - `lw vm list|create|start|stop|delete|ssh|tunnel`
   - `lw task create|get|logs|cancel`
   - `lw images list`
4. **契约登记**：新 DTO 与路由加到 `crates/contracts/src/resource_catalog.rs` 和 sandbox 的 catalog；合并后由主代理统一生成 SDK。
5. **Supervisor 页面**：
   - `web/src/utils/navigation.ts` 新增条目 `supervisor-nodes`（节点与 GPU）、`supervisor-images`、`supervisor-network`、`supervisor-vms`、`supervisor-queues`、`supervisor-usage`；`supervisor-sandbox-profiles` 的标题改为"运行规格"。`router/index.ts` 的 `ITEM_VIEWS` 同步。
   - 页面模式照 `ClientAdminView.vue`（DataTable、表单、ConfirmDialog、OperationTracker、`utils/*` 纯函数校验）。
   - 节点与 GPU：
     - 节点卡片显示分组、CPU 与内存占用条、Rawfile 剩余、直连出网徽标，以及 GPU 行（型号、模式、已分配/可分配、占用者）。
     - "改分组"对话框。
     - "切换 GPU 模式"对话框：选择独占或时间片副本数（2/4/8/10/16）；说明影响（资源名切换、时间片无显存隔离）；有占用者时禁用确认按钮并列出占用者。
     - 非 node-admin stage 只读，并显示持有切换权限的 stage。
   - 镜像：
     - 容器镜像与 VM 磁盘两个 tab。
     - 添加向导支持三种来源：Harbor 引用；文件上传（带进度）；lxc-images 目录浏览（服务端代理 simplestreams 索引，`GET /api/v1/admin/images/lxc-catalog?kind=container|vm_disk` 返回 `[{product, os, release, variant, latestVersion, size}]`）。
     - 列表显示状态、能力标签、引用数；删除被引用的镜像时显示 409 返回的引用列表。
   - 网络：出网策略表单（模式、端口、规则；FQDN、CIDR、端口行内校验；保存前显示 affectedResources）；附属网络只读列表，可删除。
   - 运行规格：
     - 镜像下拉只列 ready 的容器镜像并显示其能力；CPU、内存、磁盘、sudo 开关。
     - Docker 模式：无、rootless、特权；选特权时显示风险说明"只有授权项目可用"。
     - GPU（无、独占、时间片，并显示可用节点组）、节点组、出网策略、时限、每用户并发。
   - VM：全平台 VM 表（状态、节点、GPU、项目），可停止、删除、打开控制台。
   - 队列：按节点组编辑配额；工作负载表（排队原因、取消）。
   - 项目：在现有 `ProjectAdminView.vue` 增加"配额"tab（CPU、内存、存储、GPU、VM 数、允许特权容器）。
   - 用量：Sandbox 用量，可按分组和时间范围查询并下载 CSV；Resource 用量 tab 在 M8 加入。
6. **项目门户页面**：新 scenario `resources`，`deployedIn: ['sandbox','full']`，projectScoped。
   - VM：
     - 列表与创建表单（镜像、CPU、内存、磁盘、SSH 公钥、网络接口、节点组、出网策略；GPU 直通开关只在可用时显示）。
     - 详情页：启停与删除；VNC tab 使用现有 `NoVncConsole.vue`；串口 tab 使用 `XtermConsole.vue`；展示 `lw vm ssh` 用法。
   - 网络：用 `@vue-flow/core@1.48.2` 编辑拓扑（节点为容器或 VM，边为 link），提供子网创建表单；提交前显示 diff，列出需要重启的资源。
   - 任务：创建表单；详情显示阶段、排队原因、日志、工件，可取消。
   - Sandbox 创建页增加 env 与 secretEnv 编辑器：secret 输入框掩码显示，详情只显示名字。
7. **前端测试**：每个新页面一个 Vitest spec（参照 `web/tests/clientAdmin.spec.ts`），覆盖校验错误、409 展示，以及 GPU 切换在有占用者时禁用确认按钮。
8. **文档**：
   - `docs/usage.md` 增加用户章节（Sandbox env 与 Docker、VM、网络、任务）和管理员章节（节点与 GPU、镜像、出网策略、运行规格、队列、配额、用量）。
   - `docs/deployment/cluster-v3.md` 增加 M1 组件、node-admin 移交步骤、Rawfile 容量与告警、GPU 切换和残余风险。

### M7 V0 部署与提升（cluster 包 + 主代理）

1. **dev 验证数据一次性重置**（只针对 dev；test 尚无业务数据，prod 新建）。原因：旧 profile、会话快照与新契约不兼容，且这些数据都是验证数据。步骤：
   1. 用 `helm -n lw-dev get manifest labweaver` 列出 Deployment，全部 scale 到 0。
   2. 带 UID precondition 删除所有 `lw-dev-p-*` Namespace，等待其消失。
   3. 用 CNPG 生成的 superuser Secret（`kubectl -n lw-dev get secret -l cnpg.io/cluster=business-db`）连接 `business-db`，执行 `TRUNCATE sandbox.sessions, sandbox.external_bindings, sandbox.execution_bindings, sandbox.artifact_bindings, sandbox.concurrency_locks, sandbox.operations, sandbox.profiles, sandbox.profile_versions, resource.resource_locations, resource.operations CASCADE`，并清空 sandbox、resource 两个 schema 的 `mutation_receipts`。表名在执行时对照 `migrations/{sandbox,resource}/*.sql` 核对。保留 `platform.*` 与 `resource.clusters`。
   4. 用受保护输入中的 S3 凭据，以 `mc rm --recursive --force` 清空 dev 的 `artifacts` 桶。
2. **dev**：
   - `cargo xtask cluster build --stage dev`，然后 `cargo xtask cluster apply --stage dev --features sandbox`。
   - 运行 `cargo xtask cluster test --stage dev --suite <s>`，s 依次为 contracts、sandbox、vm、gpu、network、web。`containers/cluster-tests.py` 中 `vm|gpu|network` 必须改为只运行对应的 `cluster_*` 测试目标（每个 suite 新增独立的集成测试文件，例如 `services/resource-service/tests/cluster_vm.rs`），并拒绝空运行。
   - 依次执行：`deploy/cluster-cli-verify.py`（扩展覆盖 `lw vm ssh`、`lw task`、`--env/--secret-env`）、Verification 中的全部 S 与 V0 场景、浏览器走查。
3. **test**：`cargo xtask cluster promote --from dev --to test --features sandbox`，重跑上述 suite 与 V0 场景中不涉及 GPU 模式切换的部分。
4. **prod**：
   1. 用 `labweaver_node_admin_stage=prod` 执行 `cargo xtask cluster bootstrap --stage prod`。
   2. 用同一变量重跑 dev 与 test 的 bootstrap，使它们撤销自己的 node-admin 绑定并渲染 `node_admin=false`。
   3. `cargo xtask cluster promote --from test --to prod --features sandbox`。
   4. `cargo xtask cluster smoke --stage prod`。`containers/cluster-smoke.py` 扩展为依次执行：沙箱执行并下载工件、rootless `docker run hello-world`、一个 CPU 任务、VM 创建/启动/停止/删除。prod 不做 GPU 切换验收（dev/test 已验证）。
5. 三个 stage 都运行新版本后，删除旧 RuntimeClass `labweaver-sandbox`，以及代码与部署中对它的全部引用。
6. **pi MCP 验收**（在 dev 上进行，客户端运行于 `.63` 宿主）：
   - 在 `~/.local/share/labweaver/pi-acceptance/` 安装 Node 22.19.0（tar.xz sha256 `c0649af18e6a24f6fe5535a3e86b341dd49a8e71117c8b68bde973ef834f16f2`）和 `npm install --ignore-scripts @earendil-works/pi-coding-agent@1.5.2`。
   - 按 pi MCP 文档（https://pi.dev/docs/latest/mcp ，配置格式执行时核对）把 `/mcp/sandbox` 配为 Streamable HTTP 服务器，使用 consumer 的 client credentials 取得 Bearer。
   - 模型配置为 OpenAI 兼容 `http://127.0.0.1:8080/v1` 的 `Qwen-3.8-Flash-Next`；`STRATA_API_KEY` 由 `sudo` 从 `/etc/strata/api-key.env` 读入进程环境，不写入文件或日志。

### M8 平台基础：账号、组织、合规与通知（supervisor、gateway、web、cluster 包）

依赖 M7 完成。Supervisor 新增迁移 `migrations/platform/0003_accounts_orgs.sql` 起；Keycloak realm 配置由 `deploy/cluster-bootstrap.py` 的 identity action 维护，不在页面里手改。

1. **Keycloak**（每个 stage realm）：
   - Supervisor 管理 client `labweaver-supervisor-admin` 的服务账户增加 realm-management 角色 `manage-users`、`view-events`（目录 client `labweaver-supervisor-directory` 仍只有 `view-users`）；不授予 `manage-identity-providers`，统一认证 IdP 与 mapper 由 bootstrap 维护。
   - 事件：开启 `eventsEnabled` 和 `adminEventsEnabled`，`eventsExpiration` 365 天，`enabledEventTypes` 至少含 LOGIN、LOGIN_ERROR、LOGOUT、UPDATE_PASSWORD。开启 `bruteForceProtected`（failureFactor 10，最长锁定 15 分钟）。密码策略 `length(10) and notUsername`。
   - SMTP：bootstrap 变量 `smtp_{host,port,from,username}` 和受保护口令存在时，写入 realm `smtpServer`，并开启 `resetPasswordAllowed`。dev/test 在 stage Namespace 部署 Mailpit（镜像按 digest 锁入 `versions.lock.yml`）作为 SMTP，验收读取其 API 确认送达。
   - 统一认证：dev/test 新建 realm `lw-<stage>-campus-mock`（client `campus-broker`，测试用户带 `studentNumber`、`department`、`staffType` 属性），并在 `lw-<stage>` 中配置 OIDC IdP `campus`：`studentNumber` 作为用户名，`department`、`staffType` 导入为用户属性，mapper syncMode 为 IMPORT。生产 IdP 的 issuer、client 凭据和属性名是部署输入，未提供时不创建。
   - 新增 client `labweaver-pat`：public，PKCE S256，只允许 `offline_access`，带 `labweaver-api` audience mapper。realm 开启 `offlineSessionMaxLifespanEnabled`，该 client 的 offline session 最长 90 天。
2. **账号**：表 `platform.accounts(issuer, subject, username, display_name, email, status active|disabled, disabled_at, retain_until, last_login_at, created_by)`，Supervisor 首次见到某个 token 时补建。
   - `POST /api/v1/admin/accounts` 建单个账号；`POST /api/v1/admin/accounts/import` 导入 CSV（学号或工号, 姓名, 邮箱, 角色 student|teacher；最多 2000 行，返回逐行结果）。在 Keycloak 建用户并设 required action `UPDATE_PASSWORD`。有 SMTP 时发送 `execute-actions-email`；否则生成一次性临时密码，只在响应中出现一次。
   - `POST /api/v1/admin/accounts/{id}/reset-password|disable|enable`；`POST /api/v1/admin/accounts/disable` 按 CSV 批量停用。
   - 停用由持久命令表 `platform.account_commands` 驱动，worker 幂等推进：
     1. Keycloak 设 `enabled=false`，登出全部会话（含 offline）。
     2. 调 Resource `POST /internal/v1/subjects/offboard {issuer, subject}`：停止该用户为唯一 owner 的项目及其课程环境中的运行资源，删除其 Headscale 设备（M10）。
     3. 移除其在其他项目中的成员资格。
     4. 该用户为唯一 owner 的项目、为唯一教师的课程标记 `retain_until = now + 90 天`。到期前 14 天通知管理员（有 SMTP 时同时发邮件给本人）；到期后删除，项目由 Supervisor 发起删除，课程由 Experiment 删除。
   - 教师角色为 realm 角色 `teacher`：CSV 由角色列设置；统一认证用户首次登录时，Supervisor 按站点设置 `teacher_claim_values` 匹配 `staffType` 属性授予，只在首次建档时执行，之后以管理员修改为准。
   - `GET /api/v1/admin/accounts?inactiveDays=180` 列出长期未登录账号；`last_login_at` 由第 6 项同步的 LOGIN 事件更新。
3. **组织**：
   - 表：`platform.organizations(id, parent_id NULL, name, kind college|group, revision)`（深度最多 2）；`platform.organization_members(org_id, issuer, subject)`；`platform.organization_admins(org_id, issuer, subject)`；`platform.org_assignment_rules(attribute, value, org_id)`。
   - `platform.projects` 增加 `organization_id NULL`（NULL 表示平台直属）、`hidden bool`（课程学生项目）和 `dns_label text UNIQUE`（创建时由名称生成小写 ASCII 标签，冲突加短 ID）。
   - 管理接口 `/api/v1/admin/organizations[...]`（platform_admin）：维护组织、成员、组织管理员，CSV 导入（学号/工号, 组织）。首次登录按 `department` 属性匹配规则自动加入学院。
   - 创建项目时 `organizationId` 必须是调用者所属组织之一，或为空。Supervisor 先建 `provisioning` 状态的项目，再调用 Resource 从组织池占用默认配额（M9）；Resource 拒绝时删除该项目并返回 409 `organization_pool_exhausted`。
   - 项目查询返回调用者的有效权限 `access {role, viaOrganizationAdmin}`。组织管理员对本组织（含下级）项目的权限为 `org_admin`：Resource 和 Experiment 据此允许查看、停止资源、打开终端/VNC/文件，不允许修改成员或删除。
   - 内部 `GET /internal/v1/access-snapshot?since=<revision>`：返回有变化的项目成员、组织管理员、SSH 公钥、账号状态，以及全局 `revision`（这些数据变化时在同一事务内递增）。Resource worker 每 15 秒拉取一次。
4. **使用规范与个人信息说明**：
   - 表 `platform.policy_documents(kind terms|privacy, version, body, published_at, published_by)`、`platform.policy_acceptances(issuer, subject, kind, version, accepted_at)`。
   - `GET /api/v1/policies/current`、`POST /api/v1/policies/accept`；管理员在 `/api/v1/admin/policies` 发布新版本。
   - Gateway 对所有用户身份（浏览器会话、个人访问令牌、设备登录）的 `/api/v1/*` 检查已接受最新版本：经 Supervisor 内部接口查询，缓存 60 秒；未接受返回 403 `consent_required`。`/api/v1/policies/*`、`/api/v1/me` 和登出不检查。服务 client 及外部应用代表的终端用户不检查，由应用方负责，手册写明。
5. **通知**：
   - 表 `platform.notifications(id, recipient issuer/subject, kind, title, body, link, dedupe_key UNIQUE, created_at, read_at)`、`platform.email_outbox(notification_id, status, attempts, next_attempt_at, last_error)`、`platform.announcements(id, title, body, starts_at, ends_at, emergency_reason, created_by)`。
   - 内部 `POST /internal/v1/notifications`（服务 JWT，按 `dedupe_key` 幂等）。各服务在业务事务中写本地待推送记录，由 worker 推送，失败重试。
   - 用户接口 `GET /api/v1/notifications?unread=`、`POST /api/v1/notifications/read`；门户顶栏铃铛每 60 秒拉取未读数。
   - 邮件：Supervisor worker 用 `lettre`（rustls）发送，失败按指数退避，最多 10 次。没有 SMTP 配置时不写 outbox。
   - 公告：全站横幅，并在发布时给全部启用账号写通知。需要停止或重启用户环境的维护公告要求 `starts_at ≥ now + 24h`（第 9 轮），否则必须填写 `emergency_reason`。
6. **审计**：表 `platform.audit_events(id, at, actor issuer/subject, actor_kind user|org_admin|platform_admin|service, client_ip inet, kind, project_id, object, detail jsonb)`，按月分区，worker 每日删除 365 天前的分区。来源：
   - Keycloak 登录事件：Supervisor worker 每 60 秒按时间游标从 events API 拉取。
   - 现有 `platform.user_operations`（管理操作和资源变更），保留期同为 365 天。
   - Gateway 推送终端、VNC、`lw` 隧道和文件读写的连接事件，带真实来源 IP（M12）；课程教师、助教进入学生环境时标记 `staff_access`。
   - 实验网络连接记录保存在 Resource（M10），审计页经 Resource 内部查询合并显示。
   - 查询：`GET /api/v1/admin/audit`（platform_admin，全部）；`GET /api/v1/projects/{id}/audit`（项目 owner，本项目）。
7. **SSH 公钥与个人访问令牌**：
   - 表 `platform.ssh_keys(id, issuer, subject, public_key, fingerprint, comment, created_at, UNIQUE(issuer, subject, fingerprint))`；`GET/POST/DELETE /api/v1/me/ssh-keys`。只接受 ed25519、ecdsa P-256/P-384 和不少于 3072 位的 RSA，用 `ssh-key` crate 解析。
   - 个人访问令牌（Gateway 实现，表 `access.personal_tokens(id, issuer, subject, name, token_sha256, encrypted_refresh, key_id, expires_at, last_used_at, revoked_at)`）：
     - 用户在个人设置中发起，Gateway 以 `labweaver-pat` client 走授权码 + PKCE，换得 offline refresh token 后生成 32 字节随机令牌 `lwpat_<base64url>`，只显示一次；有效期由用户选择，最长 90 天。
     - 请求带 `Authorization: Bearer lwpat_...` 时，Gateway 按 hash 查找，用 refresh token 换取 access token（缓存到过期前 30 秒）后再转发，下游仍只验证 Keycloak JWT。
     - `DELETE /api/v1/me/tokens/{id}` 调用 Keycloak revocation 端点并标记撤销；到期由 worker 撤销。账号停用后 offline 会话失效，令牌不能再刷新。
8. **站点设置、反馈与举报、手册**：
   - `platform.site_settings` 增加站点名称、Logo（PNG 或 SVG，不超过 256 KiB，SVG 去除脚本和外部引用）、页脚联系方式、`teacher_claim_values`。
   - 表 `platform.feedback(id, reporter, category feedback|report|personal_info, page, resource_ref, body, status open|resolved, resolution, resolved_by)`；`POST /api/v1/feedback`，管理员 `/api/v1/admin/feedback`，处理结果通知提交人。
   - 手册：`docs/usage/{student,teacher,research,admin}.md` 替换现有 `docs/usage.md`。web 构建时用 vite 插件经锁定版本的 `markdown-it` 渲染为静态页（仓库内可信文本），标题生成稳定锚点，路由 `/help/:chapter`；错误提示中的"下一步"链接到锚点。
9. **Web**：新增 `views/account/{ProfileView,SshKeysView,TokensView,NotificationsView}.vue`，`views/supervisor/{AccountsAdminView,OrganizationsAdminView,PoliciesAdminView,AuditView,FeedbackAdminView,AnnouncementsView,SiteSettingsView}.vue`；首次登录同意弹窗、顶栏铃铛、公告横幅、页脚联系方式和"反馈与举报"入口。

### M9 资源治理：资源池、申请、Credits 与课堂预留（resource、supervisor、web 包）

依赖 M8 的组织模型。Resource 新增迁移 `migrations/resource/0013_pools_requests.sql` 起。

1. **资源池**：
   - 表 `resource.pools(id, kind platform|organization|course, owner_id, parent_pool_id, cpu, memory, storage_gib, gpu, vm_count, credits_account_project_id, revision)`。
     - 平台根池一个，在首次启用向导中由管理员填写上限，未填写时平台直属项目返回 409 `pool_unconfigured`。
     - 每个组织一个池：Supervisor 创建组织时调用 Resource 建池，上限初始为 0；只有池内已分配为 0 时才能删除组织。
     - 每门课程一个池（第 11 轮）。
   - 组织池和平台池按"已分配上限"记账：子池上限加项目上限之和不得超过本池上限；分配与检查在同一事务内按池 ID 顺序加锁。项目创建时占用默认配额（第 10 轮）。
   - 课程池按"正在运行"记账：只统计该课程学生项目中运行中的容器和 VM 的 requests，另受并发数上限 100 约束（第 5 轮）。超出时启动请求进入 `resource.start_queue`，原因 `course_pool_full`，按 FIFO 在有资源释放时自动启动；教师在课程页看到等待人数。
   - 课程池创建时从组织池占用项目默认配额（第 11 轮）；教师经资源申请扩大。
   - 池上限调低到已分配量以下时允许，组织标记为"超额"，只拒绝新的分配，不回收已有分配。
2. **资源与 Credits 申请**（第 1、9、10 轮）：
   - 表 `resource.requests(id, kind quota|credits|reservation, target project|course|organization, target_id, requested jsonb, duration, reason, status pending|approved|rejected|cancelled, routed_to_pool, decided_by, decided_at, decision_note)`；表 `resource.temporary_grants(id, request_id, target, delta jsonb, expires_at, reverted_at)`。
   - `POST /api/v1/resource-requests`；`GET /api/v1/resource-requests?mine|toApprove`；`POST /api/v1/resource-requests/{id}/approve|reject|cancel`。
   - 审批人：目标所属组织的管理员。剩余额度不足时转给上级组织，再到平台管理员；平台直属项目和课堂预留由平台管理员审批。审批时 Resource 同步调用 Supervisor 校验审批人身份，不使用缓存。
   - 批准在同一事务内完成：锁池、检查剩余额度、写临时授予、调整上限，并从组织的 Credits 账户向项目转账（或由平台账户发放），记为一次发放操作。
   - worker 在临时授予到期时回退上限，不停止运行中的资源，只拒绝新建和重启（第 2 轮）；到期前 3 天通知申请人。
3. **Credits 接线**（v3 步骤 14，第 6 轮）：
   - 把 `billing/*` 挂到路由：管理员 `/api/v1/admin/credits/operations`、`/api/v1/admin/rates`、`/api/v1/admin/billing-settings`；项目侧 `/api/v1/billing/projects/{projectId}/{account,entries,usage,charges,alerts}`（不放在 `/api/v1/projects` 下，该前缀由 Gateway 转给 Supervisor）。
   - 批量发放 `POST /api/v1/admin/credits/batch`：JSON 列表或 CSV（项目, 数量, 原因）。每行的幂等键由批次 ID 和行号派生，重复提交不重复入账。
   - 组织账户：每个组织池绑定一个 technical 项目作为 Credits 账户。组织管理员可以从组织账户向本组织项目转账，平台管理员向组织账户发放。
   - 首次启用向导：预填第 6 轮建议费率，管理员逐项确认；还要设置平台根池，确认课程付款绑定，至少给一个账户发放 Credits。全部满足后才能开启 `billingEnabled`。
   - 余额提醒：项目 owner 设置阈值，余额低于阈值时通知一次，降到 0 时再通知一次（owner、课程教师、平台管理员）。
   - 可见范围：学生看到自己项目的运行时长、用量和 Credits（扣费记在课程付款项目，charge 同时记录来源项目）；教师看到课程余额和每个学生的用量；组织管理员看到本组织汇总，可以导出 CSV。
4. **课堂预留**（第 5 轮）：
   - 表 `resource.reservations(id, course_id, request_id, weekday_mask, start_time, end_time, timezone Asia/Shanghai, template_version_id, count, node_group, status, revision)`，由平台管理员审批。
   - 调度：bootstrap 创建 PriorityClass，全部 `preemptionPolicy: Never`：
     - `lw-user` 1000：普通容器、VM 和任务 Pod。
     - `lw-reservation-hold` 1100：占位 Pod。
     - `lw-course-window` 1200：预留时段内该课程的新环境。
     - dev/test 的普通负载使用 `lw-user-nonprod` 900，保证 prod 排在前面。
   - Resource 为所有用户 Pod 和 VM 模板写 `priorityClassName`，拒绝 manifest 自带该字段；`project-pods` VAP 只允许上述类。
   - 时段开始前 10 分钟，worker 在 `lw-<stage>-reservations` Namespace 为每个预留创建 Deployment `hold-<id>`：pause 镜像（digest 锁入 `versions.lock.yml`），requests 等于模板单台机器之和，副本数为 `count`，nodeSelector 为该节点组。
   - 课程学生在时段内启动环境时，worker 先把 `hold-<id>` 副本数减一，再创建该环境（priority 1200）。时段结束时删除 Deployment。
   - 占位 Pod 只抢先占用新释放出的容量，不驱逐任何运行中的 Pod。页面如实显示"已预留 N，当前可用 M"（M 为 Running 的占位数）。
5. **空闲自动停止**（第 2、12 轮，只用于课程学生环境）：
   - 表 `resource.activity(resource_id, last_interactive_at, last_flow_at)`。Gateway 每次连接和终端输入（最多每 60 秒一次）调用 Resource 内部接口更新；实验网络连接记录（M10）更新 `last_flow_at`。
   - worker 每 5 分钟检查：最近 `course_idle_seconds`（默认 3600）内没有交互和网络连接，且 Prometheus 中该时段 CPU 平均使用率低于 5%，就停止该环境并通知学生。监控无数据时不停止。
6. **用量导出**：`GET /api/v1/admin/usage?groupBy=organization|project|course|user&from&to&format=csv`；组织管理员在 `/api/v1/organizations/{id}/usage` 只能看到本组织的数据。
7. **Web**：门户"资源申请"页（申请表单与我的申请）；Supervisor"审批"工作台（组织管理员与平台管理员共用，按权限过滤）、资源池与组织账户、费率与首次启用向导、课堂预留日历；项目页的余额、阈值和用量。

### M10 Workspace、机器访问与实验网络（workspace、resource、runtime、cluster、web 包）

依赖 M9。以 `docs/plans/labweaver-v3-plan.md` 的步骤 9、10、12.7–12.8、8.14 为准，以下几处覆盖 v3：

1. **Workspace**（v3 步骤 9，第 3 轮）：
   - 新建 `services/workspace-service`（加入 Cargo workspace members），随 `--features full` 部署。schema `workspace` 保留已登记的 `migrations/workspace/0001_baseline.sql` 不改（catalog 中 sha256 已锁定，且可能已在 dev 执行）；按 v3 DTO 需要的变更与下文模板字段写入新迁移 `migrations/workspace/0002_v1.sql`。
   - **共享目录改为 Resource Volume `backing: local`（Rawfile RWO）**，替代 v3 9.5 的 `nfs-rwx`：
     - 创建时先建第一个成员（容器或 Agent），读取已绑定 PV 的节点；其余成员（容器、Agent、经 virtiofs 挂载的 VM）都加 `kubernetes.io/hostname=<该节点>`。
     - 模板成员的约束（GPU 模式、节点组、V100 所在节点）在一个节点上无法同时满足时，返回 422 `placement_conflict` 并列出冲突成员。
     - 只有当所有成员都是 VM 时，模板才可选 `sharedDirectory.backing: network`（`lw-nfs-data`）。
   - 模板：`template_versions` 增加 `visibility platform|project|course` 和 `owner_id`。平台模板只由管理员维护；`POST /api/v1/workspaces/{id}/save-as-template` 另存为本项目或本课程的私有模板。
   - 内置模板（第 3 轮）由 `cargo xtask seed builtin --stage <stage>` 经公开 API 创建：
     - PyTorch GPU：容器，P40，固定 `torch==2.14.1+cu126`（cu126 wheel sha256 `75727245…`，cp312；2.15 将移除 CUDA 12.6 和 Pascal/Volta 支持），镜像构建时断言 `torch.cuda.get_arch_list()` 含 `sm_61`。
     - Ubuntu 24.04 VM：可选 V100 直通。
     - 三节点网络实验：路由器 VM（Ubuntu + FRR）加 2 台主机 VM，用 V0 的附属网络拓扑。
     - xv6：容器 + QEMU，沿用 `examples/xv6-lab/Dockerfile` 的工具链。
     - CTF Web：攻击机容器（含 XFCE 桌面）+ 靶机容器（`examples/ctf-web-lab/app/server.py`），出网策略 `offline`。
   - 删除：需要在请求中输入资源名称确认（`DELETE ...?confirmName=`），删除后不可恢复（第 3 轮）。
   - 导出：`POST /api/v1/resources/{id}/export`。容器把 `/workspace` 打成 tar.gz；VM 必须先停机，再用 `qemu-img convert` 导出系统盘 qcow2。两者都作为 Task 运行，结果发布为工件，保留 7 天。
2. **原生 pi**（v3 步骤 10）：
   - `runtime-images/pi/Containerfile` 基于 `ubuntu-24.04` 的 digest，安装 Node 22.19.0（sha 见 M7.6）与 `@earendil-works/pi-coding-agent@1.5.2`（`npm --ignore-scripts`，保存 lock）。
   - Agent 资源：`dockerMode=none`、`sudo=false`；私有 `local` 卷挂到 `/var/lib/labweaver/pi-config` 和 `/var/lib/labweaver/pi-sessions`。
   - 默认模型：
     - Resource 出网规则新增类型 `{platformModelEndpoint: <name>}`，引用 `settings.model_endpoints: [{name, address, port}]`。只有 admin 可写；编译为 `toCIDR /32`，因为由平台声明，免除 excluded 检查。
     - 内置策略 `workspace-agent` = `public-web` + `{platformModelEndpoint: "strata"}`；部署配置 `model_endpoints: [{name: "strata", address: "49.52.27.63", port: 8080}]`。
     - pi 配置只预填 provider（OpenAI 兼容 `http://49.52.27.63:8080/v1`）和 model（`Qwen-3.8-Flash-Next`）。密钥由用户或管理员通过 pi 原生配置填写，平台不分发 `STRATA_API_KEY`。
3. **机器访问**（第 3、12 轮）：
   - 容器 SSH：
     - 内置镜像带 openssh-server。lw-runtime 以 UID 1000 监管 `sshd -D`（Pod sysctl `net.ipv4.ip_unprivileged_port_start=0`，属于 safe sysctl）。host key 放在 `/var/lib/lw-runtime/ssh/`，跨重启保留；`AuthorizedKeysFile` 指向 lw-runtime 维护的 root 所有文件。
     - 隧道：`POST /api/v1/resources/{id}/tunnels` 扩展到容器，经 Pod portforward 到 22；CLI 新增 `lw ssh <resourceId>`。
   - 公钥分发：Resource worker 按 M8 的 access snapshot，在每个项目 Namespace 维护 Secret `lw-ssh-keys`（本项目 owner 和 editor 的全部公钥）。
     - 容器：只读挂载该 Secret，lw-runtime 每 15 秒比较并原子更新 authorized_keys。
     - VM：镜像能力 `guestAgent=true` 时用 KubeVirt `accessCredentials.sshPublicKey`（`propagationMethod.qemuGuestAgent`，用户为镜像能力中的默认用户）；否则用 `noCloud`，只在创建时写入。
     - 删除 V0 的 `VmResourceSpec.sshAuthorizedKeys` 和 VM 表单中的公钥输入框。
     - 验收要求公钥变化 60 秒内生效；实测超过时，见 Assumptions 中的预案。
   - 容器桌面：镜像能力 `desktop=true` 时，lw-runtime 以 UID 1000 启动 Xvnc（只监听 localhost:5900）和 XFCE。`POST /api/v1/resources/{id}/consoles {kind: vnc}` 扩展到容器，经 Pod portforward 5900 桥接，复用 `NoVncConsole.vue`。模板选择桌面时内存加 1 GiB。
4. **项目成员上传镜像**（第 13 轮）：
   - `POST /api/v1/images`（项目 owner/editor）：`{projectId, name, kind, source: {upload: {format: oci_archive|docker_archive|qcow2|raw, sha256, sizeBytes}}}`，`sizeBytes` 不超过 50 GiB，返回预签名 PUT；`/complete` 后导入 operation 校验 sha256，不一致则失败并删除对象。
   - VM 镜像的 DataVolume 大小计入该项目 `storage_gib`，超出返回 409 `quota_exceeded`。管理员 `POST /api/v1/admin/images/{id}/promote` 提升为全平台镜像。
   - 扫描：容器镜像推送到 Harbor 后读取 Trivy 结果；VM 磁盘由导入 Task 运行锁定版本的 `trivy vm`（S11）。结果保存在 `resource.images.scan`，只显示，不阻止使用；不支持扫描的格式显示"未扫描"。
5. **实验网络**（第 8 轮）：
   - 访问网络（Kube-OVN，依赖 V0 M5 的安装）：
     - 每个 stage 一个 Vpc `lw-<stage>-access`，地址块由 bootstrap 变量设置：prod `172.16.0.0/17`、test `172.16.128.0/18`、dev `172.16.192.0/18`。块内第一个 /27 为路由子网。
     - 每个项目一个 /27 子网（`private: true`，`allowSubnets` 只含路由子网，`enableDHCP: true`），项目 Namespace 中建 NAD `access`。表 `resource.access_subnets(project_id, cidr)`、`resource.access_addresses(resource_id, project_id, ip, dns_name)`；地址在资源创建时于数据库事务中分配，项目最后一台机器删除后释放子网。项目超过 29 台机器返回 409 `access_subnet_full`。
     - 只有 owner_service 为 workspace 或 experiment 的容器和 VM 接入；Sandbox 会话和 Task 不接入。
     - 容器：Multus 注解加 `access.<ns>.kubernetes.io/ip_address.net1` 固定地址，`routes` 只加到路由子网的路由，默认路由仍在 eth0。VM：多加一块 bridge 网卡，同样固定地址；到路由子网的路由由子网 DHCP 选项 121 下发（S8 验证）。
   - Headscale v0.29.7（每个 stage 一个，Namespace `lw-<stage>-vpn`，镜像按 digest 锁入 `versions.lock.yml`）：
     - 单副本，固定在 `.63`（容忍 control-plane 污点），SQLite 放在 local-path PVC。
     - HTTPS 主机名：prod `vpn.labweaver.2018wzh.top`，test `vpn-test.labweaver.2018wzh.top`，dev `vpn-dev.labweaver.2018wzh.top`（由 `*.labweaver` 通配解析覆盖）。证书由 `labweaver-acme` 签发；经 Gateway 新增的 TLS 直通监听和 TLSRoute 到达 Headscale。
     - 内置 DERP：`stun_listen_addr` 端口 prod 3478、test 3479、dev 3480，以 hostPort 暴露在 `.63`；DERP `ipv4: 49.52.27.63`。该 Namespace 需要 hostPort，PSA 为 privileged，stage VAP 只允许 Headscale 和路由镜像。
     - 配置：`node.expiry: 90d`，`policy.mode: database`，`prefixes.v4: 100.64.0.0/10`，`dns.magic_dns: true`，`dns.base_domain` 为 prod `labweaver.internal`、dev/test `<stage>.labweaver.internal`，`dns.extra_records_path` 指向共享卷。
     - OIDC：Keycloak confidential client `headscale`，PKCE S256，策略中按 provider identifier 引用用户。
   - 子网路由：Namespace `lw-<stage>-vpn` 中的 StatefulSet `access-router`（2 副本，按节点反亲和），官方 tailscale 镜像，内核模式（NET_ADMIN 和 tun 设备）。
     - 参数 `--advertise-routes=<stage 地址块> --advertise-tags=tag:lw-router --snat-subnet-routes=true`；用 Resource 生成的可复用 tagged preauth key 登录，状态保存在每副本自己的 Secret。
     - Multus 接入路由子网；init 容器开启 `net.ipv4.ip_forward`。
     - 审计 sidecar `resource-service --mode access-audit`：读取 `conntrack -E -e NEW`（源为 100.64.0.0/10、目的为本 stage 地址块），批量 POST 到 Resource 内部接口。
   - Resource worker 的 `tailnet` 循环（每 15 秒，依据 access snapshot 的 revision）：
     - 生成策略：每个有机器的项目一个 group（全部成员，含 viewer），platform_admin 一个 group；`tagOwners` 给 `tag:lw-router`；`autoApprovers.routes` 把本 stage 地址块批给 `tag:lw-router`；grants 只有"项目 group → 本项目子网，全部端口"和"platform_admin → 本 stage 地址块"。用户设备之间、机器到用户设备都没有 grant。
     - 用 `PUT /api/v1/policy` 写入。Headscale API key 由 bootstrap 生成初值，加密保存在 Resource 数据库，每 60 天通过 API 轮换。
     - 同步节点到 `resource.tailnet_nodes(node_id, ip, user issuer/subject, hostname, first_seen, last_seen)`；删除已停用账号的节点（M8.2）。
   - DNS：Headscale Pod 的 sidecar `resource-service --mode tailnet-dns` 每 30 秒拉取 `/internal/v1/tailnet/dns-records`，原子写入 extra records 文件。名称为 `<机器 dns_label>.<项目 dns_label>.<base_domain>`。
   - 连接记录：`resource.tailnet_flows(id, at, src_ip, node_id, subject, dst_ip, dst_port, proto, resource_id, project_id)`，按月分区，保留 365 天；同时更新 `resource.activity.last_flow_at`（M9.5）。
   - 设备：`GET/DELETE /api/v1/me/devices[/{id}]`，管理员 `/api/v1/admin/devices`。门户新增"接入实验网络"页（各系统客户端的 `--login-server` 步骤）；机器页显示 IP 和 DNS 名称。
   - 删除 runtime 通配域名的入口配置：Gateway 的 `runtime-*` 监听、`runtime` TLSRoute、证书中的 runtime 通配名、`runtime_base_domain`、`runtimeBaseHostname`。
6. **多集群目录**（v3 12.7–12.8）：把 `clusters.rs` 接入 `/api/v1/clusters` 路由，只注册 `primary`。
7. **MCP**（v3 8.14）：
   - Resource 提供 `/mcp/resources`，workspace-service 提供 `/mcp/workspaces`。
   - `resource_create/start/stop/delete` 只接受 container 与 task；对 VM 返回 403 `vm_not_available_via_mcp`（第 6 轮决定）。
8. **部署**：`xtask` 的 full 组件集合加入 workspace、experiment、pi 镜像、Headscale、`access-router`；bootstrap 建 Keycloak client `headscale`、Kube-OVN 访问网络、Gateway VPN 监听。

### M11 Experiment 教学与评测（experiment、resource、runtime、web 包）

依赖 M10。以 `docs/plans/labweaver-v3-plan.md` 步骤 13 为准，以下覆盖 v3。Experiment 新增迁移 `migrations/experiment/0003_teaching_v1.sql` 起。

1. **评测执行**：
   - Resource 只允许 experiment-service 的服务 client 在 task 中携带 `evaluation` 字段，生成 `TaskPlan` 的评测形态，RuntimeClass 为 `labweaver-task`。grader 镜像从镜像目录选择。
   - VM probe：用 egress `none` 的一次性 task，外加按次创建的 CNP，只放行到同 Namespace 内目标 VM（按 resource-id 标签）的 TCP 22；目标 VM 的 CNP 放行来自 probe 标签的入站。probe 用 Resource 在创建课程 VM 时注入的平台探测公钥（用户 `lw-probe`，只允许 `runtime-images/grader-templates/probe-allowlist` 中的只读命令）。学生删除该公钥或用户时，结果为 `invalidEvidence`，转人工复核，不记 0 分。结果标注 resourceId、运行代次和观察时间。
2. **课程**（第 2、4、5、10、11 轮）：
   - `experiment.courses` 增加 `term`、`organization_id`、`archived_at`、`concurrency_cap`（默认 100）、`invite_code_sha256`、`invite_enabled`、`group_min`、`group_max`、`group_lock_at`。
   - 表 `experiment.sections(id, course_id, name)`、`experiment.section_assistants(section_id, issuer, subject)`、`experiment.section_members(section_id, issuer, subject)`、`experiment.pending_members(course_id, student_number, role, section)`。
   - 名单：
     - CSV（学号, 姓名, 班级, 角色）：已存在的账号直接加入；不存在的写入 `pending_members`，用户首次登录时由 Supervisor 的 access snapshot 触发 Experiment 加入。
     - 邀请码或链接：教师可以关闭或重置。
     - 目录搜索添加。
   - 创建课程：`organizationId` 必须是教师所属组织，由 Supervisor 校验。Experiment 请 Supervisor 建课程付款项目（hidden），再请 Resource 建课程池，从组织池占用默认配额。
   - 复制：`POST /api/v1/courses/{id}/copy {term}`，复制实验、Release 草稿、评分设置和模板引用，不复制成员、提交和成绩。
   - 归档：`POST /api/v1/courses/{id}/archive`。课程变为只读，删除全部学生项目及其环境，保留提交与成绩。
3. **学生项目**（第 5 轮）：学生第一次开始某课程的实验时，Experiment 请 Supervisor 建 hidden 项目（organization 为课程组织，付款项目为课程付款项目，`dns_label` 由课程和学号生成），成员为教师 owner，学生和本班助教 editor；小组作业每组一个项目，组员为 editor。资源从课程池分配，空闲 1 小时自动停止（M9.5）。
4. **小组**（第 4 轮）：学生在 `group_min..group_max` 范围内建组或凭组代码加入；`group_lock_at` 后锁定，未组队的学生列给教师处理。教师可以随时调整，调整后同步该组项目的成员。
5. **Release 与评分**：
   - Release 增加 `rubric:[{id, name, maxScore, description}]`、`gradeVisibility after_release|immediate`（默认 after_release）、`evalLimit`（0 表示不限，默认 0）、`graderTemplate`。
   - `graderTemplate` 为 `io_cases|script_tests|vm_probe|custom`：
     - 前三种使用新增镜像 `runtime-images/grader-templates`（基于 `grader-reference` 的结果协议和 lw-runtime 隔离）。
     - `io_cases`：教师上传测试点 zip（`cases/<name>/{input,output}` 加 `cases.json` 中的权重、时间和内存限制），支持 C/C++（g++ -O2 -std=c++17）、Python 3、Java 21。
     - `script_tests`：执行教师给出的命令，按 JUnit XML、TAP 或退出码计分。
     - `vm_probe`：见第 1 项。
   - 人工评分：表 `experiment.rubric_scores(attempt_id, rubric_item_id, score, comment, grader, at)`；总分 = 自动分 + 人工分。更新的有效提交不继承旧的人工评分，成绩册标为待评。
   - 成绩发布：`POST /api/v1/experiments/{id}/grades/release`。after_release 模式下，发布前学生只看到提交和评测状态，"评测完成"通知不含分数。
   - 评测次数：`evalLimit>0` 时，超出返回 409 `eval_limit_reached`；教师重评不计入。
   - 延期：表 `experiment.extensions(release_id, subject 或 group_id, due_at, reason, granted_by)`；迟交只标记，不扣分（第 4 轮）。
   - 成绩册导出：UTF-8 带 BOM 的 CSV，列为学号、姓名、班级、各实验自动分、各评分项、总分、迟交、延期。
6. **教师和助教访问**（第 5 轮）：教师和本班助教作为学生项目的 editor 可以直接打开终端、VNC 和文件，学生页面不提示；Gateway 把这类连接写入审计 `staff_access`（M8.6）。助教只能看到本班的提交和成绩。
7. **重置与升级**（第 5 轮）：
   - `POST /api/v1/assignments/{id}/reset`：二次确认后先提示导出（M10.1），再按当前 Release 重建 Workspace，机器保留访问网络 IP。
   - 新版本：已开始的学生看到"有更新"，用 v3 的 upgrade preview 查看变更和重启影响后自行升级。教师可以对全班强制升级，必须设置不早于 24 小时后的执行时间，系统通知学生。
8. **样例实验**（第 12 轮）：由 `cargo xtask seed samples --stage <stage>` 经公开 API 发布到平台样例课程（教师可以复制），同时作为 V1 验收用例：
   - xv6 系统调用：`script_tests`，基于 `examples/xv6-lab`。
   - 三节点路由：`vm_probe`，检查路由器转发、路由表和两台主机互通。
   - CTF Web 入门：`script_tests`，校验提交的 flag，基于 `examples/ctf-web-lab`。
   - C/C++ 编程练习：`io_cases`，含超时和超内存的测试点。
   - 旧格式样例 `examples/{cuda-lab,security-controlled,linux-config-probe,linux-nginx}` 删除；`xv6-lab`、`ctf-web-lab` 改为新格式。
9. **Web**：新增 `web/src/views/experiment/**`：课程列表（按学期筛选）、名单与分班、邀请、小组、实验编辑（评分模板、评分项、可见性、次数上限）、预览、学生环境与提交、评测详情、人工评分、成绩册与导出、延期、重评与申诉、课堂预留申请。删除 `/teacher`、`/student`、`/researcher` 旧路由。

### M12 运维、入口、备份与 V1 上线（supervisor、resource、cluster、gateway、sandbox、web 包）

依赖 M8–M11。分工：第 1 项属于 supervisor 包；第 4 项的 CronJob 与凭据复制属于 resource 包，其余备份、告警、入口和压测属于 cluster 包；第 3 项的 PROXY 监听属于 gateway 包；第 6 项属于 sandbox 包（`examples/sandbox-client`）；页面与手册属于 web 包。

1. **运维操作**按 v3 15.3 的 allowlist 实现。节点 cordon/drain/uncordon 只在 node_admin stage 可用；执行前的影响预览列出该节点上的 VM、沙箱和 GPU 占用者，以及需要提前 24 小时公告的影响（第 9 轮）。
2. **告警**：PrometheusRule `lw-platform` 覆盖以下情况：
   - Rawfile 存储池余量（M1）、`.158` 根盘、`.158` 数据盘（M1.9）；
   - 沙箱创建失败：新增 counter `labweaver_sandbox_create_failures_total`，规则为 10 分钟内 rate>0；
   - device plugin Pod NotReady 超过 5 分钟；Kueue 工作负载 pending 超过 30 分钟；
   - Headscale 或 `access-router` 不可用超过 5 分钟；
   - 邮件 outbox 有消息重试 10 次仍失败；Keycloak 事件拉取延迟超过 10 分钟；
   - 预留时段开始 10 分钟后仍有占位 Pod 未 Running（只提示，不处理）；
   - 备份 Job 失败；docker-mirror 不可用。
   - Alertmanager receivers（webhook 与 SMTP）取自 bootstrap 变量 `alertmanager_webhook_url`、`alertmanager_smtp_{host,port,from,to,username}`，口令放在受保护输入中。另加 receiver 调用 Supervisor `POST /internal/v1/alerts`（Alertmanager `http_config.oauth2` 用 Keycloak client `labweaver-alertmanager` 取 token），给全部 platform_admin 写站内通知。
3. **真实来源 IP**（第 7 轮）：
   - `deploy/cluster-bootstrap.py` 的 ingress action（haproxy `labweaver-public-entry` ConfigMap 的唯一写入者）修改：443 前端改为按 SNI 分流（`tcp-request inspect-delay 5s`，按 `req_ssl_sni` 选择后端）。
     - 门户主机名（`dev`、`test`、`portal`）→ 对应 stage 的 access-gateway LoadBalancer VIP，`send-proxy-v2`。
     - `keycloak.labweaver.2018wzh.top` → Keycloak LoadBalancer VIP，`send-proxy-v2`。
     - 其余主机名（Harbor、S3、VPN）→ 现有 Gateway VIP `10.99.0.140`，不加 PROXY 头。
     - 新增的 LoadBalancer Service 使用 MetalLB `lan-pool` 中的固定地址，记入 bootstrap 变量。删除指向已无 Service 的 `10.99.0.130` 的 2222 前端。
   - access-gateway 增加公网监听 `public_bind_address`（8444）：连接必须以 PROXY v2 头开始，且来源在 `trusted_proxy_cidrs` 内，否则直接关闭；解析出的客户端地址用于审计和会话记录。集群内探针和服务调用继续使用 8443。
   - Keycloak 去掉 `--proxy-headers=xforwarded`，改为 `--proxy-protocol-enabled=true`。前提是集群内调用 Keycloak 都走公网主机名（经 haproxy 带上 PROXY 头），实施前用 `rg -n 'keycloak\.lw-identity|lw-identity\.svc' deploy services crates` 确认，有直接调用的一并改为公网主机名（S9 验证）。
   - Gateway 删除门户和 Keycloak 主机名上不再使用的监听与 TLSRoute。
4. **备份**（第 9 轮）：按 v3 15.5 执行，保留 7 天，另加：
   - worker 为每个 `backing: local` 的 Volume 和 Workspace 共享目录，在项目 Namespace 创建 CronJob `backup-<id>`：nodeSelector 指向 PV 所在节点，只读挂载 PVC，使用锁定的 restic 镜像，满足 project-pods VAP（`labweaver-user`，`hostUsers:false`）。restic 凭据由 worker 复制为项目 Namespace 中的 Secret（普通用户没有 K8s API 访问权）。
   - `lw-nfs-data` 上的卷与 Headscale SQLite（先用 `sqlite3 .backup` 生成一致副本）同样进入 restic。
   - 异地副本：bootstrap 变量 `offsite_s3_{endpoint,bucket}` 和受保护凭据存在时，每天一个 Job 执行 `restic copy` 到异地仓库，并用锁定的 MinIO client 把 Barman 备份桶镜像过去；没有提供时不创建，手册写明只有同站点备份。
   - Sandbox 工作区不备份（TTL ≤ 24h），在手册中写明。
5. **恢复演练**只恢复到 `lw-test`（v3 15.6），另核对恢复后 Headscale 设备仍可连接、审计与 Credits 流水条数一致。
6. **`lw` 命令行工具**（第 12 轮）：
   - `examples/sandbox-client` 改用 esbuild（与 web 相同的 0.21.3，写入 devDependencies）打包为单文件 `dist/lw.mjs`，`package.json` 不再有运行时依赖。`npm pack` 生成 `labweaver-cli-<version>.tgz`。
   - `cargo xtask cluster build` 把包文件和 sha256 放进 web 静态目录 `/downloads/`；门户"下载"页显示 `npm install -g https://<门户>/downloads/labweaver-cli-<version>.tgz` 和校验值。
   - 新增命令：`lw ssh <resourceId>`、`lw devices list|delete`、`lw images upload`；`LABWEAVER_TOKEN` 环境变量使用个人访问令牌。
7. **文档**：
   - 用户手册（M8.8）覆盖学生、教师、科研、管理员四章。
   - `docs/deployment/cluster-v3.md` 增加 V1 组件、`.158` 数据盘、Headscale 与访问网络、SMTP/统一认证/异地存储等部署输入、备份恢复步骤。
   - API 说明：`docs/usage/api.md` 写认证方式（设备登录、个人访问令牌、OAuth 客户端）与错误格式；门户 `/help/api` 提供 `schemas/openapi/labweaver-public.v1.json` 下载，并在构建时按 tag 生成端点列表。
8. **容量压测**（第 2 轮）：新增 `deploy/cluster-load-test.py --stage test --environments 100`，用 100 个测试账号各启动一个 1 核 2 GiB 环境。记录能同时运行的数量、其余环境的 Pending 原因、资源释放后自动启动的耗时，并核对 Credits 没有重复扣费。
9. **V1 上线**：
   - 用 `--features full` 依次走 dev → test → prod，流程同 M7。V0 数据沿新迁移升级，不再清库。
   - prod 首次启用向导：设置平台根池，确认费率和课程付款绑定，给至少一个账户发放 Credits，然后开启计费（第 6 轮）。
   - prod 的统一认证、SMTP、异地存储按已提供的部署输入配置；未提供的项在完成报告中列为待办，不阻塞上线。

## Critical files & anchors

- `services/resource-service/src/container.rs`：`render_container`、`validate_manifest`、`strip_server_defaults` 及其安全测试，决定各模式下的 Pod 形态。
- `runtime-images/sandbox-runtime/src/{security.rs,execution.rs,main.rs}`：no_new_privs 与能力、用户与 home 解析、子进程环境、dockerd 监管。
- `deploy/ansible/templates/v3-stage-isolation.yaml.j2`：`worker-boundary` 的 PSA 规则、node-admin 的 RBAC 与 VAP、`project-pods` VAP。
- `deploy/ansible/files/v3-node-config.py` 与 `deploy/cluster-bootstrap.py` 的 `runtimeclass` action（约 :408）：containerd handler 与 RuntimeClass。
- `services/resource-service/src/api.rs`：`:274`、`:494`、`:704` 处的 kind 门禁，以及 `:297-346` 的 profile 映射；`controllers.rs` 中被 watch 的 kind。

## Verification

**前提**：
- 在集成工作树根目录执行，`KUBECONFIG` 指向 `/etc/kubernetes/admin.conf` 的受保护副本。
- `LABWEAVER_ANSIBLE_INVENTORY`、`LABWEAVER_BOOTSTRAP_VARS` 按 `docs/deployment/cluster-v3.md` 设置；`DOCKER_CONFIG` 含 Harbor robot 凭据。
- dev/test 使用 Secret `lw-verification-auth` 提供的两名普通用户、一名管理员和两个 consumer。
- 截图存放在 `.tmp/acceptance/<stage>/`，不提交。

```sh
# 包内门禁（按所改的包选择）
cargo fmt --all -- --check
cargo clippy -p <package> --all-targets -- -D warnings
cargo test -p <package> --locked
pnpm --dir web lint && pnpm --dir web typecheck && pnpm --dir web test
# 集成后（主树）
cargo xtask contracts generate && pnpm --dir web contracts:generate
cargo xtask contracts check && pnpm --dir web contracts:check
cargo xtask cluster build --stage dev
cargo xtask cluster apply --stage dev --features sandbox
cargo xtask cluster test --stage dev --suite <contracts|sandbox|vm|gpu|network|web>
python3 deploy/cluster-cli-verify.py --stage dev
```

**可行性 spike**（失败时按 Assumptions 中的预案处理）：

| 编号 | 输入 | 期望 |
|---|---|---|
| S1 | 在项目 Namespace 中创建 Pod：`hostUsers:false`、5 GiB `lw-rawfile` PVC、工具箱 init 容器。依次运行 `lw-runtime selftest`、`df -h /workspace`、`cat /proc/self/uid_map`，再在 `/workspace` 新建文件并执行 `stat -c %u` | selftest 输出合法 JSON；`/workspace` 容量约 5G；uid_map 第二列 ≥65536（说明处于用户命名空间）；新文件属主为 1000 |
| S2 | `ubuntu-24.04-docker` profile 的沙箱：`docker run --rm hello-world`；compose 起 `web`（nginx:alpine）与 `client`，client 执行 `curl http://web` | 输出 "Hello from Docker!"；curl 返回 200；docker-mirror 日志中有对应拉取记录 |
| S3 | 授权项目的特权 Docker 沙箱：`docker run --rm --privileged alpine ip link add dummy0 type dummy`、`ls /dev/nvidia*`；在未授权项目创建同样的沙箱 | 前者成功；`/dev/nvidia*` 不存在；后者返回 403 `privileged_not_authorized` |
| S4 | `.158` 上的容器：镜像 `cuda-check`（内置镜像），dockerMode=none、sudo=false、gpu exclusive，执行 `/usr/local/bin/vector_add` | 输出 `4 6` |
| S5 | task：镜像 `cuda-check`，gpu exclusive | 日志为 `4 6` |
| S6 | baseline 项目 Namespace 中创建 VM | virt-launcher 被准入，VMI 进入 Running |
| S7 | build task（gVisor 内的 buildkitd）构建一个最小 Containerfile | 产生 digest，并以项目镜像身份进入 `ready` |
| S8（M10 前） | dev 中建 Kube-OVN 子网 `/27`（`enableDHCP: true`，`dhcpV4Options` 含 option 121 路由到路由子网），一台 Ubuntu VM 加该 bridge 网卡；VM 内执行 `ip route` | 有到路由子网的路由，默认路由仍走 Pod 网络 |
| S9（M12 前） | dev 的 Keycloak 开启 `--proxy-protocol-enabled=true`；从 `lw-dev` 中 resource-service Pod 用公网主机名取服务 token；从外网主机登录门户 | token 获取成功；Keycloak LOGIN 事件的 `ipAddress` 为外网主机的公网 IP |
| S10（M10 前） | `.63` 上用 tailscale 容器以 `--login-server https://vpn-dev...` 登录（测试用户），访问 S8 的 VM 的 TCP 22，再访问另一项目的 VM | 前者连通；后者超时 |
| S11（M10 前） | 一次性 Task（RuntimeClass `labweaver-task`）对 Ubuntu cloud qcow2 运行锁定版本的 `trivy vm --format json` | 输出 JSON 且含 OS 包检测结果 |

**V0 场景**：

| 编号 | 输入 | 期望 |
|---|---|---|
| V0-1 | 创建沙箱，`env A=1`，`secretEnv TOKEN=s3cr3t`，执行 `echo $A $TOKEN` | 输出 `1 s3cr3t`；以 `s3cr3t` 检索会话/资源/operation 的 GET 响应、两服务日志、数据库 operation intent，均无结果 |
| V0-2 | 5 GiB 沙箱中执行 `dd if=/dev/zero of=/workspace/f bs=1M count=6000` | 报 "No space left on device"，退出码非零；Pod 仍为 Running；同节点其他沙箱不受影响 |
| V0-3 | `ubuntu-24.04` 沙箱执行 `sudo -n apt-get install -y cowsay`；sudo=false 的 profile 执行 `sudo -n true`；对缺少 sudo 能力的镜像设置 sudo=true | 第一项成功；第二项失败；第三项返回 422 `image_capability_missing` |
| V0-4 | profile 使用 allowlist 策略（只允许 `pypi.org:443`），依次 `curl -sI https://pypi.org`、`curl -m5 https://github.com`、`curl -m5 49.52.27.158:2049`；随后 PATCH 策略加入 github.com | 依次为 200、失败、失败；PATCH 后 60 秒内 github.com 可访问，无需重启沙箱 |
| V0-5 | 导入 Ubuntu 24.04 VM 磁盘镜像，项目成员创建 2 vCPU/4Gi/20 GiB 的 VM 并配置 SSH 公钥；打开 VNC 与串口；执行 `lw vm ssh <id> -- uname -a`；停止；删除 | VNC 显示登录提示，串口可交互；输出含 `Linux`；停止后 VMI 消失；删除后 DataVolume 与 PVC 消失 |
| V0-6 | `.97` 上 gpu=vm_passthrough 的 VM，cloud-init 安装 `nvidia-driver-<ver>-server`；运行 `nvidia-smi --query-gpu=name --format=csv,noheader`，再 scp `vector_add` 进去运行；删除 VM | 显示 `Tesla V100-SXM2-32GB`；输出 `4 6`；删除后 `nvidia.com/Tesla_V100` allocatable 恢复为 1 |
| V0-7 | Supervisor 把 `.158` 切到 `time-slice-4`；两个 time_slice 沙箱分别运行 vector_add；运行中尝试切回 exclusive；删除两个沙箱后再切 | allocatable 中 `nvidia.com/gpu.shared` 为 4；两者都输出 `4 6`；运行中的切换返回 409 `gpu_in_use` 并列出两者；删除后切换成功，`nvidia.com/gpu` 为 1 |
| V0-8 | `.97` 分组设为 `cpu-a`，`.158` 设为 `gpu-p40`；profile 指定 nodeGroup=cpu-a；task 指定 nodeGroup=gpu-p40 并申请 GPU | 沙箱 Pod 的 `nodeName` 为 `.97`；task 在 `.158` 运行并输出 `4 6` |
| V0-9 | 把 `general` 队列配额设为 cpu=1，提交两个 cpu=1 的 task，然后取消第二个 | 第二个为 queued 并显示 Kueue 原因；取消后其 Job 与 Workload 消失，从未被准入；第一个完成并产出工件 |
| V0-10 | 子网 `10.200.0.0/24` 加两台带该接口的 VM，互相 ping；随后删除接口所在的 link 或子网 | 删除前能 ping 通，删除后不通；已有沙箱的出网与 Cilium 连通性不变 |
| V0-11 | 导入 lxc `ubuntu:noble:amd64:default` 容器镜像；上传 `docker save alpine:3.21` 归档；用 alpine 镜像建 sudo=false 的 profile 并执行 `cat /etc/alpine-release` | 两个镜像都进入 ready，能力字段如实；执行输出 `3.21.x`（shell 使用工具箱的 bash） |
| V0-12 | 管理员按 consumer 分组导出当天 CSV；consumer 调用 `/api/v1/sandbox-usage` | CSV 中两个 consumer 都有 sessions>0、sessionSeconds>0；consumer 调用只返回自己的数据 |
| V0-13 | pi（M7.6）提示："用 sandbox 工具以 Python 计算 [1,2,3,4] 的平均值，把结果写入 result.txt 并发布为工件，回复工件 ID" | 工件存在且内容为 `2.5`；Resource 中有对应执行记录，记录的 client 为该 consumer |
| V0-14 | 浏览器（eval `browser`）分别以管理员和普通用户登录 `https://dev.labweaver.2018wzh.top`，走查全部新增 Supervisor 页面与项目门户页面，完成增删改流程 | 每个流程成功，失败路径显示可读原因；截图保存 |
| V0-15 | 以 manifest PUT 注入 `hostUsers:true`；以 `kubectl --as=system:serviceaccount:lw-dev:resource-worker` 在项目 Namespace 创建 hostPath Pod；以 test stage 的 worker 身份 patch 节点标签；以 dev 的 worker 身份 patch 标签 `foo` | 依次为 422；被 `lw-dev-project-pods` 拒绝；RBAC forbidden；被 `lw-node-admin-labels` 拒绝 |

**V1 场景**：沿用 `docs/plans/labweaver-v3-plan.md` Verification 中 Workspace、pi、Experiment、Credits、恢复的各行，另加：

| 编号 | 输入 | 期望 |
|---|---|---|
| V1-1 | Workspace 模板含一个容器和一台 VM，共享目录为 local；容器写文件，VM 再写一个文件 | 两者在同一节点；双方看到对方写的文件，属主都是 uid 1000 |
| V1-2 | 模板含 time_slice 容器（只有 `.158` 满足）和 V100 VM（只有 `.97` 满足），且共享目录 | 返回 422 `placement_conflict` 并列出两个成员 |
| V1-3 | Workspace 中的 pi 用自带密钥调用 Strata；在 Agent 中执行 `curl -m5 49.52.27.63:11434` | 模型调用成功；curl 失败 |
| V1-4 | local 卷的备份 CronJob 运行后，恢复到 `lw-test` 的临时卷 | restic snapshot 存在；恢复后文件 sha256 一致 |
| V1-5 | 管理员导入 3 行账号 CSV，其中 1 行用户名与已有账号重复 | 2 行成功、1 行返回原因；Mailpit 收到 2 封设置密码邮件；新用户首次登录被要求改密码 |
| V1-6 | 停用一名账号，该用户为唯一 owner 的项目中有运行中的容器，且已有个人访问令牌和 Headscale 设备 | 容器停止；令牌调用返回 401；设备从 Headscale 消失；项目 `retain_until` 为 90 天后；审计中有对应记录 |
| V1-7 | 管理员发布新版使用规范后，普通用户以浏览器和个人访问令牌调用 `/api/v1/resources` | 两者都返回 403 `consent_required`；接受后 60 秒内恢复 |
| V1-8 | 用户创建个人访问令牌，`LABWEAVER_TOKEN=lwpat_... lw sandbox list`；随后删除令牌再执行 | 第一次成功；第二次 401 |
| V1-9 | 组织池 CPU 上限 4、项目默认 4 核：同一组织第二个项目创建；随后提交 4 核 7 天配额申请，组织管理员批准；把临时授予的到期时间改为过去 | 第二个项目 409 `organization_pool_exhausted`；批准后可创建；到期后上限回退，运行中的资源不停止，新建返回 409 |
| V1-10 | 同一 CSV 批量发放 Credits 提交两次 | 每行只入账一次，项目余额等于 CSV 数量 |
| V1-11 | 课程 `concurrency_cap=2`，3 名学生依次开始实验；停止其中一个 | 第 3 个显示等待（`course_pool_full`），停止后自动启动；教师页等待人数从 1 变为 0 |
| V1-12 | dev 中把 `course_idle_seconds` 设为 600，学生环境保持空闲；另一个环境保持终端连接 | 前者约 10–15 分钟后停止且学生收到通知；后者不停止 |
| V1-13 | 课堂预留 count=2 的时段开始；1 名学生启动环境 | 时段前 10 分钟出现 `hold-<id>` 2 个 Running 占位；学生启动后占位为 1，环境 priorityClass 为 `lw-course-window` |
| V1-14 | 用户在门户添加 SSH 公钥，执行 `lw ssh <容器 id> -- id -u`；再删除公钥后重试 | 60 秒内输出 `1000`；删除 60 秒后认证失败 |
| V1-15 | 用户按"接入实验网络"页接入后，`ssh <机器>.<项目>.dev.labweaver.internal`，再访问其他项目机器的 IP | 前者成功；后者超时；审计页有该连接记录（来源设备、目的 IP 和端口） |
| V1-16 | C/C++ 样例实验分别提交正确、答案错误、超时三份代码；成绩可见性为 after_release，随后发布成绩 | 分数依次为满分、部分分、对应测试点 0 分；发布前学生看不到分数，发布后可见 |
| V1-17 | 三节点路由样例：学生配置正确后提交；另一名学生删除 `lw-probe` 用户后提交 | 前者自动分满分；后者为 `invalidEvidence` 并进入人工复核，不记 0 分 |
| V1-18 | 从外网主机登录门户并打开终端 | 审计中登录与终端事件的 `client_ip` 为该主机公网 IP，不是 haproxy 地址 |
| V1-19 | `deploy/cluster-load-test.py --stage test --environments 100` | 报告同时运行数、其余 Pending 原因、释放后自动启动耗时；Credits 无重复扣费 |
| V1-20 | 浏览器以学生、教师、组织管理员、平台管理员分别走查 M8–M12 全部新页面和 `/help/*`，完成增删改流程 | 每个流程成功，失败路径显示可读原因并链接到手册锚点；截图保存 |

**清理检查**（三条命令都应满足）：
- `rg -n 'python[-_]data|egress_?[eE]xtra' services crates web/src deploy xtask runtime-images containers` 无结果。
- `rg -n 'runtime_class|runtimeClass|RUNTIME_CLASS' crates/contracts web/src` 无结果。
- `rg -n 'labweaver-sandbox' services crates web/src deploy xtask` 只剩 Keycloak client id（及其 audience）。

## Assumptions & contingencies

**可由用户推翻的决定**：
- **产品定位**：目标对象的优先级为管理员 > AI 应用开发者 > 科研 > 教学，只影响文档与默认导航顺序。
- **特权 Docker**：第 7 轮"在特权/非特权间切换"按"特权容器 + Pod 用户命名空间，且只在管理员授权的项目中可用"实现，不提供宿主命名空间的特权容器。
- **GPU 切换权限**：由单一 stage 持有；开发期为 dev，在 M7.4 移交 prod。V100 固定为 VM 直通，页面不提供驱动重绑。
- **机器分组**：每个节点只属于一个分组（`labweaver.io/node-group`）。
- **NFS 与宿主 subuid**：不改 NFS 导出（`/24 no_root_squash`）和宿主 subuid；残余风险只写入 ADR 0020。
- **dev 数据重置**：M7.1 一次性清空 dev 的沙箱与资源验证数据，批准本计划即视为授权本次重置；不涉及 test、prod。
- **Sandbox 用量**：V0 只统计会话数、执行数、会话时长；资源小时与 GPU 小时来自 V1 Credits 计量。
- **工作区与备份**：精简置备的写满风险靠告警处理；Sandbox 工作区不备份。
- **pi 默认模型**：只预填 Strata 地址与模型名，平台不分发 `STRATA_API_KEY`。

**执行中可能出现的情况及预定处理**：
- **S1 失败（Rawfile 卷在 userns 下无法 idmap）**：工作区改用 emptyDir（`sizeLimit=diskGiB`，由 kubelet 驱逐执行），Pod 重建时会话标记 `workspaceReset=true`；在 ADR 0020 与手册中写明。
- **S2 失败**：
  - 嵌套 userns 映射失败：改为 kubelet `userNamespaces.idsPerPod: 131072`，rootless 的 subuid 改为 `<用户>:65536:65536`；逐个 worker drain → 改配置 → 重启 kubelet → uncordon。
  - 若仍失败，或 kubelet 要求 `getsubids`（两台 worker 都没有）：rootless 模式标记为不可用，profile 只能选 none 或 privileged，并报告。
  - overlay2 在嵌套 userns 中不可用：dockerd 加 `--storage-driver=vfs`，在镜像能力和手册中说明磁盘占用会变大。
- **S3 失败**：特权模式返回 409 `capability_unavailable` 并附原因，页面显示不可用；需要特权的用户改用 VM。
- **S4 失败**：GPU 容器改用 RuntimeClass `nvidia`，同时把 `nvidia` 加入 project-pods 允许列表；仍失败则 GPU 容器返回 409 `capability_unavailable`，GPU 只能通过任务或 VM 使用。
- **S5 失败（P40 在 gVisor nvproxy 下不可用）**：GPU 任务返回 409 `capability_unavailable`，不改用 runc。
- **S6 失败（virt-launcher 被 baseline 拒绝）**：所有项目 Namespace 改为 `enforce: privileged`（`worker-boundary` 相应放宽），由 `project-pods` VAP 约束全部非 KubeVirt、非 CDI 的 Pod。
- **S7 失败（buildkitd 不能在 gVisor 中运行）**：build 类任务改用 `labweaver-user` + rootless BuildKit，使用 `user-nested` 的 Localhost seccomp/AppArmor，仍经 Kueue 排队；在 ADR 0020 中记为"任务运行在 gVisor"的唯一例外。
- **部署时 `.158` 仍不能直连出网**：只有带 `egress-direct` 标签的节点接收 `none` 以外策略的工作负载；某节点组内没有可直连节点时返回 409 `egress_unavailable`；P40 上的工作负载只能使用 `none` 策略，在手册中写明。
- **lxc 没有 `ubuntu:noble:amd64:cloud` 的 `disk.qcow2`**：V0-5 改为上传官方镜像 `https://cloud-images.ubuntu.com/noble/current/noble-server-cloudimg-amd64.img`，用同目录 `SHA256SUMS` 校验。
- **V100 guest 驱动**：cloud-init 运行 `ubuntu-drivers install --gpgpu nvidia:580-server`；该分支不存在时，改用 `ubuntu-drivers list --gpgpu` 对该设备给出的最新 `-server` 分支。
- **Strata 在 V0-13 不支持 tool calls**：验收改用 `.63` 上的 Ollama `qwen3.6:27b`（`http://127.0.0.1:11434/v1`）。
- **KubeVirt 子资源所需动词不止 `get`**：按 `kubectl auth can-i` 结果补充 `lw-resource-project`。
- **下载内容**（Node tarball、npm 包、helm chart、lxc 与云镜像）：校验 sha256 后各自放入新的空目录，按数据处理；脚本放在其他目录，Python 用 `-I` 运行。
- **S8 失败（VM 未收到 option 121 路由）**：VM 的访问网卡改由 cloud-init `networkData`（v2）写静态地址和到路由子网的路由；镜像能力 `cloudInit=false` 的 VM 不接入访问网络，页面说明原因。
- **S9 失败（集群内调用无法经 haproxy 访问 Keycloak）**：在 `lw-identity` 部署一个使用公网入口同一锁定 haproxy 镜像的 Deployment `keycloak-internal`（TCP 转发并 `send-proxy-v2`），CoreDNS 增加 `hosts` 条目把 `keycloak.labweaver.2018wzh.top` 解析到其 ClusterIP；Keycloak 仍只接受 PROXY 连接。
- **S10 失败（客户端不能直连 DERP/STUN）**：保留 Headscale 内置 DERP 经 443 中继（Gateway 直通），手册写明延迟更高；若 443 也不通，V1 实验网络标为不可用并报告，不改用其他 VPN。
- **S11 失败（`trivy vm` 在 gVisor 中不可用）**：VM 镜像显示"未扫描"，容器镜像扫描不受影响；在手册中写明。
- **VM 公钥 60 秒内未生效**：qemuGuestAgent 实测生效时间不超过 5 分钟时，手册与页面提示写实测值；超过 5 分钟或不生效时，该镜像能力 `guestAgent` 置为 false，改用创建时 `noCloud` 写入，页面提示公钥变化需重建 VM。
- **SMTP、统一认证或异地存储未提供部署输入**：对应功能不启用（无邮件、只有本地账号、只有同站点备份），在 prod 完成报告中列出，不阻塞 V1 上线。
