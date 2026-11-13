# LabWeaver 通用资源与 Sandbox 平台重构执行计划

> V0/V1 范围与运行时以 [labweaver-platform-delivery-plan.md](labweaver-platform-delivery-plan.md) 为准。

## Context

将本地基线 `274bdeacb378eba005d4e1f52997b7c4dd7fdf9f` 的 LabWeaver 直接替换为 Rust/Axum + Vue 的通用资源平台，先交付可独立运行的 Sandbox V0，再完成 Workspace、Experiment、原生 pi、VM、网络、GPU、Credits 和 Supervisor 的完整 V1 软件实现。产品接口、页面、配置、镜像说明和参考客户端均不绑定特定学校或上游模型平台；不开发另一个网页聊天产品。保留本地 Git，取消 GitHub Issue/PR/Actions/推送作为工作前提；本机编辑和编译，在现有三节点集群的独立开发、测试、生产 Namespace 运行和验证。首先修复控制面并不可逆清空获准的旧业务层，保留 Kubernetes/网络/存储底座和明确保留的宿主服务；硬件与多集群验收边界见末节。

## Approach

### 1. 固定执行权限、模型分工与本地交接

1. 主代理只做拆分、派工、接口裁决、只读审查和验收调度，不编写业务实现；`slow` 负责前端，`smol` 负责后端、基础设施、契约、运行镜像和集成验证。已查配置中的实际选择器：前端 `ljlvink/claude-opus-5-5:high`，后端 `ljlvink/gpt-6.1-sol:high`。不使用当前 `.omp/agents/lw-frontend.md` / `lw-backend.md` 中写死的 `ecnu/ecnu-max:high` 冒充它们。
2. 执行初始化时更新这两个代理的模型与任务说明，移除旧 Epic、强制 origin fetch/PR 和禁止本次授权部署的任务模板；这是派工配置，不是业务代码。前端代理必须具备实际浏览器验证能力，后端代理具备 bash、生成工具与部署能力。若发现代理模型未按上述选择器启动，停止该代理而不是换模型继续。
3. 本地建立 `refactor/labweaver-v3` 集成分支及两个独立工作树 `../LabWeaver-wt/v3-backend`、`../LabWeaver-wt/v3-frontend`；不 fetch/push、不重写既有分支。当前 `docs/reviews/` 是用户未跟踪内容，整个目录原样保留；`.private/`、`.auth/`、`.env` 不进版本控制、不作为“全仓重构”删除目标。
4. 后端独占 `services/`、`crates/`、`access-gateway/`、`migrations/`、`schemas/`、`xtask/`、`deploy/`、`runtime-images/`、`packages/client-sdk/`、`packages/pi-labweaver/`、后端测试、根 Cargo 文件与生成的 Web SDK。前端独占手写 `web/` 源码/页面/组件/测试、前端依赖与界面手册。后端先交付可运行接口和生成物；前端消费同一个契约提交，不手改 SDK，不补业务 Mock。
5. 同一工作包内不边改边跑全套检查。合并该包的真实前后端调用链后，调度一次对应的集群测试与浏览器场景；失败直接修复，不反复运行无关检查。共享契约、迁移和锁文件按后端单一写入者串行交接；前后端只有在文件范围独立时并行。
6. **现行约定切换门槛**：本计划要求的六个新域、原生 pi 和本地开发流程与已加载旧约定存在冲突。先由具备相应权限的维护者将项目现行架构/开发约定切换为这里的产品决定，并使新执行上下文加载该约定；保留身份、权限、事务、真实资源、数据清理授权和保护用户改动等正确性要求。若执行上下文仍以不可覆盖的上级指令强制旧六服务、Claude-only 或 GitHub 流程，不得由实施代理自行忽略，也不得开始与其冲突的删除/替换；报告这一确切执行前提。规划批准不是绕过上级指令的机制。
7. 实施依赖固定：约定/派工就绪→步骤2维护清理→步骤3底座与步骤4–7后端共同形成可运行基础→步骤8前后端闭环和V0部署→步骤9容器型Workspace→步骤10原生pi→步骤11–12的VM/网络/GPU能力→步骤13教学评测与步骤14Credits→步骤15完整运维/恢复/生产切换。后端交付每批契约后，slow可独立推进该批UI；同一个smol按上述依赖串行整合共享后端，不同时改同一真源。V1所需的原生VM/GPU节点准备按步骤3提前完成，但不得把该准备当作完整产品验收。

### 2. 先恢复可盘点的控制面，再清空获准业务层

**已实测管理入口**：本机 `.63` 是 `v1-cp-63`，用户 `wzh` 可 `sudo -n`；工作节点使用 `ssh dase@49.52.27.97`、`ssh dase@49.52.27.158`，均已确认可免密码 sudo。使用本机 `/etc/kubernetes/admin.conf`，API 为 `https://49.52.27.63:6443`；不使用失效的旧部署账号，不把本机 Kind 当作目标集群。

1. 后端先在维护步骤中修复已确定的 kubelet 故障：日志显示 Kubernetes `v1.35.10` 因 `/dev/sda2` swap 开启而反复退出，6443 没有监听。执行前比较 `MemAvailable` 与当前 swap 已用量，至少留下 8 GiB 余量；不够时不关闭受保护模型服务，停止这一维护动作并报告容量。充足时关闭该分区 swap，禁用/屏蔽解析到同一设备的 swap unit；`/etc/fstab` 的两个 swap 条目已注释，不重复追加。保留 `.63` 实际 CRI 地址 `unix:///var/run/crio/crio.sock`；不要误用 Docker 的 containerd socket（已实测不提供 CRI v1）。让 kubelet 恢复，确认 API `/readyz`、三个节点和系统网络/存储控制器健康，再进行任何业务删除。
2. 不降级 Kubernetes 到旧锁文件的 `v1.35.6`，不重建 etcd、不 `kubeadm reset`、不换主 CNI、不格式化磁盘。修复 swap 后仍不能恢复控制面时，先定位实际新增错误；在无法获得权威 Kubernetes 库存时，不以 CRI/缓存清单代替 API 执行批量删除。
3. 删除前仅保存重建材料到本机仓库外`/home/wzh/.local/share/labweaver/rebuild-inputs/`（新增、0700，文件0600）：TLS/CA、Gateway/HTTPRoute和`labweaver-public-entry`配置、基础设施Helm values、PV后端映射及访问凭据。已知Cloudflare root-only locator为`/var/lib/labweaver/.private/tls/cloudflare.env`，先检查可读与有效性，秘密只在受保护位置转移，不输出到日志/计划/Git。保留`kube-system` UID作此次集群身份；不备份旧业务数据库/用户文件。
4. API 恢复后列出全部 Namespace、Helm release、namespaced 资源、集群级绑定/CR、PVC/PV、Ingress/Gateway/HTTPRoute、NFS/hostPath 实际位置。冻结本次删除目标的 kind/namespace/name/UID 与存储后端映射。以下按明确类别生成删除清单，不依赖旧 installation-id 必须存在：
   - 删除旧业务 Namespace：`labweaver-system`、`labweaver-data`、`labweaver-demo`、`labweaver-evaluation`、`labweaver-build`、`labweaver-llm`、`labweaver-gpu-license`、`keycloak-system`、`harbor`，以及所有旧 `lw-env-*`；不存在则记为已不存在。
   - 其他非系统Namespace必须同时列入本次冻结清单、能以工作负载/Helm owner/引用证明是旧业务才删除；不能证明的保持不动并列为未获确认资产，不能因此宣称整群已清干净。`default`保留，删除其中明确旧业务/探针/node-debugger对象，保留默认账号/CA和kubernetes Service。
   - 保留`kube-system,kube-public,kube-node-lease,metallb-system,local-path-storage,cert-manager,kubevirt,cdi`及实际CNI/CSI/存储operator的控制器、CRD、RBAC；同时保留作为基础入口的`labweaver-public-entry`，旧应用路由单独删除。仅删除明确旧应用专属的系统Namespace对象，不能按标签前缀整批删除底座。
   - 保留`RuntimeClass/labweaver-sandbox`、worker containerd/runsc、`kube-system/nvidia-gpu-device-plugin-*`及其ConfigMap，用户VM/VMI/DataVolume/PVC/Job先清再处理应用残留。对保留对象记录UID/spec及旧installation-id；v3 bootstrap按已记录UID接管管理字段并移除旧installation-id门禁，旧playbook的所有权断言一并改成此次明确对象/配置归属，不能靠造同名installation-id绕过。CoreDNS旧harbor.lab.lan/buildkit段在Harbor重建后移除或改为新入口，不留下失效IP。
5. 删除顺序固定：停止旧业务 API/后台写入和宿主 `labweaver-{postgres,nats,minio}-forward` → 关闭旧用户入口与运行计算/VM → 等待卷解除挂载 → 删除业务 Helm release/资源和业务 Namespace → 删除对应 PV 后端数据 → 删除专属集群级残留。Kubernetes 删除使用观察到的 UID precondition；不循环强删 finalizer。卡住时查明对应 controller/挂载原因并处理该资源，不把 `Terminating` 当作已回收。
6. `.158` NFS 导出 `/srv/nfs/k8s` 的服务与导出根保留，仅移除步骤 4 中确认为旧业务卷的子目录；`local-path` 同样按 PV 记录清理具体子目录。禁止 `rm -rf /srv/nfs`、`/var/lib/kubelet`、`/var/lib/containerd`、`/var/lib/containers` 或任意整盘擦除。额外磁盘 `.63 /dev/sdb`、`.97 /dev/sda`、`.158 /dev/sdb` 均不在格式化授权内。
7. 清理旧本地开发资产：精确删除 `labweaver-local-40794ba4a7c8-control-plane`、对应 registry、旧 LabWeaver buildx builder、被测试代码标识为 LabWeaver 的已退出测试容器/卷以及旧项目专属缓存；先通过 Docker labels/mounts确认归属，不因随机容器名或镜像是 PostgreSQL 就全局 prune。查不到归属的容器不删除，并列出为未获确认资产。删除旧 `/etc/hosts` 中 LabWeaver 动态 Pod/Service IP 绑定及旧门户 VIP 覆盖，保留节点记录、非本项目域名和系统网络配置。
8. **始终保留**宿主 Ollama、Strata 模型路由、模型文件、`labweaver-proxy-tunnel`、WireGuard、SSH、开发工具、本地源码和用户其他目录。旧 `labweaver-llm` Kubernetes 代理可删，不能据此停宿主模型。保留 DNS/TLS/外网代理接入所需的配置。
9. 完成判断：权威 API 中旧业务 Namespace/工作负载/PVC 不再存在、映射的旧业务存储数据已删、旧入口不可访问；系统底座和上述宿主服务仍可用。此时才开始新平台部署。不要原样运行 `94-platform-clean-redeploy.yml`：它只覆盖旧 installation-owned 平台范围，不等于这里获准的整群业务层清理；仅提取 `labweaver_owned_scope_wipe.py` 中具体对象身份和删除机制。

### 3. 建立三个隔离环境和最小新构建入口

1. 环境为`lw-dev/lw-test/lw-prod`，独立业务DB、realm/client、S3凭据/桶、账号和投影；项目Namespace为`lw-{stage}-p-{projectUuidSimple}`，有stage/project-id标签。worker对项目资源用namespaced RoleBinding；Namespace、Kube-OVN Vpc/Subnet、ClusterQueue/ResourceFlavor等集群级写入由bootstrap的ValidatingAdmissionPolicy按SA绑定stage，并同时约束create/update/delete的名字`lw-{stage}-*`、stage标签及旧对象身份；删除不能靠缺newObject绕过。禁止worker改其他stage或创建任意RBAC授权，测试Job无cluster-admin。项目命名与VPC/Subnet命名一并遵循此前缀，不能只在应用代码检查隔离。
2. 通用底座选择 PostgreSQL 17、Keycloak 26.7、S3 兼容 MinIO、现有 Cilium/MetalLB/Gateway API、NFS CSI 与 local-path、现有 KubeVirt/CDI。基础版本/摘要复用 `deploy/versions.lock.yml` 已有条目；新增组件另在同一锁文件登记，不建立第二份版本真源。保留三节点现有 OS 和 K8s 版本，不因新版软件需求自动升级节点。
3. 新chart `labweaver-foundation`以显式postgres/minio/identity/registry enable flags部署依赖，`labweaver` chart部署业务。bootstrap先在`lw-ingress`重建Cilium Gateway/TLS和服务HTTPRoute，保留`labweaver-public-entry`的节点监听并转向新Gateway；再用已锁上游镜像在`lw-registry`重建Harbor（registry/trivy用nfs-rwx，DB/redis用local-path）、在`lw-identity`重建Keycloak。修改现有`82-public-ingress.yml`、`95-harbor.yml`为新Namespace和values入口，不能直接运行旧默认值恢复旧安装。初始管理员/robot凭据新生成到受保护文件并注入Secret。分别为`.97/.158` containerd hosts.toml及`.63` CRI-O registries.conf/certs.d配置同一Harbor CA与凭据，验收三节点按digest拉取；不切换CRI。只有registry推拉和OIDC discovery成功后才能cluster build。各stage foundation只启用其业务DB/S3，公共operator仅安装一次。
   V0底座bootstrap还必须完成两项：按现有锁在`.97/.158`核实/安装containerd runsc handler与`labweaver-sandbox` RuntimeClass（只选这些worker），并安装步骤15固定的Prometheus栈作为V0真实指标源。首次生产数据库/备份落盘前，提前执行步骤12中`.97`V100的隔离组核对和vfio-pci宿主准备；其后的真实VM/API验收留到步骤11–12，不能先部署生产主库再为同一GPU切驱动。
4. 新增 `deploy/profiles/{dev,test,prod}.yaml`。开发/测试 API 各 1 副本；生产 API/Gateway/Web 2 副本、跨 worker 调度，Resource worker 2 副本以 Kubernetes Lease 选主。生产 PostgreSQL 用锁文件已有 CloudNativePG，2 实例分布 `.97/.158`，各用独立 local-path PVC；开发/测试 1 实例。共享文件和 MinIO 使用现有 NFS，明确存在 `.158` 存储单点；不引入 Ceph。
5. 门户主机名固定`dev.labweaver.2018wzh.top`、`test.labweaver.2018wzh.top`、`portal.labweaver.2018wzh.top`，Harbor为`harbor.labweaver.2018wzh.top`，身份入口为`keycloak.labweaver.2018wzh.top`。复用入口机制但在`lw-ingress`重建已被业务清理删除的Gateway/route；去掉本机旧portal VIP覆盖。共享Keycloak位于`lw-identity`，realm固定`lw-dev/lw-test/lw-prod`，client/user按realm隔离，不恢复旧身份数据。
6. 运行应用使用与门户不同的注册域内专用入口基域：`dev.runtime.labweaver.2018wzh.top`、`test.runtime.labweaver.2018wzh.top`、`runtime.labweaver.2018wzh.top`；每个 endpoint 独立主机。DNS/TLS 通过已保留的 DNS-01 凭据配置 wildcard，Portal Cookie 不设置 Domain。凭据不可用时不开放未加密生产入口，先完成内部测试并报告具体缺少的 Secret/locator。
7. 精简 `xtask/src/main.rs`，新增 `xtask/src/cluster.rs` 实现下列**待新增命令**，它们不是现有可执行入口：
   - `cargo xtask cluster bootstrap --stage <stage>`：在首次清理通过后，先用上游已锁镜像安装公共operator、TLS/入口、`lw-registry` Harbor和`lw-identity`，再建stage依赖、realm、client、初始管理员及受保护凭据文件；验证registry登录/推拉和OIDC discovery后结束，不构建/运行新业务镜像。生产只创建管理员入口，测试用户/consumer仅在dev/test创建。
   - `cargo xtask cluster build --stage <dev|test|prod>`：本机使用固定 Rust/Node/BuildKit 构建运行镜像、前端及测试 runner，推送 Harbor，输出本阶段镜像 digest 清单。
   - `cargo xtask cluster apply --stage <stage> --features <sandbox|full>`：按 profile 安装依赖、执行单次迁移 Job、部署该阶段 digest；只修改该环境与其项目 Namespace，集群级组件仍走明确的 Ansible 步骤。
   - `cargo xtask cluster test --stage <dev|test> --suite <contracts|sandbox|workspace|experiment|credits|network|vm|gpu|recovery|web>`：在指定Namespace运行有时限的真实测试Job并返回原退出码，不接受prod。另提供`cargo xtask cluster smoke --stage <stage>`，只操作专属verification项目的一次OIDC登录、sandbox创建/执行/产物/删除回读，禁止节点、配额、组件故障注入；这是部署后的有限canary，不运行完整破坏性suite。
   - `cargo xtask cluster promote --from <dev|test> --to <test|prod> --features <sandbox|full>`：同一批 digest 换环境配置部署，不重新构建、不复制业务数据。迁移失败则不切应用，不自动清库/降级数据。
8. 在本机Docker中用固定Rust builder（与runner相同glibc/系统库）运行`cargo test --no-run --message-format=json --locked`，取实际executable路径；runner以相同`/workspace`路径携带测试运行需要的migrations/fixtures/包目录，不能只复制二进制。测试清单从Cargo JSON和test binary `--list`生成；行为运行只在集群。dev/test各创建独立测试DB角色，限本环境PostgreSQL的CREATEDB权限，每个用例独立数据库，结束删除自己的库，禁止testcontainers。Web/Vitest/真实浏览器也在测试Job运行；本机仅通过受限CDP驱动/取图。smoke使用专属小额Credits verification项目/服务身份，账务仍真实记账，不给普通测试脚本生产管理员权限。
9. 保留`cargo xtask contracts generate`→`pnpm --dir web contracts:generate`的单一生成链，Rust仍生成`schemas/openapi/labweaver-public.v1.json`；将`web/openapi-ts.config.ts`输出改为`../packages/client-sdk/src/generated`，包名固定`@labweaver/client-sdk`，Axios SDK同时供Web、参考客户端和pi扩展使用。迁移全部`generated/contracts`导入到该包，删除旧`web/src/generated/contracts`，不保留重导出别名或两份SDK；`normalize-generated-options.mjs`传新outputRoot，`contracts-check.mjs`检查同一新目录。SDK构建为ESM JS+类型声明；Web以本地file依赖消费，包定义/生成物后端负责，前端依赖锁文件由前端单写者更新。删除无人消费的旧部署打包/审批证明链、Kind脚本和GitHub工作流入口，不套入新cluster命令。

### 4. 按新领域重建服务、数据库和公共契约

1. 最终服务域固定为 `resource-service`、`sandbox-service`、`supervisor-service`、`workspace-service`、`experiment-service`、`access-gateway`，分别可构建/部署；Resource 的 API 和 per-cluster worker 是同 crate 的进程角色。共享 crate 保留具体的 `contracts`、`auth`、`artifact-store`、`telemetry`，将 `persistence-sqlx` 收敛为 `persistence`；不建立通用 Adapter/Provider/Registry 层。
2. 新增场景目录按上述名称创建；现有 Control/Environment/Agent/Evaluation/Access 的有效能力按下面各步骤迁入。新入口完成并接好调用方后，移除旧 `services/{control,environment,agent,evaluation,access}-service` 的 Cargo members、部署、旧 schema、路由和后台循环，`crates/task-execution` 的实际 Job 操作迁入 Resource/task 后删除该 crate。提取期可从固定 Git 基线读取源码，不保留旧服务转发壳或 v1/v2 兼容路由。
3. `access-gateway` 必须吸收 `services/access-service` 中真正的 HTTP/BFF/WS/流式代理实现；旧 `access-gateway/src/main.rs` 主要是 OpenSSH authorized-keys/force-command 工具，不能只保留它而丢掉数据面。Gateway 负责认证入口、浏览器会话、路由和连接，不保存第二套场景业务。
4. PostgreSQL 每环境一个业务数据库，schema 写入 owner 固定：
   - `platform`：projects、memberships、service_clients、external_subjects、site_settings、user_operations、operations，Supervisor写。
   - `resource`：clusters、resource_locations、resource_projection、operations、executions、terminals、artifacts、usage_intervals、rate_versions、billing_settings、credit_accounts、credit_entries、charges，Resource写；artifacts为唯一物理目录/保留期权威，terminals保存resource/tmux映射，资源和账目保存billingProjectId快照。
   - `sandbox`：sessions、external_bindings、profiles、profile_versions、artifact_bindings、operations，Sandbox写；bindings只关联Resource稳定ID，不复制状态/物理元数据。
   - `workspace`：workspaces、template_versions、resource_bindings、creation_progress、upgrade_previews、pi_sessions、operations，Workspace写。
   - `experiment`：courses、course_memberships、groups、labs、releases、assignments、submissions、evaluation_attempts、grade_adjustments、appeals、operations，Experiment写。
   - Gateway 的浏览器/连接会话用独立 `access` schema，只含身份会话/端点交接事实。
5. 重建 `migrations/bootstrap/`、各新 schema 的 baseline、`migrations/catalog.yaml` 和 readiness 检查；清空授权不意味着每次部署允许清库。以后正常升级走顺序迁移。复用已有事务幂等和 SQLx 具体实现，不复制旧领域枚举/grant。
6. 公共JSON用camelCase、UUIDv7、RFC3339 UTC、字符串decimal和字符串cursor。列表query固定`cursor?,limit?`（默认50、上限200），按createdAt/id降序keyset分页，返回`{items,nextCursor}`，空列表items=[]；cursor仅编码分页位置，每次查询仍加完整权限/过滤条件，非法cursor返回400。错误沿用ProblemDetails的`status,diagnosticCode,detail,requestId,violations`，代码至少有`unauthenticated,forbidden,not_found,conflict,idempotency_conflict,invalid_argument,quota_exceeded,insufficient_credits,rate_missing,capability_unavailable,cluster_unavailable,path_outside_workspace,output_limit_exceeded,resource_creation_failed`。对象不存在或无范围权限404，已知本项目但动作无权403。
7. 公共mutation使用`Idempotency-Key`。scope固定：普通用户`(issuer,clientId,sub)`，代调用`(issuer,consumerId,tenantId,subjectId)`；唯一键`(scope,operation,key)`，摘要为HTTP方法、路由模板、路径参数和JCS规范JSON body的SHA256（文件写入额外含字节摘要）。同键同摘要返回原受理ID/响应，已受理但运行中仍返回原202，不重复执行；不同摘要409。幂等记录至少保留至关联业务对象删除后7天，活跃对象不提前清除。业务行、幂等响应和operation同一事务落盘再执行副作用；无可重放ID的事务尚未提交时等待其短事务结果，不持锁等待K8s/LLM。普通读取不经消息队列，后台用持久待办、短claim、watch和Job，不部署旧NATS链。
8. 长操作返回202 `{operationId,status:"accepted",statusUrl}`，由所属服务的operations表保存，查询路径固定为`/api/v1/{projects|resources|sandboxes|workspaces|experiments}/operations/{id}`，状态`accepted|running|succeeded|failed|cancelled`，客户端跟随statusUrl；不建立全局operation注册表或`/api/v1/operations`聚合路由。Task/镜像导入取消为`POST /api/v1/resources/operations/{id}/cancel`；终态取消200返回原结果，不假回滚已完成副作用。`If-Match`用于业务revision和直接manifest写的resourceVersion；冲突保留草稿。
9. 公开路由集中于 Rust contracts/OpenAPI 操作目录，实际 Axum 路由一并实现；为导出符号迁移先用 LSP references 确认调用方。清退定位搜索固定覆盖：`ContainerWorkExecution|/internal/v1/work-configurations|WorkAdmission`、`ResourceClient|TaskResourceLifecycle|TaskExecutionBinding|resourceRequestId`、`NatsAccessRevoker|JetStream|RESOURCE_LEASE|resource_usage`、`Domain::|lw_environment_|lw_control_`，以及所有 `generated/contracts` 消费方。保留的 Credits 模块必须改用新 Resource 身份，不为了零匹配删除仍有用途的业务名。
10. 各领域mutation在本域operations/事件记录中保留actor、client和对象动作，Supervisor.user_operations是按来源operationId幂等汇总的查询投影；后台同步失败保留待同步标记，不吞掉操作记录，也不持业务锁等待跨服务HTTP。API/UI不再以GitHub Issue/PR为任务状态真源。

### 5. 统一身份、项目及外部调用方映射

1. 复用 `crates/auth/src/{jwt,service_auth}.rs` 的 JWKS、issuer/audience/期限/算法校验、私有 CA 和客户端凭据缓存。内部服务使用 Keycloak client credentials，audience 为 `labweaver-<service>`，按实际调用边注册服务角色；不传固定 principal。外部 REST/MCP audience 为 `labweaver-api`。配置以 issuer、audience、allowed client IDs、Secret 引用表达，不出现特定上游品牌字段。
2. 项目角色固定 `owner|editor|viewer`，另有 `platform_admin`。owner 管成员与项目设置；owner/editor 创建、修改、执行、发布工件；viewer 仅查询和下载授权文件，不能终端输入或执行。任何项目成员关系变更在下一次请求/连接授权检查生效。教师/助教/学生仅属于 Experiment，不作为全站角色切换。
3. 浏览器使用 Gateway BFF Authorization Code + PKCE、HttpOnly/Secure host-only Cookie、CSRF，保留 `web/src/api/client.ts` 的 session epoch 边界。内部调用固定使用 `Authorization: Bearer <目标服务audience的client-credentials token>`，另以 `X-Labweaver-Caller-Token: <原始labweaver-api访问token>` 传递原始用户/外部consumer；Gateway先删除公开请求自行提供的Caller-Token，再填入已验证token。下游同时验证两张JWT和对象范围，绝不把未签名的subject/project头当用户身份。受理后的后台任务使用数据库中已验证的actor/consumer事实和worker自身服务身份继续，不因原访问token到期重放任务；新增动作仍重新授权。
   所有携带内部服务/Caller token的跨进程HTTP都使用服务端TLS；复用已读`services/http_transport.rs::{load_server_config,serve_tls}`，内部Service证书由本环境信任的CA签发，验证SAN/CA，不使用insecureSkipVerify或假mTLS身份。Keycloak Admin API同样通过HTTPS；测试不关闭这些语义。
4. Supervisor的应用接入创建/轮换/停用本realm的Keycloak confidential client，秘密仅首次返回或写指定受保护文件；客户端记录`{consumerId,clientId,allowedTenants,allowedProfiles,maxActiveSandboxes,defaultClusterId,billingProjectId,canDelegateSubject,enabled}`。token client binding决定consumer；只有获准代调用可使用`X-Labweaver-Tenant/Subject`，普通用户不能用头覆盖sub。停用后下一请求拒绝、既有会话仍按原TTL回收；轮换后旧secret失效，已发短期token仍受本地enabled检查。默认maxActiveSandboxes=20，管理员可改；租户/规格不在允许范围则403。
5. Supervisor对`(consumerId,tenantId,subjectId)`唯一映射技术项目，资源和权限仍独立；调用方及课程配置一个获授权的`billingProjectId`，自动创建项目继承该计费项目，不逐个发币。绑定只可由平台管理员或同时拥有计费项目及目标范围管理权的管理员设置，用户创建body不能指定任意付款账户；普通项目默认自己计费。绑定一跳直达账户、禁止循环；资源创建快照billingProjectId，之后更改绑定只影响新资源。会话external_bindings保存四元键和currentSandboxId/generation，历史sessions追加保存，不能仅按externalSessionId隔离。
6. API 提供项目/成员 CRUD：`/api/v1/projects`、`/{id}`、`/{id}/members`、`/{id}/members/{subjectId}`；Supervisor 客户端管理位于 `/api/v1/admin/clients`。创建项目事务同时创建 owner membership；删除项目先检查引用，非空返回 409 与引用列表，由显式项目删除操作按真实资源清理进度处理，不级联假删。
7. 所有资源/执行/文件/产物/终端访问从稳定 ID 反查项目和归属后授权。操作历史保留 actor、client、project、object、action、time、result；详细执行输出不当审计日志，Token/模型密钥不进入日志。
8. 人类REST CLI的`lw login`使用Keycloak Device Authorization Grant，public client=`labweaver-cli`，token文件位于`$XDG_CONFIG_HOME/labweaver/tokens.json`（无XDG则`$HOME/.config`）、0600，logout删除本人token。原生pi本地OAuth用预注册`labweaver-pi`及`http://127.0.0.1:8765/callback`，沿用原生refresh；[pi MCP文档](https://pi.dev/docs/latest/mcp)已确认该配置。集群内参考pi使用测试client credentials短期Bearer，经私有环境注入并在过期后重新获取；Workspace长期身份按步骤10。不得用固定长期token或伪造用户。

### 6. 实现 Resource 原生容器、观察和通用执行基础

1. 在 `services/resource-service/src/` 按具体 `api,controllers,container,kubevirt,task,network,storage,gpu,execution,billing` 模块组织；不创建无消费者空模块。复用 `environment-service` 的 PVC/Service/安全上下文渲染和 `runtime_executor` 的真实 API/UID 清理，移除旧 release、trust、admission、payer、resourceRequestId 输入。
2. 资源结构`ResourceRef {resourceId,clusterId,apiVersion,kind,namespace,name,uid}`；owner为`{projectId,ownerService,ownerId}`，ownerService=`sandbox|workspace|experiment|project`。标签`labweaver.io/{resource-id,project-id,owner-service,owner-id,stage}`由平台管理；RuntimeClass/securityContext/hostNetwork/hostPath/serviceAccount/namespace只能由已授权profile控制，原生入口不能绕过同一规则。
3. `POST /api/v1/resources`请求`{projectId,clusterId,owner,kind,spec}`，kind=`container|vm|task|volume|network`。场景服务必须先提交自身owner事实，再用对应服务JWT创建同ownerService资源；Resource校验服务身份与用户project范围，不跨schema伪校验。普通用户直接调用仅可创建ownerService=project的资源。对于场景所有资源，用户直接PATCH/manifest PUT/start/stop/delete一律403，必须走所属场景入口；读取、执行和文件仍按场景给出的授权动作检查，不能借通用API更改Sandbox隔离或操作隐藏评测Job。GET/list返回原生配置、conditions、lastObservedAt及真实资源状态。
4. V0 工作容器使用单副本 StatefulSet + 5 GiB PVC + 必要 Service，计算名 `r-<resourceUuidSimple>`，工作目录 `/workspace`。默认 profile `python-data` 为 1 vCPU、2 GiB 内存、RuntimeClass `labweaver-sandbox`（gVisor），GPU 为零；配额不足显示 Pending 原因，不降规格或切普通运行时。服务型可复制容器才使用 Deployment，Workspace VM/Task 在相应步骤实现后开放。
5. 每项目 Namespace 先建立 ResourceQuota、LimitRange 和默认隔离，再创建计算。默认 sandbox 网络只允许指定 DNS、公共 TCP 80/443 与显式平台数据面；排除 RFC1918、loopback/link-local、metadata、实际 Pod/Service CIDR、节点网段 `49.52.27.0/24` 及其他租户。Cilium enforcement 与主机/集群地址必须实测；不能用“允许任意同 Namespace”让同用户不同会话随意互访。模型演示需要的 `.63:11434` 只为指定 Agent/参考客户端 profile 增加例外，不全局放开。
6. `GET/PATCH/DELETE /api/v1/resources/{id}`，`POST /{id}/start`、`/stop`；停止容器/VM保留 PVC，删除先关入口再计算再专属卷，项目共享卷不随一个 Workspace 删除。native config 用 `GET/PUT /{id}/manifest`，携带 resourceVersion，与表单走同一转换/校验；SSA 平台元信息和用户 spec 使用不同 field manager，不周期性重新覆盖用户修改。
7. 每集群一个 active worker 集中 list/watch 所支持对象并更新 `resource_projection`；复用 `resource-service/src/capacity.rs` 中的 watch/RV/断线 stale 机制，不复用其资金准入。连接不可用立即标记 `unknown` 并保留最后观察时间，恢复先 list 再 watch。只更新查询投影，不从 DB 中另一份 spec 强行重建用户原生配置。
8. 资源创建/删除的 operation 持久保存目标名与已观测 UID；后台重启按对象查询恢复，不盲目重发运行命令。删除回读确认对象和专属卷真正不存在后才完成；失败原因可查询、可显式重试同一操作，不能吞掉错误返回成功。
9. Resource 同时提供 `POST/GET /api/v1/resources/{id}/executions`、`GET /{id}/executions/{executionId}`、`GET /{id}/executions/{executionId}/events`、`POST /{id}/executions/{executionId}/cancel`、`GET/PUT /{id}/files`、`POST /{id}/artifacts`、`POST /{id}/terminals`。Sandbox/Workspace仅检查场景归属再调用这些真实接口；`/api/v1/artifacts/{artifactId}`及`/download`由Gateway路由到Resource，各场景独立启用时仍能读工件。文件/产物由同一Resource实现和artifact-store流式客户端处理，不依赖Sandbox必须部署。

### 7. 实现持久执行、文件、输出和终端数据面

1. 新增 workspace member `runtime-images/sandbox-runtime/`（包 `sandbox-runtime`，二进制 `lw-runtime`）。现有 shell runner 的 setsid/PID-starttime/取消锁可以提取，但仓库没有同时满足脱离 API 生命周期、分流输出、不可被用户篡改的执行记录和持久终端的完整实现，因此采用一个小型具体运行包装器，不增加另一套控制面。
2. `lw-runtime serve`以UID0作为容器PID1，drop全部capabilities后仅加`SETUID,SETGID,KILL,CHOWN`，`allowPrivilegeEscalation:false`，只在gVisor worker运行；其子命令/PTY以UID/GID1000且清空capabilities执行。项目Namespace用符合此运行模型的PodSecurity baseline，仍拒绝privileged/host访问。PVC分成`workspace`（1000拥有，挂`/workspace`）和`.lw-runtime`（0:0、0700，挂`/var/lib/lw-runtime`）；用户看不到管理子路径，日志/收据跨Pod保留。控制socket`/run/labweaver/control.sock`为root0600，Kube exec以runtime用户运行短客户端`lw-runtime request`，JSON经stdin传入。支持start/status/cancel/output/fileList/fileRead/fileWrite/terminalOpen；文件helper降权后访问工作根，不给任意命令root。不挂平台密钥或宿主socket。
3. 每个 execution 先在 Resource 数据库登记，再提交 `{executionId,argv,cwd,timeoutSeconds}`。`argv` 与显式 `{shell:"..."}` 二选一；shell 固定通过 `/bin/bash -lc` 执行，不隐式解释 argv。cwd 必须位于 `/workspace`。默认 120 秒，profile 可配置上限，默认上限 3600 秒。
4. Runtime 记录 generation（Pod UID、container ID/启动时间）、进程组身份、开始/结束时间和不可变终态收据；日志分别落盘 stdout/stderr，文件句柄由 runtime 持有。start 返回后进程不依赖 API、worker、SSE 或浏览器连接。相同 executionId 不再次执行；wrapper 重启无法证明仍运行且无收据的执行为 `interrupted`，不会自动重跑。
5. 同一资源一次只派发一个受管 execution，其余为 `queued`；其他资源并行。显式终端进程不排进该队列，界面说明终端与命令会共享文件并可能冲突。所有执行均复用同一目录，但不承诺跨命令 Python 解释器内存状态。
6. 状态固定`queued|running|succeeded|failed|cancelled|timed_out|interrupted`。queued取消不启动进程、直接cancelled；终态cancel返回200和原终态。running取消/timeout向进程组TERM，5秒后KILL，确认退出再写终态；监督者处理组长先退出但子进程仍活着。已落盘完成收据优先；不能确认停止则保留running及cancelRequested。会话删除/maxLifetime先取消所有queued/running执行，记`cancelReason:"session_deleted"|"max_lifetime"`，确认停止或目标容器已消失后才能完成会话删除。timeoutSeconds从实际start计，排队仍受会话maxLifetime约束。
7. 输出事件为 `stdout|stderr|state|result`，每条有单调字符串 `id`；stdout/stderr 包含各自 byte offset 和 base64 data，避免 UTF-8 半字符损坏。`Last-Event-ID` 或 `after` 从落盘日志恢复；查询结果给各流 nextOffset、各最多 64 KiB 文本预览及 truncated 标志。SSE chunk 上限 16 KiB，连接缓冲 256 KiB；持久输出默认每执行 64 MiB，超限明确失败 `output_limit_exceeded`，已保存部分仍可下载，不无限占卷或伪称完整输出。
8. 文件 REST 使用同一根目录受限打开逻辑，提取 `evaluation-service/src/collector.rs` 的 capability-scoped/symlink 处理而非其 JSON/base64 全文件缓存。拒绝 `..`、绝对根逃逸和指向根外的 symlink；通过目录 fd/openat 类接口防止检查后路径替换，不做字符串前缀判断。写入在目标目录临时文件流式完成后原子替换，失败不覆盖旧文件；`If-Match` 使用内容摘要防止文本编辑覆盖。
9. `GET .../files?path=<relative>&view=list|content|text`：list 返回 `{entries:[{path,name,type,size,modifiedAt}],nextCursor}`；content 流式原字节，text 返回 `{path,text,sha256}` 且上限 1 MiB。`PUT .../files?path=...` body 为原始字节，单文件默认上限 1 GiB；父目录只在授权根内创建，空目录返回空 entries，缺文件 404，路径冲突 409。大文件不经 JSON/模型工具或整块 Vec。
10. 终端使用tmux保持shell，Resource.terminals保存terminalId和原tmux session；重连重新授权后attach，断WS仅detach。WebSocket输入计活动，最多每`min(60秒,idleTimeoutSeconds/3)`持久更新一次；只有attach、resize或ping不续期。沿用二进制输入和resize `{type:"resize",cols,rows}`，Gateway用一次性交接Cookie建连，禁止token进URL。SSH/SFTP/VNC沿同一端点归属授权，SSH host key必须校验。
11. 目标应用与平台身份域分开；资源删除/权限撤销停止新连接并关闭现有连接。浏览器不能直接访问 Kubernetes API、Pod exec 或对象存储永久密钥。

### 8. 完成可独立交付的 Sandbox V0：REST、MCP、产物与页面

1. 新建`services/sandbox-service`，REST/MCP同一应用层。创建body `{externalSessionId,projectId?,clusterId?,profile,idleTimeoutSeconds?,maxLifetimeSeconds?}`，fresh返回202 `{sandboxId,status,statusUrl,operationId,effectiveProfile,generation,previousSandboxId?,workspaceReset}`。同绑定creating/ready且规格一致返回原ID（creating=202、ready=200）；请求不同profile/cluster/maxLifetime则409并列实际配置，不静默降目标。deleting返回409及原statusUrl；failed须先delete清完部分资源。deleted后只有一次新的显式POST+新幂等键才创建新generation/新sandboxId，返回previousSandboxId和workspaceReset=true，旧文件不复活、发布工件独立保留。重复旧幂等键仍指向旧ID，不自动新建。external_bindings行锁与创建事务保证并发只有一代活跃会话；GET/execute绝不暗中重新创建。
2. REST 端点完整实现：
   - `POST/GET /api/v1/sandboxes`；`GET/DELETE /api/v1/sandboxes/{id}`；`POST /{id}/renew`。
   - `POST/GET /{id}/executions`；`GET /{id}/executions/{executionId}`；`GET /{id}/executions/{executionId}/events`；`POST /{id}/executions/{executionId}/cancel`。
   - `GET/PUT /{id}/files`；`POST/GET /{id}/artifacts`；`GET /api/v1/artifacts/{artifactId}`；`GET /api/v1/artifacts/{artifactId}/download`。
   - `POST /{id}/terminals`、`POST /api/v1/terminals/{terminalId}/connect` 与 Gateway `/connect/terminals/{terminalId}`。
3. 会话状态 `creating|ready|deleting|deleted|failed`，观察异常用独立 `resourceStatus:"unknown"` 与 observedAt，不把网络异常当成永久会话失败。创建失败保留可读原因，显式 delete 可清理部分成功对象。
4. TTL默认idle=1800秒、maxLifetime=14400秒，工件默认保留7天；执行开始/结束、文件写入、终端真实输入、renew更新活动，GET/读文件/SSE不续期。running执行暂缓idle回收，maxLifetime仍硬截止；创建时把绝对maxExpiresAt交runtime，API/worker断线时也不能无限运行。renew只能改idle，不能延max；删除按步骤7真实取消/关闭/回收。详细日志随专属卷释放，最终执行元数据保留`outputAvailable:false`，旧输出流返回410，不假称日志仍在。
5. 发布body `{paths:[...],retentionSeconds?}`，Resource唯一负责冻结文件、S3对象、hash/保留期，Sandbox只记关联。返回`{artifactId,name,mediaType,size,sha256,createdAt,expiresAt,downloadUrl}`，downloadUrl是稳定的认证路径`/api/v1/artifacts/{id}/download`，每次授权后302到有效期5分钟的新presign；外部应用通过后端代理或点击时换取链接，不把临时presign存成永久对话下载地址。缺文件不造metadata、失败清staging；sandbox删除不删未到期artifact，到期410。Workspace提交/评测产物共用Resource物理目录。
6. 官方`rmcp=3.9.0`提供Streamable HTTP `/mcp/sandbox`；后续`/mcp/resources`、`/mcp/workspaces`同样直达各应用层。实现OAuth protected-resource metadata和401 challenge，预注册client，不自建授权服务。REST创建/execute接受query `waitSeconds`（0–60，默认0，不计入业务幂等摘要）；MCP对应工具默认30秒。等待只是已持久operation的有界观察，断HTTP不取消；在限时内完成返回当前终态/预览，超时返回当前状态和ID，fresh POST仍保持202受理语义，不发第二次操作。
7. V0工具名固定`sandbox_create,sandbox_get,sandbox_list,sandbox_delete,sandbox_execute,sandbox_execution_get,sandbox_execution_cancel,sandbox_file_read,sandbox_file_write,sandbox_file_list,sandbox_artifact_publish`，无可信身份参数；文本输出上限64KiB，renew/大二进制走REST。creating状态可以接收execute并queued，Ready后按原executionId派发；创建失败令未启动execution为failed且diagnosticCode=resource_creation_failed，deleting/deleted不接受新执行。没有第二套MCP会话/队列。
8. 运行镜像为固定版本的 Python + bash/coreutils + pandas/NumPy/matplotlib/Pillow/openpyxl + tmux + lw-runtime，构建为 `runtime-images/python-data/`；依赖锁入镜像构建输入，镜像发布后以 digest 引用。不按特定上游品牌命名、不默认附带浏览器或文档办公套件。
9. 前端在 `web/src/utils/navigation.ts` 和 router 一次切为场景导航；V0 只显示 Sandbox/Supervisor，未部署的 Workspace/Experiment 不出现空页面。新增 `web/src/views/sandbox/{SandboxListView,SandboxDetailView}.vue`、`views/supervisor/{SandboxAdminView,SandboxSettingsView}.vue`；复用现有 AppShell、诊断组件、表格、XtermConsole、上传进度和认证 transport。
10. 用户会话页可创建/复用、上传二进制、编辑文本、列目录、运行 argv/显式 Shell、查看执行/输出/退出码、取消、续期、发布/下载/预览工件及重连终端。管理员页可筛选用户/项目/状态、查看真实 CPU/内存及到期、配置 profile/并发/TTL、删除并跟踪真实清理。metrics 不可用显示 unavailable，不显示假零或假百分比。
11. `examples/sandbox-client/`提供基于唯一client-sdk的通用CLI `lw`：`login/logout`、`sandbox create --wait`、`sandbox list/get/delete/renew`、`files put/get/list/read/write`、`exec --wait/get/cancel`、`artifacts publish/get/download`，默认输出JSON；只读OAuth配置和`LABWEAVER_BASE_URL`/凭据文件。两轮CSV由可运行CLI脚本完成，不在CLI再写模型循环。真实模型—工具闭环只由原生pi MCP验证；模型端点/名称/密钥由原生pi配置注入。
12. 步骤 2–8 与 V0 验证全部通过后，将该 digest 提升到 `lw-test` 再到 `lw-prod`，展示独立 Sandbox 闭环。**范围调整（用户决定）：本次只交付 V0；步骤 9–15 的 V1 暂不实现、不部署。** 已写入仓库的 V1 库代码（Workspace/Experiment 服务、VM/Task/网络/GPU/Credits 模块）未接线、不随 `--features sandbox` 部署，不视为已交付能力；恢复 V1 前先重新审查这些代码。
13. Sandbox拥有`profiles`和不可变`profile_versions`：`{name,revision,imageDigest,cpu,memory,diskGiB,runtimeClass,egressExtra,maxTimeoutSeconds,idleDefaultSeconds,idleMaxSeconds,lifetimeDefaultSeconds,lifetimeMaxSeconds,maxActivePerSubject,enabled}`。默认python-data=1vCPU/2GiB/5GiB容量申请、gVisor、execute上限3600秒、idle默认/上限1800/7200、lifetime默认/上限14400/86400、subject并发2；管理员可改，已有session保存完整profile快照不漂移。API为`GET/POST /api/v1/sandbox-profiles`、`GET/PATCH /{name}`，Supervisor表单调用Sandbox；consumer允许规格/总并发由Supervisor管理，Sandbox在创建事务内按consumer/subject固定顺序短锁并计数所有未物理释放会话，跨subject并发也不能突破maxActiveSandboxes。diskGiB只表示PVC申请容量，不声称NFS硬限额。
14. V1的`/mcp/resources`暴露`resource_list,resource_get,resource_create,resource_start,resource_stop,resource_delete,resource_execute,resource_execution_get,resource_execution_cancel,resource_file_read,resource_file_write,resource_file_list,resource_artifact_publish,artifact_get,task_create,task_get,task_cancel`；`/mcp/workspaces`暴露`workspace_list,workspace_get,workspace_create,workspace_start,workspace_stop,workspace_delete,template_list,template_get`。所有参数直接使用对应REST DTO，仍受owner/profile约束；工具不能直接写Kubernetes。人类Sandbox创建页由客户端生成并在重试中保留`ui:<uuid>` externalSessionId，普通表单不要求用户理解consumer/tenant/内部代次。

### 9. Workspace：多资源组合、模板和共享工程目录

1. 新建 `services/workspace-service`。`Workspace {id,projectId,clusterId,name,templateVersionId?,parameters,status,revision}`；`resource_bindings` 记录 `logicalName,resourceId,dependsOn,shared,deletePolicy`，不复制原生 spec。同一 Workspace 默认且本次固定一个 clusterId；升级/编辑不能暗中迁移集群。
2. `POST/GET /api/v1/workspaces`、`GET/PATCH/DELETE /{id}`、`POST /{id}/start|stop`，以及`POST /{id}/resources`、`PATCH/DELETE /{id}/resources/{resourceId}`、`GET/PUT /{id}/resources/{resourceId}/manifest`、`POST /{id}/resources/{resourceId}/start|stop`。Workspace校验绑定后调用Resource；批量操作返回逐资源结果，失败重试只处理失败项，不重建成功项。
3. 模板是不可变 `TemplateVersion {id,name,version,parameters,sharedDirectory,resources}`，资源项 `{name,kind,spec,dependsOn,deletePolicy}`。`POST/GET /api/v1/templates`、`POST /{id}/versions`、`GET /{id}/versions/{version}`、`GET /{id}/versions/{version}/export`；YAML 导入直接解码同一 DTO。参数只替换已声明字段，不用任意脚本表达式；依赖图循环、重复 logicalName、缺引用返回 422 明确路径。
4. 创建次序：共享卷/网络 → 可并行的独立计算 → 依赖计算的端点。每个 logicalName 绑定一个稳定 resourceId，进度持久保存；失败只报告真实项，不回滚删除用户已经开始使用的其他资源。
5. 共享目录用`nfs-rwx` PVC挂`/workspace`，容器/pi共享；VM用KubeVirt `domain.devices.filesystems[{name:"project-work",virtiofs:{}}]`引用同PVC，以`mount -t virtiofs project-work /workspace`挂载，系统盘独立。已核实[官方PVC/virtiofs接口](https://kubevirt.io/user-guide/storage/disks_and_volumes/#filesystems)；标准guest须支持virtiofs，缺失就拒绝模板，不退成可访问整台NFS服务器的guest挂载。guest不能直连现有no_root_squash导出。项目共享卷不随Workspace删，专属盘delete/retain明示；磁盘扩容遵循真实StorageClass能力，不伪造缩容或硬配额。
6. `POST /workspaces/{id}/upgrade-preview`请求`{targetTemplateVersionId,expectedRevision}`，将diff、每资源metadata.generation及受管spec哈希写入upgrade_previews，首次执行有效期15分钟；返回previewId和逐项重启/删除影响。`POST /{id}/upgrade`请求`{previewId,expectedRevision}`，仅spec/generation或Workspace revision改变才409，status造成的resourceVersion变化不使预览失效。直接manifest PUT仍用标准resourceVersion乐观锁。升级operation逐项持久执行，全部成功才切templateVersionId；部分失败标记`upgrade_failed`，同operation显式retry只重做失败项，已开始的operation不受预览15分钟过期影响。失败项被外部改spec则重新预览，不自动覆盖。
7. 外部服务器作为 Workspace 的 `sshEndpoints` 配置，保存 host/port/user、已校验 host key 和凭据引用；只提供连接/说明，不假装由 K8s 管理外部物理机启动。
8. Web 新建 Workspace 列表/创建/详情工作台、模板编辑/版本/升级预览。工作台显示资源卡片与列表、共享目录、真实状态/事件、连接 tabs。复用旧 `WorkspaceListView` 的项目成员交互时迁到公共项目设置；该旧页面实际是 Project 管理，不可直接当作新 Workspace。

### 10. 原生 pi 与人机协作

1. 新增 `runtime-images/pi/`，固定 `@earendil-works/pi-coding-agent@1.5.2` 和Node `22.19.0`，不用旧Web构建镜像中的Node 22.18.0启动pi。采用npm `--ignore-scripts`安装并保存lock；Node linux-x64 tar.xz SHA256为`c0649af18e6a24f6fe5535a3e86b341dd49a8e71117c8b68bde973ef834f16f2`。不复刻pi的Agent loop、会话格式或MCP管理。
2. 每Workspace一个受限Agent计算资源，可运行多个pi进程；`pi_sessions`保存`id,workspaceId,mode,sessionPath,terminalId?,status`。Workspace专属私有PVC只挂Agent：`PI_CODING_AGENT_DIR=/var/lib/labweaver/pi-config`为共享原生模型/扩展/MCP配置，每进程会话目录为`/var/lib/labweaver/pi-sessions/<piSessionId>`；两者不放在通用文件API的`/workspace`根内。owner/editor属于该Agent的共同信任范围；viewer不得通过文件、产物或提交API读取密钥/会话，配置查询对secret只返回已设置状态。
3. API为`POST/GET /workspaces/{id}/pi-sessions`、`GET/DELETE /pi-sessions/{id}`、`POST /{id}/resume`，mode=`interactive|rpc`。pi镜像同样由lw-runtime作PID1：interactive用tmux；rpc的stdin/stdout由runtime持有，原生`pi --mode rpc --session-dir <path>`输出按LF分帧并落私有偏移日志，stderr单独诊断。Gateway只附着/续读，不拥有进程寿命；同一rpc session仅一个可写连接，第二个409，断连接后仍可读到agent_settled。Web只给interactive终端和rpc状态/诊断，不渲染聊天产品、不在同一进程切换TUI/RPC模式。
4. `packages/pi-labweaver/`复用唯一`@labweaver/client-sdk`，仅做资源发现/选择、状态、task、工件和端点操作。每Workspace由Supervisor注册一个Keycloak service client，client绑定唯一projectId/workspaceId及editor动作，`canDelegateSubject=false`，不自动创建外部技术项目；凭据放Agent私有卷，不在/workspace。pi客户端按client credentials取短期labweaver-api token并刷新，审计记录Workspace服务身份及启动会话的用户，不伪装每条自动操作是该用户亲自发起。模型BYOK/OAuth仍由pi原生管理；不持集群权限。
5. Workspace页提供多个原生pi终端tabs、共享配置、停止/恢复和用户接管；viewer不能启动或写入pi。进程确实退出后resume原生会话文件。实验piEnabled仅控制平台提供的pi入口，不宣称能阻止学生在其获授权运行环境内自行安装AI工具。
6. 真实模型验收默认使用保留 Ollama 的通用 OpenAI-compatible 端点及现有支持 tools 的 `qwen3.6:27b`；已只读确认该模型存在。端点/模型只在测试部署配置注入，公开示例不写死本校模型。若模型不可调用，报告模型服务错误，不用固定脚本冒充模型工具调用。
7. 依赖依据固定为[pi RPC](https://pi.dev/docs/latest/rpc)、[pi环境变量](https://pi.dev/docs/latest/environment-variables)、[pi 1.5.2发布元数据](https://registry.npmjs.org/@earendil-works/pi-coding-agent/1.5.2)及[rmcp 3.9.0](https://crates.io/api/v1/crates/rmcp/3.9.0)。实现遵循这些现有协议，不因SDK升级自行换交互或再建智能体编排层。

### 11. VM、镜像、通用 Task 和 Kueue

1. 将 `environment-service/src/{kubevirt_provider,cdi_import}.rs` 的 VM/CDI 实现迁入 Resource；删除旧 per-environment Namespace、release/admission 输入和固定 `runStrategy:Always`。VM 创建 DTO 的 spec 为 `{imageTemplateId,cpu,memory,firmware,diskBus,systemDisk,dataVolumes,interfaces,initialization,gpu?}`；启动/停止操作更新 VM `runStrategy`，不直接改 virt-launcher Pod。
2. 新建Resource镜像模块：`GET/POST /api/v1/images`、`POST /images/imports`、`POST /resources/{vmId}/image-export`，查询/取消统一跟随Resource operation的statusUrl及cancel端点。导入支持OCI digest、qcow2/raw与CDI clone；提取platform_image_import的真实验证、流式文件、取消、registry发布，不保留Claude/候选审批链。
3. 已有 VM 转模板必须先明确停机确认，观察 VMI 消失/系统盘不再写入，使用独立 Job 导出/转换系统盘，经 CDI 导入模板 PVC/DataSource或对象存储。发布元数据为 `{architecture,firmware,diskBus,nicModel,bootOrder,initialization,imageRef,digest}`；新 VM 克隆独立系统盘、SSH host keys和机器身份。不用 snapshot API 替代本次要求，不克隆仍运行且无一致性保证的磁盘。
4. 通用 Task 是 Resource 的 Job 类型，spec `{image,argv,env,resources,timeoutSeconds,inputArtifacts,outputPaths,queue}`；支持创建、状态、取消、输出/产物。构建使用 rootless BuildKit Job，结果推 Harbor 并返回 digest；不挂 Docker socket。
5. 正式安装 Kueue `v0.20.2`，复用 `tools/kueue_poc/run.sh` 中已锁镜像摘要 `36cf91ae547395836c75c279d38266ed0c5b2b42ea7c82aaf3f990c7a89dfc1b` 与 manifest SHA256 `1ab14ecd590575ac57f50fa4cbcf529766bc2c32ba974bda1614381281ec52b4`，不运行其中 Kind 脚本。Resource 管 Job spec，Kueue 管 Workload admission/suspend；仅构建、评测及显式批任务入队，不把每条 sandbox 命令变成 Job。
6. 每 stage 一个 ClusterQueue，按 CPU/内存/可用 GPU flavor 划额，每项目 Namespace 一个 LocalQueue；同项目公平顺序沿 Kueue 配置。API返回 queued 原因与真实 admission状态；取消删除对应 Job/Workload并观察结束，不复制调度器或引入假批准接口。
7. Web 镜像页提供 OCI 导入、磁盘上传、VM 导出前停机影响确认、导入/构建操作进度、模板参数表单；VM 详情支持启动/停止、SSH、serial、VNC和盘/网卡配置。现有镜像上传页只作为传输交互复用，不当作完整 VM 转模板。

### 12. 附属网络、GPU 和多集群能力目录

1. 主 CNI 保留 Cilium；附属网络固定 Multus `v4.3.2` + Kube-OVN `v1.17.0` 非主 CNI 模式。上游 release 已确认；Kube-OVN chart 下载摘要 `49eda23dd2e87c17c89505bf91c7f6dcae6da2b8f61b9b26175f0ed21921c4ff`。安装使用 chart 支持的 `cni.nonPrimaryCNI=true`；若锁定 chart 使用 v1 values，则对应 `cni_conf.NON_PRIMARY_CNI=true`，以已下载 chart schema判定，禁止不认识参数仍当安装成功。先在 worker `.97` canary 验证主 CNI 不被替换，再扩到 `.158`；失败撤销本次附属组件改动，不重置主 CNI。
2. Resource 网络模型固定：`Network {id,projectId,clusterId,cidr,gateway,dns,egress,routes}`、`Interface {resourceId,name,networkId,address?}`、`Link {id,endpoints:[{resourceId,interfaceName},{resourceId,interfaceName}]}`；Router 是有指定镜像的普通 container/VM，不单造 Router controller。点到点 Link 编译为独立网段/NAD；每项目独立 VPC，Subnet/provider/NAD 名由稳定 ID 决定，后端 CRD保存实际配置。
3. 创建接口/网络/链接必须验证两个端点同项目同集群、地址不冲突；运行期改网卡会重启的资源在 diff 中明示。主网络访问策略与附属网络 ACL/安全组分别落实，不能以 Kubernetes NetworkPolicy 假装覆盖二层网络。普通用户不能接入任意宿主 bridge/物理网卡或把默认路由改到控制面网络。
4. Vue 拓扑使用 `@vue-flow/core@1.48.2`（已核实兼容 Vue ^3.3），节点/端口/边直接绑定同一个 Network/Interface/Link DTO；支持添加/删除节点接口、连接/断开 link、编辑 CIDR/地址/路由和提交 diff。布局位置只为 UI元数据，不成为第二套网络事实；刷新后读真实连接与失败原因。
5. GPU 能力枚举固定 `exclusive|mig|time_slice|vm_passthrough|vm_vgpu`；目录项 `{id,clusterId,nodeSelector,mode,resourceName,deviceModel,profile?,memoryMiB?,sharingReplicas?,available,reason,driverVersion,guestDriverVersion?,licenseSecretRef?}`。容器请求映射精确扩展资源名，MIG映射真实 `nvidia.com/mig-*`，时间片使用 `.shared` 资源并明确无显存/固定算力隔离；VM模式映射 KubeVirt允许的 hostDevice/mdev资源。
6. `.63`两张3090保留宿主模型，`.158` P40串行验收容器独占/时间片。`.97` V100直通的宿主准备已前置到步骤3：PCI `0000:af:00.0`、`10de:1db5`、IOMMU组10只有该GPU，观察时无compute进程；绑定vfio-pci并配置KubeVirt`nvidia.com/Tesla_V100`。本步骤只在dev/test创建真实VM做CUDA/回收验证，通过后开放目录，不再次中断生产DB切驱动。执行时出现未授权同组设备或需要未经维护窗口授权的重启，停止该设备变更、报告前提。[NVIDIA MIG支持清单](https://docs.nvidia.com/datacenter/tesla/mig-user-guide/supported-gpus.html)不含现有GPU，MIG不可实测；vGPU无官方许可也不可申请，不使用FastAPI-DLS/unlock替代授权。
7. 多集群数据与路由必须真实实现：`POST/GET /api/v1/clusters`、`GET/PATCH /{id}`、`GET /{id}/capabilities`，注册 `{name,apiServer,credentialSecretRef,caSecretRef,accessBaseUrl,labels}`；读取各集群 `kube-system` UID去重，同一集群不同名字不是两个集群。每集群独立 worker、查询投影及连接入口，创建固定 clusterId；不会自动把故障集群请求迁到另一个集群。凭据失效显示 unknown，不回退本地管理员凭据。
8. 此部署只注册 `primary` 一套真实集群，selector 仍消费真实列表/能力；按用户选择，本次不创建嵌套第二集群，多集群跨群行为明确未实测。代码不按 `primary` 硬编码，传入不存在 clusterId 返回 404。

### 13. Experiment：教学、固定提交和一次尝试一个 Job

1. 新建 `services/experiment-service`，将 `control-service/src/course_experiments.rs` 的个人/小组权限和事务幂等迁入，移除 payer/consent/旧候选发布链。课程角色 `teacher|assistant|student`，项目仍用通用三角色；课程可绑定多个个人/小组项目，不能共享一个学生环境。
2. REST 分区固定：`/api/v1/courses`、`/courses/{id}/members`、`/courses/{id}/groups`；`/api/v1/experiments`、`/{id}/releases`、`/{id}/preview`、`/{id}/assignments`、`/{id}/submissions`、`/{id}/gradebook`、`/{id}/gradebook/export`；`/api/v1/evaluations`、`/{id}`、`/{id}/cancel`、`/{id}/regrade`；`/api/v1/submissions/{id}/appeals`、`/api/v1/appeals/{id}/resolve`。列表按权限分页，独立 evaluation 不要求 courseId。
3. Release固定`{title,instructions,materials,templateVersionId,assignmentMode,opensAt,dueAt,lateUntil?,piEnabled,piModelSettings?,grader}`，grader为`{image,argv,resources,timeoutSeconds,inputPaths,resultPath}`且image为digest。piModelSettings仅允许provider/baseUrl/model等非秘密值，拒绝apiKey/token/OAuth凭据；学生各自登录/BYOK，不能复制教师密钥。教师预览使用单独临时assignment/workspace，费用归课程billingProjectId；修改已发布内容生成新版本，不偷换原输入。
4. 学生按 assignment 取得其个人/小组 Workspace；截止前可多次提交，每次把明确选定文件流式归档到对象存储，记录路径、大小、hash和 releaseId，评测永远读取这份归档而不是正在编辑的目录。截止后默认拒绝；配置 lateUntil 时记录 late=true但不自动扣分。
5. 每个evaluation attempt创建一个Kubernetes Job，`backoffLimit:0`，测试点全部在镜像入口中执行。材料init container取固定工件，评测容器不持平台/课程密钥；可信grader持有隐藏材料与结果目录，学生代码以独立UID1000、无提权能力执行，不能写正式resultPath或读取grader私有目录。参考grader通过lw-runtime受限执行子程序，不以root直接运行学生提交。输出收集sidecar仅获该attempt的结果上传能力。Job成功与成绩通过分开：退出0但缺失/无效resultPath为基础设施/协议失败，不给零分；非零、OOM、deadline、取消分别保留运行错误。
6. 结果 JSON固定 `{version:"1",verdict,score:{earned,max},tests:[{name,status,feedback?}],artifacts:[{path,mediaType}],feedback}`；测试状态 `passed|failed|skipped`，verdict 为 `accepted|wrong_answer|partial|runtime_error`。score是评测程序的确定性结果，范围 `0<=earned<=max`；平台/LLM不生成数值成绩。系统实验的实时 probe 使用单次 Job经受限 SSH对指定 VM读取状态，结果明确标注 resourceId/incarnation/observedAt，与冻结文件输入分开。
7. “最新有效成绩”按submission.createdAt（同刻按ID）选最新有有效attempt的提交，再取其中最新有效attempt；最新提交仍排队/基础设施失败时保留前一有效成绩并标pending，不回退成零。重评旧提交不会覆盖更新提交成绩。重评默认沿该submission原release grader；若教师显式给targetReleaseId，保存原/目标版本并新建attempt。人工调整绑定具体attempt并存earned/reason/actor/time/previousGrade；更新的有效attempt不继承旧调整，成绩册显示superseded来源。迟交在lateUntil内正常参与最新规则，不自动罚分；申诉open/resolved保留答复和重评关联。
8. Web统一 Experiment导航，新增课程/名单分组、实验编辑/预览发布、学生环境与提交、attempt详情、成绩册导出、重评和申诉页面；保留现有 `SubmissionProgress`、结果诊断/0分与未评分区分。删除 `/teacher`、`/student`、`/researcher` 旧角色路由及切换入口，不保留重定向兼容壳。

### 14. Credits：真实用量、余额、费率和可追溯账单

1. 计费唯一 owner 为 Resource；Supervisor只是管理表单/API聚合。从 `services/resource-service/src/credits/mod.rs::PgCreditStore::{admin,account}` 提取管理员校验、账户锁顺序、幂等事务及 immutable entries；不要直接搬 `apply` 的旧“余额永不低于预留”条件，因为用户明确允许运行资源产生欠额。
2. 金额使用 `NUMERIC(38,6)`、JSON字符串，单位 `CREDITS`；账户 `{projectId,balance,spent,revision}`。管理员操作 `grant|transfer|adjust|reverse` 均要求非空 reason、幂等键和操作记录；transfer按projectId排序锁两账户，不能超出转出账户可用余额。reverse只追加冲正记录，不改原账。
3. API为项目`/credits,/credits/entries,/usage,/charges`和管理员`/api/v1/admin/credits/operations`、`/api/v1/admin/rates`、`/api/v1/admin/billing-settings`，均由Resource负责写。费率版本`{id,meter,resourceClass,creditsPerUnit,unit,effectiveFrom,effectiveUntil?}`不可覆盖；非GPU resourceClass为container/vm/task/volume，GPU为`gpu:<mode>:<deviceModel>`，每个实际meter都必须有对应有效费率。单位`vcpu_hour,gib_memory_hour,gib_storage_hour,gpu_hour`；不收直连模型token费。billing_settings保存`{version,billingEnabled,effectiveFrom}`，只由platform_admin经Resource修改；部署profile仅提供首次种子，不能再次覆盖运行配置。
4. 基础用量与计费依据分开：监控展示实际 CPU/memory利用率；账单按实际存在的运行资源分配量×真实时长，卷按真实 provisioned GiB×保留时长，GPU按实际分配模式/数量×时长。采样间隔30秒，区间按resource UID/incarnation和序号去重，不依赖浏览器轮询。费率边界拆分区间；累计精确decimal后入账，余数结转，不对每个小区间向上取整重复收费。
5. watch失联/时间缺口记 `measurement_unknown`，不按零结算；恢复后以原生对象/已存事实补齐可证明区间，不能证明的保留待管理员明确调整。停止请求不结束计费，观察计算实例确实停止才结束计算区间；卷保留继续计存储。重复/乱序观察按唯一键合并，不重复 debit。
6. V0种子billingEnabled=false，明确显示未扣费但记录真实用量；V1由管理员配置费率/计费账户后按生效时间开启。新建/重启检查的是资源快照billingProjectId账户（普通项目=self），余额<=0为409 insufficient_credits、任一meter缺费率为409 rate_missing；与创建operation同一短事务锁定账户。既有资源继续记账至负余额，不突然停机；删除/停止/查询/下载不受欠额限制。作业来源项目和付款项目同时记在charge/entry，不因统一付费破坏学生/用户隔离。
7. 外部consumer新subject项目继承调用方billingProjectId；课程个人/小组环境、评测Job、教师预览继承课程billingProjectId；Workspace自己的构建/Task沿Workspace资源项目既有绑定，独立评测由有权请求项目的绑定付款。客户端不能在任务请求随意换付款人。绑定改变只影响以后创建的资源；旧资源计费持续归原账户。无绑定且余额0时仍明确拒绝，不自动发无限Credits、不引入逐次付款审批；V0历史不追溯补账。
8. Web同时展示资源所属项目及计费项目、余额/欠额、区间/规格/费率版本、unknown用量和账单。学生仅看自己可授权的费用切片，不因此得到整个课程账户/其他学生明细；管理员可发放、转移、调整、冲正。首次启用向导要求有效费率、调用方/课程付款绑定和至少一个已发放账户，否则保持未启用并列缺项，不伪造默认免费费率。

### 15. Supervisor、运维与 V1 生产切换

1. Supervisor完整导航包含集群/库存、项目成员与每集群额度、应用接入、Sandbox规格/时限、容器/VM镜像、GPU、网络、操作任务、用量/Credits和监控。资源操作调用 Resource，教学调用 Experiment；不另存 desired/applied资源真源。
2. 统一资源表单支持镜像、CPU/内存/GPU、RuntimeClass、卷/端口/环境配置、网络、启动命令和允许权限。表单/API/高级原生YAML共用DTO与Resource manifest端点；并发冲突保留草稿。失败显示真实阶段/条件/错误，不保留旧页面“尚未接入”的过时禁用文案。
3. 运维操作为明确allowlist：日志/事件读取、指定平台组件滚动重启、指定worker cordon/drain/uncordon、受管资源清理、固定Helm/Ansible组件的安装/升级Job。禁止任意用户输入shell/playbook在控制节点执行；维护影响（活跃VM/沙箱、数据保留、节点GPU模式）先显示，管理员确认后创建operation。不得操作保留的Ollama/Strata主机服务。
4. `prometheus-community/kube-prometheus-stack` chart `93.1.1`在步骤3的V0 bootstrap即安装一次于`lw-monitoring`，版本元数据要求Kubernetes>=1.25。V0通过同一Prometheus按resourceId/Pod UID查询真实CPU/memory；V1只扩ServiceMonitor、Grafana和Alertmanager规则，不重建第二监控栈。Supervisor显示真实时序概览，缺样本=unavailable；镜像/chart摘要安装前解析进唯一versions.lock，不使用latest。runsc/RuntimeClass也在V0 bootstrap核实或按现有锁安装到`.97/.158` containerd，RuntimeClass scheduling只选已验证worker，不给`.63`CRI-O强行配置每Pod gVisor。
5. 新增`lw-backup`仅存本次新平台备份，不属于首次旧数据清理范围；在`.97` local-path PVC承载备份S3存储，独立于`.158`NFS。数据库用锁定CNPG/Barman，PVC/配置文件用`restic 0.19.1`向备份S3写加密仓库，S3产物按对象版本复制到备份桶；restic口令和S3凭据为独立Secret，不能与被备份业务数据同位置保存。保存业务/身份数据库、对象文件、PVC文件、K8s配置和镜像清单；每日全备、连续WAL、保留7天。仍属同站点，不宣称站点灾备；记录实际可恢复时间点和耗时。
6. 恢复演练只向 `lw-test` 的临时恢复数据库/项目恢复，核对会话/模板/评测/账单记录和文件hash后再切测试入口；不以创建backup对象代替restore证明，不恢复覆盖生产数据。API/worker主备接替与数据库主备切换单独验证；NFS单点和单控制面如实保留说明。
7. V1完整用户旅程在 `lw-dev` 通过后，同digest部署 `lw-test` 做独立安装和回归，再提升生产；原V0数据沿新迁移升级，不再次清库。部署/用户/API说明随着对应功能交付；安装和恢复手册必须以真实流程验收，不新建报告数据库、GitHub证明链或按文件数量验收。

## Critical files & anchors

以下是容易误判、需要实施者在改动前重读的五个入口，行号仅作提示：

| 文件 | 锚点 | 原因 |
|---|---|---|
| `services/environment-service/src/work_execution.rs` | 持久受理、CAS、Pod exec、恢复路径（约151–395、968–1193、1299–1670） | 可提取执行正确性，但旧路径依赖Agent/Control，输出在/tmp且未区分容器代次，不能整类搬迁。 |
| `services/work-configuration-runner.sh` | start/cancel模式、setsid、PID starttime（约138–490） | 复用进程身份/启动取消竞争机制；必须补组长先退出场景，不照搬原取消完成判断。 |
| `services/access-service/src/main.rs` | browser_routes/internal_router | 真正HTTP/BFF/WS入口在这里，旧access-gateway不是完整HTTP Gateway。 |
| `crates/contracts/src/schema.rs` | generate_all/openapi及操作目录映射 | DTO、集中操作目录和生成映射需同步，路由不会自动从Axum反射生成。 |
| `deploy/ansible/playbooks/94-platform-clean-redeploy.yml` | installation-owned scope及PV回读 | 旧清理脚本范围小于本次授权，且不能代替对保留底座/宿主服务的分类。 |

## Verification

### 执行位置、前提与命令

规划只做了源码/官方资料读取、节点/服务/CRI/DNS/GPU/存储只读调查；没有运行构建、测试、生成、部署、swap修复或删除。以下 cluster命令要由步骤3实现后才可运行。

工作目录为集成工作树根，使用本机Docker/BuildKit编译；KUBECONFIG为受保护管理配置副本，测试Job仅获环境专属SA。dev/test的Secret `lw-verification-auth`提供两个普通用户、一个管理员和两个consumer的凭据文件；生产只使用专属smoke身份，不创建整套测试用户。真实模型只给pi参考客户端/Workspace验收Job，默认保留Ollama的`qwen3.6:27b`，不让普通沙箱绕过网络隔离。验证使用真实标准环境，记录stage、镜像digest、对象ID、输入/结果和未验证项，不输出秘密。

```sh
cargo xtask contracts generate
pnpm --dir web contracts:generate
cargo xtask cluster bootstrap --stage dev
cargo xtask cluster build --stage dev
cargo xtask cluster apply --stage dev --features sandbox
cargo xtask cluster test --stage dev --suite contracts
cargo xtask cluster test --stage dev --suite sandbox
cargo xtask cluster test --stage dev --suite web
```

V0通过后先`cluster bootstrap --stage test`，再`cluster promote --from dev --to test --features sandbox`并跑test主旅程；生产bootstrap完成后提升同digest到prod，并执行`cargo xtask cluster smoke --stage prod`。V1逐包跑对应suite，完整功能在dev/test通过后同样提升并执行生产smoke，不再次清库。测试/生产的初始profile、rate和verification项目通过真实管理员API配置；不能因缺费率临时关闭正确性。HTTP200、Pod Running、SDK编译或fixture页面都不等于功能完成。

### 必须通过的可观察场景

| 对应步骤 / suite | 具体输入或操作 | 期望结果 |
|---|---|---|
| 2 / 维护检查 | 修复swap后读取readyz、三个节点；执行授权清理并回读Namespace/PV/后端路径 | 控制面可用；旧业务及对应数据消失；CNI/CSI/KubeVirt/CDI与宿主模型/网络服务仍可用。 |
| 3 / contracts | 用lw-test worker账号删除lw-prod项目Namespace/Subnet，改stage标签或创建跨stage RoleBinding | Kubernetes准入/RBAC拒绝，生产对象保持原UID与spec；不是仅CLI参数校验。 |
| 4–5 / contracts | 两个consumer、两个subject使用相同externalSessionId和Idempotency-Key；同scope并发10次同body；同键改profile | 同scope仅一个sandbox/resource；不同身份不串用；异body409；user B查询/取消/下载A对象404；viewer写入403。 |
| 5,8 / contracts | UI创建consumer并用其client credentials调用；停用consumer；lw login后查询；A/B allowedProfiles不同，A总并发2但跨三个subject创建 | 不需另进Keycloak手工配置；停用下次请求拒绝；用户列表仅本人范围；B越规格403，A第三个quota_exceeded，profile更新不改变已有会话。 |
| 6–8 / sandbox | CSV `date,category,value\n2026-01-01,A,2\n2026-01-02,A,\n2026-02-01,B,3\n2026-02-02,A,4\n`；Python忽略空value，按category求和 | 下载summary.csv得到A=6、B=3；chart.png为有效PNG；report.md引用同一真实结果。 |
| 7–8 / sandbox | 第二次execute读取同目录原CSV，按月份汇总并打包，不重传文件 | 同sandboxId，月汇总Jan=2、Feb=7，archive.zip内含原产物和月报；字节hash与源文件一致。 |
| 7 / sandbox | argv退出0/退出7；sleep超过timeout；忽略TERM的脚本及带孙进程管道取消；组长提前退出 | 分别succeeded/failed(exitCode7)/timed_out/cancelled；终态出现后目标进程树无仍写输出的进程，已产生输出可读。 |
| 7 / sandbox | 长命令每秒写序号；断SSE、重连after；滚动重启API/worker；再重建目标Pod/容器 | API/worker重启不重跑命令、序号输出可从偏移续读；目标容器换代时未完成执行interrupted，卷中已写文件仍在。 |
| 7 / sandbox | 上传包含0x00与非UTF8的二进制文件并下载；并发文本If-Match写；`../`及指向根外的symlink读写 | 二进制逐字节一致；旧ETag写409；根外访问拒绝且外部目标未变化；失败上传保留旧文件。 |
| 8 / sandbox | 测试profile idle=15s、maxLifetime=40s；持续GET；再显式renew/执行；发布工件后删会话 | GET不续期；renew只延期idle不突破max；实际计算与专属卷被回收；工件仍能授权下载，到保留期才410。 |
| 8 / sandbox | 同externalSessionId在TTL清理后用新幂等键create；再重放旧键；活跃会话改profile；工件发布10分钟后点稳定downloadUrl | 新一代ID、previousSandboxId、workspaceReset=true且空目录；旧键不新建；改规格409；稳定URL重新授权后仍下载相同hash，旧presign已过期。 |
| 7–8 / sandbox | queued执行取消、终态重复取消；持续终端输入；maxLifetime时仍在运行；通过通用Resource API改Sandbox runtimeClass | queued从未执行、终态不变；输入延长idle但不越max；到max真实停止并注明cancelReason；绕过场景改隔离返回403。 |
| 6,8 / sandbox | 沙箱向公共HTTPS、指定DNS、API/节点地址、另一会话IP发连接；关闭可用RuntimeClass | 公网/DNS成功，控制面/节点/跨会话被隔离；运行类缺失明确失败/等待，不降级普通容器。 |
| 8,10 / sandbox/workspace | REST CLI脚本和原生pi Streamable HTTP MCP分别完成两轮文件处理；pi使用真实模型调用工具 | 两入口共用真实业务/产物；CLI没有第二Agent循环，pi没有固定模拟工具结果；未授权MCP401带metadata，短脚本一次有界wait可获终态，长脚本返回运行ID。 |
| 8 / web | 从dev/test门户真实OIDC登录，创建、上传、执行、取消、预览/下载、续期、删除、终端断开重连 | 页面变化对应真实K8s/DB对象；重连同tmux，刷新继续看到执行；切账号/项目不残留前账号数据。slow提供实际浏览器截图与后端对象ID。 |
| 9–10 / workspace | 多资源共享文件、多pi接管、stop/start；预览后只发生status更新，再另测spec变化；断开rpc写连接后续读，第二个写连接附着 | status变化不误报升级冲突，spec变化409；部分升级只重试失败项；rpc不因断网退出、仍能续读agent_settled，第二写连接409；项目共享卷保留。 |
| 11 / vm | 创建真实VM，容器与VM通过同一RWX PVC/virtiofs共享文件；停止VM导出磁盘模板，再创建两个克隆 | VM真实启动、SSH/VNC可用；guest看不到其他项目NFS子目录；克隆盘独立、机器/SSH身份不同；原VM文件存在，未用snapshot伪替代。 |
| 11 / experiment | Kueue限制可运行Job数为1，同时提交两个评测/构建，取消排队者 | 第一个运行、第二个真实queued；取消后不会再被准入；完成产生真实结果而非平台自判成功。 |
| 12 / network | 三节点实验拓扑：client–router–server两条附属链路；移除一条Link | 正常时按路由通信，断Link后目标路径断开；主网络与控制面隔离不受影响；Web拓扑编辑映射实际NAD/接口。 |
| 12 / gpu | `.158`独占与time-slice分别运行CUDA向量运算，输入[1,2]+[3,4] | 输出[4,6]且使用真实GPU；独占无重复分配；时间片显示共享语义。MIG/未授权vGPU返回capability_unavailable并标硬件未验收。 |
| 12 / vm,gpu | `.97`维护准备后将V100分配给真实VM，guest中CUDA计算[1,2]+[3,4]，停止VM | 结果[4,6]来自真实GPU；设备不会同时分给另一实例；停止后实际设备释放。与未获授权vGPU/MIG分开记录。 |
| 12 / contracts | 注册同一kube-system UID的第二别名；请求不存在clusterId；撤销已注册测试凭据 | 重复物理集群注册409；不存在404；凭据失效unknown不回退管理员。不得将这些当作跨真实集群验证。 |
| 12 / 软件行为验证 | 固定真实格式的GPU Operator Node/allocatable样本驱动能力解析和资源请求；注册不可达第二API入口并发查询primary | MIG/profile、time-slice、VM hostDevice/mdev映射精确且不混用；第二集群unknown，任务不回退primary、primary不受影响。仅标软件验证，不宣称真实MIG/vGPU/跨群已通过。 |
| 13 / experiment | S1有效80；S2基础设施失败；S2重评90；随后重评S1得85；发布piModelSettings时尝试夹带apiKey | 成绩依次80(pending)、90、仍90；旧提交重评不倒退新提交成绩；每attempt一个Job、固定输入；秘密配置被拒绝，学生自行授权模型。 |
| 14 / credits | 测试费率CPU=1 Credits/vCPU-hour，2vCPU已证实运行1800秒，重复/乱序提交同区间；随后unknown区间 | 首段只扣1.000000一次；unknown不扣0或重复计费；停止请求不提前结束区间。 |
| 14 / credits | 余额0创建/重启；已有资源继续扣到负值；管理员同幂等键grant两次、双项目transfer与reverse | 新建/启动409；已有运行不中断；grant/transfer各只入账一次；冲正追加记录；欠额不阻止删除或取文件。 |
| 5,13,14 / credits | consumer/课程计费项目P余额10，两个独立subject/学生项目分别运行并评测；耗至P<=0后第三者创建；尝试body指定无权付款项目 | 费用归P但资源/成绩仍隔离；P欠额后新增409、已有继续；不能越权换付款方；学生看不到其他学生/整个付款账户明细。 |
| 15 / recovery | API/worker副本退出、PostgreSQL主备切换、从备份向测试Namespace恢复 | 在途受理状态可查询、不重复计算/账单；恢复记录及文件hash吻合；记录实际RPO/RTO，注明NFS/站点单点。 |
| 3,15 / production smoke | 同digest提升生产，在verification项目登录、创建1个沙箱、执行生成文件、下载、删除并回读 | 生产入口/OIDC/数据面真正可用，计算与专属卷回收，记录实际Credits，其他生产项目无变更。 |
| 3,8 / 运维界面 | 对照Prometheus查询某sandbox CPU/内存；查看5GiB磁盘配置及共享池余量；关闭指标源 | CPU/内存与同Pod样本一致，缺样本unavailable；磁盘明确“申请容量，非硬上限”，不宣称未实现的磁盘隔离。 |

永久测试只保护权限、并发幂等、执行/取消/恢复、计费、持久化和清理等消费者行为；移除只锁定旧文件名、类型名、文案、架构层存在或Mock回声的测试。现有行为测试迁移输入和真实依赖，不因重构删除这些保护。新GPU/VM/网络能力必须用真实后端，不能以渲染JSON或模拟容量替代上述实测。

## Assumptions & contingencies

- 用户明确接受：完整V1软件范围保留，但本次只对现有硬件可运行模式实测；MIG、无厂商授权vGPU、多集群跨群运行标记“未完成真实环境验收”，不冒充全能力验收，也不阻塞其他交付。本次不创建第二集群、不采购硬件、不使用非官方授权绕过路径。
- 用户明确接受：复用NFS/本地盘、应用/数据库主备与恢复演练，不新增Ceph；存储和站点依然有单点。额外未挂载磁盘不是可随意格式化的空盘；本计划不格式化它们，也不把同站点备份说成独立站点灾备。
- 用户进一步确认：外部调用方和课程用统一billingProjectId支付，资源/权限仍按用户或学生项目隔离；教师只能下发非秘密pi模型设置，学生自行授权/BYOK。现有NFS只提供容量申请/分配，本次不承诺每会话磁盘硬配额；用户明确接受单个沙箱耗尽共享存储的风险，必须在profile表单/部署手册/容量状态说明，不能写成已实现硬隔离。CPU/内存、API并发及其他已声明限额照常真实执行。
- 初次旧业务数据删除不可逆、无需业务备份；保留重建凭据/TLS/DNS和本地源码。这项授权不延伸到后续升级清库、模型文件、其他宿主应用或没有确认归属的Docker资产。
- 用户允许集群级组件和指定worker维护，Namespace隔离约束用于应用/项目/测试，不是假称CRD、CNI或GPU模式能完全namespace化。安装新附属网络时主CNI必须保持；若canary失败，撤销本次附属改动并保留失败证据，不降低目标改成静态拓扑。
- 外部模型是配置输入而不是产品内置服务；本次可用本机保留的通用模型端点做真实工具调用。若该端点失效，REST/MCP/文件/执行仍继续验收，模型闭环明确阻塞于真实模型可用性，不能替换成脚本假成功。
- 生产发布仍需具备有效DNS/TLS/Secret和足够存储容量；缺项时完成其余可执行工作，指出确切缺失文件/权限/资源，不以关闭TLS、鉴权、租户隔离或默认免费替代。
- 项目约定必须先完成步骤1的合法切换并在执行上下文生效；本计划不授权忽略系统或开发者指令。后续维护者若改变上述用户选择，先修改本计划相应契约和验收，不让实现者隐式另选架构。
