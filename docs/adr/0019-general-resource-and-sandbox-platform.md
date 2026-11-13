# ADR 0019：通用资源与 Sandbox 平台

状态：维护者批准的现行方向，取代 ADR 0015–0018 及 [Sprint5 重构方案](../plans/sprint5-refactor-plan.md) 的服务划分、Agent 后端和开发流程。实施步骤与验收见 [v3 重构执行计划](../plans/labweaver-v3-plan.md)。

## 决定

服务域固定为 `resource-service`、`sandbox-service`、`supervisor-service`、`workspace-service`、`experiment-service`、`access-gateway`，各自独立构建部署。旧 Control、Environment、Agent、Evaluation、Access 服务的有效能力迁入新域后删除，不保留转发壳。

Resource 是 Kubernetes/KubeVirt 资源、执行、文件、终端、工件物理目录、用量和 Credits 的唯一权威。Sandbox、Workspace、Experiment 只保存自身场景事实和对 Resource 稳定 ID 的绑定，通过服务身份调用 Resource。Supervisor 管项目、成员、外部调用方映射和操作汇总。Gateway 负责浏览器会话、路由和数据面连接。

PostgreSQL 每环境一个业务库，schema `platform/resource/sandbox/workspace/experiment/access` 各有单一写入服务。后台工作用持久待办、短 claim、watch 和 Job，不部署 NATS。

Agent 协作改用原生 pi `@earendil-works/pi-coding-agent@1.5.2`，平台只提供运行环境、MCP 与扩展；取代 ADR 0007/0017 的 Claude Code 唯一后端与候选审批链。

交付分两次提升到生产，范围与运行时以 [平台交付计划](../plans/labweaver-platform-delivery-plan.md) 为准，隔离方式见 [ADR 0020](0020-runtime-storage-isolation.md)。V0：Sandbox（REST、Streamable HTTP MCP、文件、执行、终端、工件，可选 sudo、rootless/特权 Docker）、命名出网策略与附属网络、KubeVirt VM 与控制台、GPU 三种模式、Kueue 队列任务、镜像目录、用量报表及对应管理和门户页面。V1：账号与组织、资源池与申请、Credits、通知与审计、Workspace 与模板、原生 pi、实验网络、Experiment 教学与评测、多集群目录、Supervisor 运维、监控告警、备份恢复与门户手册。

开发以本地 Git 为真源，不依赖 GitHub Issue/PR/Actions；行为测试在现有三节点集群的 `lw-dev`/`lw-test`，`lw-prod` 只接受同一镜像 digest 提升。

## 代价

首次切换不可逆清空旧业务数据和旧部署；保留 Kubernetes/网络/存储底座与宿主模型服务。NFS 与单控制面仍为单点；MIG、未授权 vGPU 与跨集群运行在现有硬件上无法实测。
