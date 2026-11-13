# LabWeaver 开发约定
产品与架构决定见 [ADR 0019](docs/adr/0019-general-resource-and-sandbox-platform.md) 和 [v3 重构执行计划](docs/plans/labweaver-v3-plan.md)。产品目标不代表已实现能力。进度和实际测试结果写在本地提交说明与完成报告中，配置与操作步骤放相应文档。
## 产品与服务
LabWeaver 是通用资源与 Sandbox 平台，服务教学、科研、环境配置和资源管理。产品接口、页面、配置、镜像和参考客户端不绑定特定学校或上游模型平台；不开发另一个网页聊天产品。
保留六个独立构建/部署的服务域：`resource-service`、`sandbox-service`、`supervisor-service`、`workspace-service`、`experiment-service`、`access-gateway`。Resource 的 API 与每集群 worker 是同 crate 的进程角色。不得未经产品决定合并为单体或删除其中任何域。
核心能力：原生容器/KubeVirt 资源、可独立交付的 Sandbox（REST/MCP/文件/执行/终端/工件）、多资源 Workspace 与模板、原生 pi 协作、Experiment 教学与确定性评测、VM 镜像与 Kueue Task、附属网络、真实 GPU、Credits 计费、Supervisor 运维。执行后端为 Kubernetes/KubeVirt；Slurm 为未来方向，不保留空运行实现。
Project 是基本归属，角色 `owner|editor|viewer` 加 `platform_admin`；教师/助教/学生只属于 Experiment。Sandbox、Workspace、Experiment 通过 Resource 的同一资源/执行/文件实现组合，不复制整套实现。
## 协作与交接
本地 Git 是唯一版本真源：集成分支 `refactor/labweaver-v3`，后端/前端各用独立工作树。不依赖 GitHub Issue/PR/Actions，不 fetch/push，不改写其他分支历史。任务输入写清工作包、契约提交、允许修改范围、验收条件和已知限制，不使用无限范围指令。
后端负责服务、公共契约、生成 SDK（`@labweaver/client-sdk`）、数据库、部署、运行镜像和跨模块集成；前端负责界面、交互、前端测试和用户操作说明。后端先给出接口、权限、状态/错误语义和生成 SDK，前端消费真实契约，不手改生成文件、不补模拟业务后端。接口缺口交回后端修改真源。共享契约、迁移和锁文件由单一写入者串行整合。
作者不自行把自己的工作宣布为验收通过；验收以真实集群测试与浏览器场景结果为准。
## 架构
每个领域只有一个权威业务实现。允许共享具体函数、结构体、模块和基础设施实现，不为保持“分层完整”增加 Adapter/Provider/Registry。
只有真实替换边界或多个当前实现需要接口。没有消费者的未来兼容层、模拟产品、占位服务和空实现应移除。
组合入口只加载配置、组装依赖、启动处理循环和停止资源。`--mode` 选择进程角色可以保留，但不得在各角色中复制生命周期。测试和生产共享正确性语义。
PostgreSQL 保存业务事实，每个 schema 只有一个写入服务。后台工作用持久待办、短 claim、Kubernetes watch 与 Job；不部署旧 NATS 链，普通读取不经消息队列。保留幂等、条件更新、代次、取消和资源回收。不得持锁等待 LLM、构建、集群调用或人工审批，不新增通用分布式事务框架。
同一 Kubernetes 资源/字段有一个明确管理者。Resource 管资源实际运行、执行、文件、工件物理目录、用量和费用；场景服务只保存自己的 owner 事实与绑定，不维护第二套资源状态。
## Agent、实验与安全
平台的 Agent 协作使用原生 pi（固定版本），模型 BYOK/OAuth 由 pi 原生管理；平台不复刻 Agent loop、会话格式或 MCP 管理。Agent 计算资源不持集群管理员、全仓库或宿主机权限，不把自然语言当成平台管理命令。
无法满足目标明确失败；不得静默替换为更弱目标或固定成功。LLM 不写确定性数值成绩。冻结提交与实时 Probe 明确区分输入版本、运行实例和观察时间。
学生可以修改实验要求的运行实例、源码和 guest 配置；不能修改共享基线、隐藏评测规则或其他人的资源。
用户代码视为不可信。普通用户容器为 Pod 用户命名空间（`hostUsers:false`）内的非特权 runc Pod；队列任务用 gVisor；需要内核/特权的实验用 KubeVirt VM。特权 Docker 只授予管理员指定的项目，且必须在 Pod 用户命名空间内。不提供宿主命名空间的特权容器。配额不足不降规格或换运行时。
身份、权限、资源限额和版本完整性必须真实实现。内部服务使用 Keycloak client credentials（audience `labweaver-<service>`），原始调用方 token 单独传递并由下游验证；服务端 TLS 保护令牌传输。禁止固定 principal、未签名身份头、no-op 扫描、空测试返回 Ok、假 mTLS。开发/测试/生产不得切换正确性标准。
Secret、访问 Token、私钥和未授权用户内容不进入 Git、镜像或普通日志。保留正常诊断上下文，按权限访问详细日志。
## 计费与用户体验
计费是 Resource 内的真实业务模块：项目 Credits，管理员发放、转移、调整、冲正，不接支付网关。费率版本不可覆盖，用量区间按资源代次去重，未知计量不伪装为零，停止请求不等于资源已释放。余额不足拒绝新建/重启，已有资源允许欠额继续计费。付款项目在资源创建时快照。
用户通过单一应用导航进入任务，项目上下文跨页面保持一致；角色权限控制可见操作。普通用户不需要理解 Kubernetes 对象、内部代次或部署细节。管理员获得真实可用的表单、校验和影响提示；YAML 可作高级入口，与表单共用同一 DTO 和 manifest 端点。
长任务提供可查询状态、取消、结果与可读错误，进度未知不制造百分比。不可逆或会重启的变更提前说明。刷新和重试不得导致重复资源或重复账单。
## 开发、测试与交付
本机编辑和编译（固定 Rust/Node/BuildKit），行为测试在现有三节点集群的 `lw-dev`/`lw-test` 运行，`lw-prod` 只接受同一 digest 的提升和有限 smoke。命令入口为 `cargo xtask cluster {bootstrap,build,apply,test,smoke,promote}`，以实际实现为准，不把未创建命令写成已可用入口。
开始修改前读取受影响源码、当前分支与工作树，保护已有未提交改动（含 `docs/reviews/`、`.private/`、`.auth/`、`.env`）。当前无外部消费者，可破坏性更新全仓调用者并清理旧版本，不保留 v1/v2 兼容外壳。首次切换的旧业务数据清空授权只适用于一次；以后升级走顺序迁移，不清库。
常用本地检查（包名按实际范围选择）：
```sh
cargo fmt --all -- --check
cargo check -p <package> --locked
cargo clippy -p <package> --all-targets -- -D warnings
pnpm --dir web lint
pnpm --dir web typecheck
```
同一工作包内不边改边跑全套检查；合并真实前后端调用链后运行一次对应集群 suite 与浏览器场景。删除仅锁定类型名、文案、旧文件路径或架构层存在的测试；保留输入、权限、状态、评分、计费、恢复和清理的行为保护。生成代码从单一真源产生。
集群级维护、删除、部署只在计划明确的范围执行：不降级/重置 Kubernetes、不换主 CNI、不格式化磁盘、不整目录删除存储根，不停宿主 Ollama/Strata/模型文件/WireGuard/代理隧道。
完整用户手册、部署运维手册和 API 说明属于交付范围，只描述实际已实现行为。完成报告写改了什么、实际测试结果和未验证风险。
GPU 独占、时间片、VM 直通按现有硬件真实验收；MIG、未授权 vGPU 和跨集群运行明确标为未实测，不以 Mock 或非官方授权替代。
