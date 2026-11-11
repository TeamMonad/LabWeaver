# v3 集群工作流（代码入口，执行需先满足维护门槛）

唯一业务部署入口是 `cargo xtask cluster` 的六个子命令。本文描述实现的
执行顺序及输入，不表示集群已 bootstrap、部署或通过验收。首次旧业务清理
必须由维护工作包完成；本入口不执行 wipe、reset、磁盘格式化、主 CNI 更换，
也不管理宿主 Ollama、Strata、WireGuard、代理隧道。

## 受保护输入

在集成工作树根执行。先安装 `deploy/ansible/requirements.yml` 中的 collection，
本机需要 Rust、Docker/Buildx、Skopeo、Helm、kubectl、Ansible、Python3 + PyYAML/Jinja2、SSH。
运行 bootstrap 的 Python 同时需要 Kubernetes client（沿用锁文件中的 34.1.0 版本）；
节点保持 Ubuntu 22.04/Python 3.10，playbook 只补 distro `python3-toml`，不升级节点 Python/OS。
Registry bootstrap 的登录/上游小镜像复制/本地 digest 回拉使用 daemonless Skopeo，
凭据仍写受保护 `docker/config.json`，再由三个真实 CRI 各自按 digest 拉取。
不为修复 Docker daemon 的历史代理设置而重启 Docker 或影响其保留工作负载。
实际 CRI 拉取也需绕过历史代理。仅追加 Harbor hostname 到原 NO_PROXY/no_proxy，
分别写 `/etc/systemd/system/{containerd,crio}.service.d/zz-labweaver-v3-registry-proxy.conf`，
从独立 `/etc/labweaver/<cri>-registry-proxy.env` 最后载入 NO_PROXY/no_proxy，避免原
EnvironmentFile 覆盖 Environment=。既有代理文件/其他 bypass 项保持原样。
按 `.97 → .158 → .63` 串行激活；控制面另用 `99-labweaver-v3-killmode.conf`
将 CRI-O 的 KillMode 设为 process，保留所有原代理/其他 bypass 项。每次重启前后
记录 Cilium/CSI pod UID 与 container ID；.63 还比较四个控制面容器 ID 和三个保留
宿主服务 active 状态。两分钟内必须 readyz 成功且节点 Ready，身份变化或超时即停，
不继续后续节点。完整前后记录在受保护 `cri-restarts.json`，无配置变化则不重启。
版本真源为 `deploy/versions.lock.yml`。不要把生产密钥、生成密码或管理 kubeconfig
放入构建上下文。所有秘密输入/输出均在仓库外 `0700` 目录、`0600` 文件中。

```sh
export CARGO_TARGET_DIR=/var/tmp/labweaver/targets/v3-cluster
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0
export KUBECONFIG=/home/wzh/.local/share/labweaver/rebuild-inputs/admin.conf
export LABWEAVER_ANSIBLE_INVENTORY=/home/wzh/.local/share/labweaver/rebuild-inputs/v3-hosts.yaml
export NO_PROXY="${NO_PROXY:+$NO_PROXY,}49.52.27.63,49.52.27.97,49.52.27.158,127.0.0.1,localhost,.svc,.cluster.local,.labweaver.2018wzh.top,10.0.0.0/8"
export LABWEAVER_BOOTSTRAP_VARS=/home/wzh/.local/share/labweaver/rebuild-inputs/v3-bootstrap.yaml
export DOCKER_CONFIG=/home/wzh/.local/share/labweaver/rebuild-inputs/v3/docker
```

参考 inventory 为 `deploy/ansible/inventories/v3/hosts.yaml.example`。节点名、UID
必须填写维护清单的实际值，不能因 IP 相同或名字相似认领另一对象。不要使用旧部署账号。
`LABWEAVER_BOOTSTRAP_VARS` 为以下非秘密 locator/配置（路径指向受保护文件）：

- `privateDir`：仓库外 `0700` 目录，建议上例 `rebuild-inputs/v3`。生成的新 Harbor
  管理员/robot、Keycloak 管理员、分环境 DB/S3/用户密码只保存于这里和 Kubernetes Secret。
- `cleanupReceipt`：维护完成后保存的 JSON，含 `clusterUid`（kube-system UID）、
  `oldBusinessCleared: true`、`retainedObjects: [{kind,namespace?,name,uid}]`。
  必须包括现有 `labweaver-public-entry` ConfigMap/DaemonSet、`labweaver-sandbox`
  RuntimeClass、KubeVirt，以及需要接管的既有 operator/Helm 对象。没有该证据即拒绝接管。
  本工具不会制造清理凭证，也不会把 Terminating 当作已删除。
- `cloudflareTokenFile`：保留的 DNS-01 凭据文件，支持纯 token 或
  `CLOUDFLARE_API_TOKEN=...` dotenv；不执行文件中的 shell。
- `acmeEmail`：实际 ACME 联系邮箱；`gatewayVip`：盘点后可用的 MetalLB 地址。
- `nodes`：三个实际节点的 `{address,user,criEndpoint}`。控制面 `.63` 必须使用
  `unix:///var/run/crio/crio.sock`；`.97/.158` 使用现有 containerd endpoint，不能切 CRI。
- `serviceConfigFiles`：按 `dev/test/prod` 分组的各服务真实启动配置文件路径。
  `sandbox` 需要 resource-service、resource-worker、sandbox-service、supervisor-service、
  access-gateway；`full` 还需要 workspace-service、experiment-service。配置遵循对应
  服务的 Rust 启动契约，不由 xtask 猜测或生成另一份业务配置模型。文件写入服务专属
  Secret 并挂载为 `/etc/labweaver/config.yaml`。缺任何必需文件时 apply 拒绝部署。

服务私钥及服务端证书由各 stage 的独立 CA 签发，SAN 为对应 Service DNS；内部
调用必须校验 CA/SAN，Caller token 不因跨进程而降成明文 HTTP。内部 Keycloak
服务 client 使用目标 audience、显式调用边和 `invoke` client role；Supervisor
管理 client 只有 realm-management 的 manage-clients/view-clients，不授予 realm/user 管理。

## Bootstrap 的实际顺序

```sh
cargo xtask cluster bootstrap --stage dev
```

1. 校验私有输入、kube-system UID、权威 cleanup receipt、API `/readyz`、三个 Ready
   节点和 Cilium/CoreDNS/cert-manager。旧业务 Namespace 或 `lw-env-*` 仍存在就停止。
   只建立当前 stage Namespace 及共享 `lw-ingress/lw-registry/lw-identity/lw-monitoring`。
   随后仅对既有 Cilium 1.19.8 release 执行 `helm upgrade --reuse-values`，增加
   `policyCIDRMatchMode: [nodes]`；滚动 agent 并探测全部节点间健康连接，失败恢复原值。
   RuntimeClass 保留 UID/handler，scheduling 只选择实际验证 handler 的两 worker 标签。
2. 从唯一版本锁校验 CNPG 和 kube-prometheus-stack **93.1.1** chart SHA-256，安装
   一次共享 operator/真实 Prometheus 指标栈。监控镜像也按 lock digest 固定，未使用 latest。
   `lw-monitoring` 是唯一允许 hostNetwork/hostPath 的新基础设施 Namespace，以运行
   upstream node-exporter；业务/项目 Namespace 仍 enforce baseline。CRD 先按 UID
   接管/标记再由 Helm 跳过独立 crds 目录安装，失败重跑不会留下无主的新 CRD。
   Prometheus admission webhook 证书使用保留的 cert-manager 签发/注入 CA，不再运行
   chart 的 certgen Helm hooks；首次先就绪 operator，再启用触发 webhook 的规则。
   所有实际镜像按各 upstream chart 的 sha/digest 字段格式固定。
3. 在 `.97` 对 PCI `0000:af:00.0`、`10de:1db5`、仅含该 GPU 的 IOMMU 组10及无
   compute 进程进行核验，再只绑定该设备至 vfio-pci。不同组、伴随设备、活跃进程或
   意外驱动立即停止，不重启、不卸载全机 NVIDIA 驱动、不停止模型服务。
4. `82-public-ingress.yml` 在 **lw-ingress** 建 Cilium Gateway、公共 DNS 和 HTTP→HTTPS
   redirect。复用保留监听器的 UID，更新转发目标并移除旧 installation-id 门禁；
   不重建监听器。DNS/TLS 凭据缺失不回退自签/HTTP。
5. `95-harbor.yml` 以 foundation 的真实条件 Harbor 子 chart 在 **lw-registry** 安装
   Harbor，归档及全部组件镜像均复用版本锁。registry/trivy 使用 nfs-rwx，DB/redis
   使用 local-path；生成独立管理员和 robot。
6. `.97/.158` 只安装锁定 runsc/shim、添加具体 handler/registry config_path，不更换
   containerd、不修改默认 runtime/CNI。将同一 Harbor CA 和 robot 分发到两 worker
   `hosts.toml` 及 `.63` CRI-O `registries.conf.d/certs.d` 和合并的 auth 文件，不覆盖其他
   registry 凭据。核验实际 handler 后才标记 worker、以记录 UID 接管 RuntimeClass。
7. 在 **lw-identity** 建真实 Keycloak 和独立身份 DB，然后为当前 stage 建 CA、业务
   PostgreSQL/S3、独立 realm/client、初始管理员及凭据。生产不创建两普通用户、测试
   consumer 或 CREATEDB 账号；dev/test 先创建验证用户和 client，两个业务 consumer
   必须在业务服务部署后由 Supervisor API 创建，不预造 client 后让 Supervisor 强行接管。

   **执行时批准的入口偏差（2026-11-11）**：保留的 Cilium 1.19.8 不支持
   BackendTLSPolicy，不能将创建该对象视为已经启用上游 TLS。所有 443 入口
   使用同一个 Gateway 上的 SNI TLS passthrough listeners + TLSRoute；Harbor/
   Keycloak 在自身 Namespace 用 DNS-01 签发各自公共 hostname 的证书并自行终止 TLS。
   每 stage **一张** `Certificate/access-gateway-public` 覆盖 portal host、runtime
   wildcard 和 bare runtime base，由 bootstrap 签发到 `access-gateway-public-tls`。
   profile 的 `gatewayTlsSecretName` 将同一 cert/key 挂到 access-gateway `/run/tls`；
   现有 single-cert TLS server 即可服务三种 SAN，不需要多证书 SNI resolver。
   `portal-<stage>`、`runtime-<stage>`、`runtime-base-<stage>` listeners 通过 TLSRoute
   直达 access-gateway:8443；业务 chart 不再创建 HTTPRoute / BackendTLSPolicy。
   :80 只允许同 Namespace 的 redirect route，不转发业务明文。原无效共享路由按 UID
   清理；不升级 Cilium、不安装第二 ingress、不关闭 CA/SAN 校验。

   **bootstrap 验收边界**：主代理明确批准不建临时 Terminate listener。本包证明
   stage Certificate Ready、全部 SAN/DNS 正确；业务镜像未部署时 portal:443
   没有 TLS 终点，其 HTTPS/页面验收标为 `pending_business_apply`，不是 404/TLS
   已通过。Harbor/Keycloak 的真实公开 TLS、OIDC/registry 链仍须在 bootstrap 通过。
   业务 chart 已用 dev/test/prod 三 profile 实际 `helm template` 渲染，镜像仅为
   render-only 固定测试输入，没有部署或构建业务镜像。
8. stage worker 的 RBAC 与 ValidatingAdmissionPolicy 先于 worker 授权安装；namespaced
   计算权限仅以项目 RoleBinding 授予，集群写入按 SA、`lw-{stage}-*` 名字、stage 标签
   及 oldObject/newObject 双向限制。DELETE 不因 object=null 绕过；唯一可创建的
   RoleBinding 只能绑定自身 SA 到固定 project role，不能写任意 RBAC。
9. 校验 OIDC discovery 的精确 issuer，真实登录 Harbor、推送测试镜像并取得 digest，
   本机和三个实际 CRI 都按该 digest 拉取。全部成功才写 `.tmp/cluster/<stage>/bootstrap.json`。
   Bootstrap 不构建或运行新业务镜像。
   dev/test 同时执行真实双 worker gVisor/Pod 连接探针、worker SA 的跨 stage
   Namespace create/delete 与 RoleBinding 负例、own-stage 正例，以及 cAdvisor CPU
   样本、TLS wildcard、CREATEDB 和 VFIO/allocatable 检查；临时对象使用 UID
   precondition 回收。生产 bootstrap 不运行这些可变更的 dev/test 验收探针。

受保护目录的 `identities-<stage>.json` 保存首次 realm/client/user ID 和凭据摘要，
后续 bootstrap 必须保持一致；不重建用户/密码、不轮换已有 robot/client secret。
`acceptance-<stage>.json`、`s3-bucket-<stage>.json` 和 Cilium 连接回执是机器证据；
失败的 subprocess 输出/异常只写同目录 `failure-<action>.json` /
`exception-<action>.json`，终端只显示 Ansible task 名，不输出 Secret。

共享组件有新建和保留对象 UID 接管路径；没有归属证据的同名对象会失败，不捏造
installation-id。旧系统角色/playbook 中仍被基础设施维护消费者引用的配置清单保留，
它们不是 v3 业务部署入口，不得用旧 `site.yml`/wipe/playbook 恢复已清退业务。

Web 的功能开关由 profile/apply 的 `features: sandbox|full` 生成 `web-runtime-config`
ConfigMap，单文件只读挂载为 `/usr/share/nginx/html/runtime-config.json`，内容为
`{"features":"sandbox"}` 或 `{"features":"full"}`。Deployment 以该 JSON 摘要触发
滚动更新；nginx 对此精确路径使用 JSON/no-store，缺文件返回 404，绝不 SPA fallback。
当前 `--suite web` 只在集群 runner 执行 `pnpm --dir web test`（Vitest）；独立真实
浏览器 suite 尚待接入，不调用已删除的 `test:e2e:live` 或旧 user_acceptance harness。

## Build / apply / promote

```sh
cargo xtask cluster build --stage dev
cargo xtask cluster apply --stage dev --features sandbox
cargo xtask cluster promote --from dev --to test --features sandbox
cargo xtask cluster promote --from test --to prod --features full
```

提升前分别 bootstrap 目标 stage。`sandbox` 只部署 Resource API/worker、Sandbox、
Supervisor、Gateway、Web；`full` 增加 Workspace/Experiment。API/gateway/web：dev/test
各1副本，prod 2副本且跨 worker；生产 Resource worker 2副本，共用 namespaced Lease
由 Resource 实现选主。生产 CNPG 两实例分布两个 worker 的独立 local-path PVC，开发/
测试各1实例。MinIO 和共享目录使用 `.158` NFS，有明确存储单点。

apply 先协调 stage 依赖、装载真实服务启动配置，再提交**单个** `backoffLimit:0`
迁移 Job。镜像包含 B1 的 `lw-migrate apply`，传入 coordinator + 六个 owner migration
login URL，以及 cluster/release/commit/build/job/attempt 身份；不是一个全权 DATABASE_URL。
DB 业务运行账号和迁移账号分离。成功后才以同一 digest 清单执行应用 Helm 更新，失败
保留真实 Job 和数据库，不切应用、不清库、不降级数据。promote 只变目标配置，不重建。

## 测试数据库、身份与 Job

```sh
cargo xtask cluster test --stage dev --suite contracts
cargo xtask cluster test --stage dev --suite sandbox
cargo xtask cluster test --stage test --suite web
```

suite：contracts/sandbox/workspace/experiment/credits/network/vm/gpu/recovery/web。
prod 在读取运行输入前即拒绝 full suite。Job 有 activeDeadlineSeconds、零重试、不挂
Docker socket、不带 cluster-admin；命令返回 runner 的实际容器退出码，Job/pod/digest
输出不包含日志或秘密。完整日志保留 Kubernetes，按授权读取。

suite Job 前，operator helper `deploy/cluster-verification.py` 以真实 dev/test 管理员
短期 token，从实际 `/api/v1/clusters` 选取唯一集群（多项时要求配置
`verificationClusterId`），以稳定幂等键创建专属计费项目和两个 consumer。Supervisor
自行创建有标记的 Keycloak client；等待 operation succeeded 后，仅从其返回的
`/var/lib/labweaver/supervisor-credentials` 私有持久挂载读取 `0600` 回执，写入验证
Secret，不输出秘密。没有实际注册集群、业务 API 或受保护回执时测试入口停止，
不生成假 ID/空凭据。Job 不获得此 operator 的 kubeconfig。该私有目录必须在
Supervisor 实际配置中设置为上述路径，生产不运行这套 dev/test consumer 预置。

Rust runner 的实际路径/用例清单来自 Cargo JSON + binary `--list`，不是文件名猜测。
每用例以 `lw-test-database` 的 **CREATEDB 且非 superuser/CREATEROLE/replication**
账号创建独立数据库，finally 删除自己生成的库；业务测试只消费
`LABWEAVER_TEST_DATABASE_URL`，没有 Docker/testcontainers 回退。B1 代码中需要自己
创建 case DB 的用例可以使用同一个受限 CREATEDB 连接。

空的 `lw_test_template` 单独按 canonical migration 升级，不从含业务数据的数据库
克隆。模板保留 canonical owner；仅在模板本地把六 schema 和 platform_meta 的对象
权限授予 lw_test，不授予任何全局 owner/runtime role membership。迁移后设置模板标记
并禁止连接；runner 通过 `LABWEAVER_TEST_DATABASE_TEMPLATE=lw_test_template` 克隆。
生产不创建模板和测试角色。

`lw-verification-auth/auth.json` 保存 dev/test 两普通用户、管理员、两个真实 consumer
client 的受保护凭据。dev/test-only verification client 允许 password grant，runner
每用例向真正 Keycloak 换短期 token，写临时 `0600` token 文件并传给：
`LABWEAVER_TEST_USER_A_TOKEN_FILE`、`...USER_B...`、`...ADMIN...`，以及
`LABWEAVER_TEST_OIDC_ISSUER/CA_FILE/ALLOWED_CLIENT_IDS/SERVICE_CLIENT_IDS`。
它不伪造 principal；生产不创建 password verification client。浏览器仍测真正 BFF PKCE。
Web/Vitest/Playwright 同样在独立 Web runner Job 执行，不把 fixture 页面当业务验收。

## 有界生产 canary

```sh
cargo xtask cluster smoke --stage prod
```

先通过真实管理员业务 API 为专属 verification 项目/服务身份配置最小权限和少量
Credits，并把其实际 ID/短期 token 获取凭据保存到 `lw-smoke-auth/auth.json`：
`{issuer,clientId,clientSecret,verificationProjectId,smokeOnly:true,profile?,clusterId?,caFile?}`。
不能发明项目 UUID、写 principal 或给普通脚本生产管理员凭据；缺该真实前提则拒绝运行。

canary 仅此项目：OIDC discovery/token、创建一个 Sandbox、执行生成一个文件、发布并
按稳定认证路径下载/核对 SHA-256、finally 删除并读回 deleted。它不列出/清理其他项目，
不改节点/配额/组件、不做故障注入；跨域 S3 presign 跳转移除 Authorization，禁止 HTTP
降级。账务仍由真实业务服务记录，不绕过费率/余额规则。

## 容量和未验收边界

profile 的 5GiB 等 PVC 数值是**申请容量，非 NFS 硬上限**。共享池可被单个获授权
写入耗尽，需在 UI/容量观测中如实显示。缺 Prometheus 样本为 unavailable，不造零。
`.158` NFS 与单控制面/同站点仍有单点；本包没有备份恢复验收、第二真实集群、MIG 或
厂商授权 vGPU 验收。固定 images/charts 的语法通过不等于真实拉取、登录或业务成功。

## Step 12：附属网络、GPU 与注册集群

附属网络安装入口是 `deploy/ansible/playbooks/v3-attached-networks.yml`，**不是主 CNI
替换入口**。它只支持首次安装：拒绝已有同名 Multus/Kube-OVN 对象、CRD 或新增 CNI
配置文件，不接管其他安装。明确的 inventory 必须包含 `.97/.158` 两个 worker；执行
前确认 Cilium 的委托配置确为 `/etc/cni/net.d/05-cilium.conflist`，且 Cilium 不会清理
其他 CNI 的配置。命令示例（本包没有执行安装）：

```sh
KUBECONFIG=/protected/admin.conf ansible-playbook -i /protected/inventory.yml \
  deploy/ansible/playbooks/v3-attached-networks.yml \
  -e attached_network_journal=/protected/attached-network-install.json
```

输入的单一版本真源是 `deploy/versions.lock.yml`。已下载的 Kube-OVN v1.17.0 chart
SHA-256 为 `49eda23dd2e87c17c89505bf91c7f6dcae6da2b8f61b9b26175f0ed21921c4ff`；
chart 不含 `values.schema.json`，实际 values 和 CNI 模板使用的字段是
`cni_conf.NON_PRIMARY_CNI=true`，不是 `cni.nonPrimaryCNI`。Multus v4.3.2 上游
manifest 自带 snapshot 镜像，helper 在使用时明确替换为锁内的 `v4.3.2-thick`，
不直接安装 snapshot。OVN 生成的 CNI 文件使用 90 优先级且不覆盖基础插件。

所有 Pod 型附属组件先限定 `.97`，等 daemon/controller Ready，并创建新探针 Pod，
核对 Pod IP 与真实 CiliumEndpoint 的地址一致、三节点 Cilium agent Ready、原有
Pod UID 的主 IP 未变及主 CNI 配置 checksum 未变后，才扩 DaemonSet 到 `.158`。
OVN central/controller 仍固定 `.97`。失败时只删除本次 journal 中观察到的 UID；
等待删除完成后只移除本次新增的 `00-multus.conf`、`90-kube-ovn.conflist`。
不删 Cilium、不清存储根、不运行上游全局移除 finalizer 的卸载 hook；卡住会停止，
需按实际 controller 原因处理，不将 Terminating 当回收成功。

Resource 网络编译产物是 stage 前缀、稳定 ID 命名的每项目 VPC、每网络 Subnet/NAD；
Link 使用独立的 /29（IPv6 /125）以容纳 OVN gateway 和两个端点。Pod/Service/节点
CIDR 必须由受信部署事实传入保护列表。接口/地址变更需要重建 Pod 或重启 VM；
ACL、DNS、VPC 路由本身不要求重启计算。附属网 ACL 独立于 Cilium NetworkPolicy，
不接受任意 bridge/NIC/plugin/default-route。一次提交整个项目图以合并 VPC routes，
不要逐网络覆盖共享 VPC。拒绝跨项目/集群端点和重复地址，物理删除前先关闭/移除接口。

注册集群必须通过其显式凭据读取 `kube-system` UID，并以数据库唯一约束拒绝物理
集群别名；`primary` 只是配置中的名称。Secret 引用格式是 Resource 所在 stage
Namespace 内的 `secretName/key`，凭据键保存短期/可轮换 Bearer，CA 键保存 PEM。
连接只使用该注册的 HTTPS API、CA、凭据，不调用 ambient kubeconfig 推断、不回退
admin；失败保留 lastObservedAt 并标 unknown。每集群 leader 独立运行 projection
watch，不能将失败集群请求转发给另一个集群。

GPU 目录必须读该集群 Node allocatable 与 GFD/plugin 标签、KubeVirt
permittedHostDevices。缺型号时只允许受信管理员提供节点型号事实，不能从
`nvidia.com/gpu` 数量猜型号。`.63` 没有 GPU allocatable，不能提供宿主模型 GPU；
`.158` 捕获到 exclusive=1/shared=0，型号标签缺失；`.97` 捕获到旧 mdev allowlist
但 allocatable=0，且当时无 PCI passthrough allowlist。因此 VFIO 准备标签不等于
可分配 V100。time_slice 明示无显存/固定算力隔离；MIG 用精确 `mig-*` 资源，
未重命名 `.shared` 的 time-slicing 不冒充 exclusive。vGPU 必须额外有厂商授权
license Secret；历史 mdev 配置不能视为授权。MIG/vGPU、真实跨集群、附属拓扑通信、
回滚以及真实 CUDA/VM 回收仍须后续集群 suite 验收，解析样本/语法检查不能替代。
