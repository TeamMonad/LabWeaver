# 产品需求

LabWeaver 是通用资源与 Sandbox 平台，服务教学、科研、环境配置和资源管理。现行方向见 [ADR 0019](../adr/0019-general-resource-and-sandbox-platform.md) 与 [ADR 0020](../adr/0020-runtime-storage-isolation.md)，范围与验收见 [平台交付计划](../plans/labweaver-platform-delivery-plan.md)。目标不表示已经实现。

## 产品定位

运行在学校自有服务器上的 AI 与实验算力平台。项目、配额、镜像与审计只有一套，同时服务三类场景：校内 AI 应用的代码执行沙箱；科研 Workspace（容器 + VM + GPU + 私有网络）；课程实验（每人一个环境、冻结提交、确定性评测）。

目标对象按优先级：

1. 平台管理员（学校、学院或实验室 IT）：把异构旧硬件（P40、V100、裸机 KVM）变成可分配、可计量、可审计的资源，在一个界面管理节点分组、GPU 模式、镜像、出网策略、队列和配额。
2. 校内 AI 应用开发者：通过 REST/MCP 为模型提供有状态沙箱（文件、终端、工件、密钥注入、可选 Docker），数据不出校。
3. 科研用户：自助获得容器、VM、GPU 与私有网络拓扑，排队运行 GPU 批任务，用原生 pi 协作。
4. 教师、助教与学生：教师发布带 VM 或网络拓扑的实验；学生使用个人或小组环境、冻结提交，获得确定性评分；提供成绩册与申诉。

差异化：

- 全自托管并复用旧 GPU。E2B 开源运行时可自托管但只支持 CPU（https://docs.e2b.dev/faq/gpu-support）；Daytona 开源版用 Docker Compose 部署，GPU 沙箱属于其云服务（https://www.daytona.io/docs/en/oss-deployment 、https://www.daytona.io/docs/en/gpu-sandboxes/ ）。LabWeaver 运行在本校 Kubernetes 上，以独占、时间片、VM 直通三种方式共享现有 GPU，并配有配额与 Credits。
- 一个资源模型覆盖容器、完整 VM、GPU、附属网络与队列任务。操作系统、网络和安全课程需要 VM 与网络拓扑；nbgrader 面向 notebook 评分（https://nbgrader.readthedocs.io/en/latest/user_guide/what_is_nbgrader.html ）；HAMi 只解决 GPU 切分（https://project-hami.io/docs/faq ）。
- 按风险分层隔离：AI 生成的代码运行在 Pod 用户命名空间内的非特权容器中；不可信批任务运行在 gVisor 中；需要内核或特权的实验使用 KubeVirt；特权 Docker 只授予指定项目。
- Agent 原生但不越权：提供 REST/MCP 与原生 pi；模型不持有集群权限，也不生成数值成绩。
- 教学保真：提交冻结，每次评测一个 Job，结果协议固定；平台故障不记零分。

边界：不做网页聊天产品、支付网关、Slurm、跨集群调度和完整的 CTF 赛事运营；不提供按显存切分 GPU（时间片没有显存隔离，页面明示）。

## 用户与主流程

| 用户 | 主流程 |
| --- | --- |
| 管理员 | 管理节点分组与 GPU 模式、镜像、出网策略、队列与配额，配置资源池/费率、审批、查看用量费用和处理故障 |
| AI 应用开发者 | 登记应用，经 REST/MCP 创建沙箱、注入环境变量与密钥、执行代码、读写文件、下载工件、按用量对账 |
| 科研用户 | 选择项目、模板或软件需求、资源和时长，创建容器/VM/GPU/网络，排队运行任务，连接、续期和回收 |
| 教师 | 上传材料、配置环境与评分、预览、发布实验、查看结果与成绩册 |
| 学生 | 打开实验、启动或继续、终端/桌面/SSH 工作、提交、查看确定性评测与反馈 |

普通用户无需理解 Provider、NATS、Kubernetes 对象和内部 revision。高级配置使用真实表单与服务端校验；YAML 可作高级入口，不是唯一入口或第二配置真源。

实验扩展主要增加模板、脚本或镜像包与行为测试。xv6、受控安全实验和 CTF 用于检验通用性，不增加专用业务服务或 RuntimeKind。

GPU 模式包括独占、MIG、容器时间片、VM 直通和官方支持且获授权的 VM vGPU。规格展示共享方式、隔离、显存和硬件限制。现有硬件无法实测 MIG、vGPU 与跨集群运行，须明确标注。未知用量不能伪装为零。

项目 Credits 支持发放、转移、调整和冲正，不接真实支付。按实际分配量×真实时长计费，费率版本不可覆盖；余额不足拒绝新建/重启，已有资源可欠额继续运行。外部调用方和课程可指定统一付款项目，资源和权限仍按项目隔离。

服务域为 Resource、Sandbox、Supervisor、Workspace、Experiment 和 Access Gateway。Slurm、通用多环境 DAG、支付网关和完整 CTF 竞赛运营延后，不保留空实现。

完整用户文档、部署运维文档和 API 使用说明与功能一同交付。测试关注可完成的用户旅程和失败行为，不以重复报告或状态表维护进度。
