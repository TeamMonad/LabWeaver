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
export NO_PROXY="${NO_PROXY:+$NO_PROXY,}<站点文件 nodes[].address 逗号列表>,127.0.0.1,localhost,.svc,.cluster.local,.<site.dnsZone 下的平台域>,10.0.0.0/8"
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
  必须包括现有 `labweaver-public-entry` ConfigMap/DaemonSet、KubeVirt，以及需要接管的既有
  operator/Helm 对象。没有该证据即拒绝接管。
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

### 镜像源

在受保护 `v3-bootstrap.yaml` 的现有 `site:` 下追加所需项；两项独立，缺省均不启用：

```yaml
site:
  registryMirrors:
    docker.io: [https://docker.1ms.run]
    ghcr.io: [https://ghcr.1ms.run]
  harborProxyCache:
    docker.io: true
    gcr.io: true
    mcr.microsoft.com: true
    ghcr.io: false
```

- `registryMirrors`：按上游 DNS 名指定有序的 HTTPS origin 列表（可指定端口，不含路径、
  凭据或查询参数）。只使用信任的镜像站；具备 `resolve` 能力的镜像可解析 tag，业务镜像
  仍应按 digest 引用。完整 bootstrap 写 containerd 的
  `/etc/containerd/certs.d/<host>/hosts.toml`（`docker.io` 的直连回退为
  `https://registry-1.docker.io`），以及 CRI-O 的
  `/etc/containers/registries.conf.d/99-labweaver-v3-mirrors.conf`（`location` 不带 scheme）。
  已声明的上游配置由 bootstrap 接管；移除条目仅清理 LabWeaver 写入的镜像设置。
  Harbor 自有条目不改动，变更沿用现有 CRI 串行激活门。stage-only 只核对并记录镜像文件摘要，
  不写入节点配置。
- `harborProxyCache`：Harbor 2.15.1 的 chart 1.19.1 不提供创建缓存项目的 values。
  完整 bootstrap 使用现有管理员凭据，通过 Harbor API 创建匿名上游 endpoint 及其私有
  缓存项目；每个 upstream 一个 Harbor 项目（`harbor-proxy-<upstream>`，Harbor 项目名不能含 `/`）。
  现有 bootstrap robot 的用户名和密码不变，只增加所启用缓存项目的 pull 权限。
  停用全部缓存时将该项设为 `{}`，再执行完整 bootstrap 撤销缓存权限；不删除已有缓存数据。
  首次创建 endpoint 和冷缓存拉取要求 Harbor Core 能访问上游及其认证/CDN 服务；
  此设置不会把 CRI 镜像站用于 Harbor 上游，也不替代工作负载用的 `docker-mirror`。
- `cluster build` 为新 builder 生成 BuildKit 配置，镜像路径为
  `<site.registry>/harbor-proxy-<upstream>`，构建输出仍推往 `<site.registry>/labweaver`。
  站点键变更后，复用 `LABWEAVER_BUILDX_BUILDER` 前须用 `--keep-state` 保留缓存，
  并以按新配置生成的 `--buildkitd-config` 重建 builder。BuildKit 首先尝试对应的 Harbor
  镜像，再按余下的镜像顺序尝试，最后回退到上游；`cluster build` 会核对启用的 Harbor
  镜像排在首位。停用时也须移除旧的 Harbor 镜像条目。
  为 `docker.io` 启用 `harborProxyCache` 后，BuildKit 拉取 `docker.io/...` 时先经 Harbor，
  因此每台执行这类拉取的节点都必须能访问 Harbor。节点 CRI 的拉取仍由 `registryMirrors`
  独立控制；直接拉取 Harbor 路径的节点同样必须能访问 Harbor。

在任一 stage 启用 Harbor 缓存前，先在获准的维护窗口验证：

1. 创建各启用的 endpoint 时，确认 Harbor Core 可访问对应上游（包括所需的认证及 CDN 服务）。
2. 用配置好的 BuildKit 构建含 `FROM <upstream>/<image>@sha256:<digest>` 的镜像，确认
   每个启用的上游都实际通过对应的 `harbor-proxy-<upstream>` 项目拉取，而非回退到上游。

在 dev 还应核对 stage-only 文件摘要、两种 CRI 的 digest 拉取、业务镜像推送、rollout
和 contracts suite。

服务私钥及服务端证书由各 stage 的独立 CA 签发，SAN 为对应 Service DNS；内部
调用必须校验 CA/SAN，Caller token 不因跨进程而降成明文 HTTP。内部 Keycloak
服务 client 使用目标 audience、显式调用边和 `invoke` client role；Supervisor
管理 client `labweaver-supervisor-admin` 持有 realm-management 的 manage-clients/
view-clients（consumer 注册）与 manage-users/view-events（M8 账号生命周期、教师
realm 角色授予与撤销、登录事件同步），不授予 manage-realm 或
manage-identity-providers；bootstrap 会撤销早期版本授予的 manage-identity-providers。

### M8 身份部署输入（SMTP、统一认证）

以下键与上文同在 `LABWEAVER_BOOTSTRAP_VARS`，均为可选；任何一组只给出部分键时
bootstrap 报错退出，不静默跳过。口令只以受保护文件（`0600`、仓库外）路径给出。

- `smtp_host`、`smtp_port`（整数）、`smtp_from`（发件邮箱）、`smtp_username`、
  `smtp_password_file`：**只用于 prod**。齐全时写入 `lw-prod` realm `smtpServer` 并开启
  `resetPasswordAllowed`，Supervisor 配置得到同一中继。465 端口用隐式 TLS，其余端口
  STARTTLS，不支持明文中继。缺省时 prod 不启用邮件：realm `smtpServer` 清空、自助找回
  密码关闭，Supervisor 配置不含 `smtp`（只发站内通知）。
- `campus_idp_issuer`（https）、`campus_idp_client_id`、`campus_idp_client_secret_file`、
  `campus_idp_username_claim`（学号/工号 claim）、`campus_idp_department_claim`、
  `campus_idp_staff_type_claim`，可选 `campus_idp_display_name`（默认「统一身份认证」）：
  **只用于 prod**。齐全时 bootstrap 读取 issuer 的 discovery，在 `lw-prod` 建 OIDC IdP
  `campus`（client_secret_post + PKCE S256），mapper：用户名取学号 claim，`department`、
  `staffType` 导入为同名用户属性，syncMode 均为 IMPORT。缺省时不创建 IdP。
  上游需登记回调 `https://<site.keycloak>/realms/lw-prod/broker/campus/endpoint`。

dev/test 忽略上述键：邮件一律发往本 stage 的 Mailpit，统一认证一律使用同一 Keycloak
中的模拟 realm（见「dev/test Mailpit 与统一认证模拟」），不会向真实学校中继或 IdP 发信/登录。

每个 stage realm 由 stage bootstrap 维护（页面不手改）：用户事件与管理事件开启并保留
365 天（类型含 LOGIN、LOGIN_ERROR、LOGOUT、UPDATE_PASSWORD、UPDATE_CREDENTIAL、
RESET_PASSWORD、SEND_RESET_PASSWORD、EXECUTE_ACTIONS、IDENTITY_PROVIDER_FIRST_LOGIN、
IDENTITY_PROVIDER_LOGIN）；暴力破解防护 failureFactor 10、最长锁定 15 分钟；密码策略
`length(10) and notUsername`；offline session 最长与空闲上限均为 90 天；realm 角色
`teacher`；用户档案声明仅管理员可见/可改的 `department`、`staffType`（`email`、`firstName`、
`lastName` 均为非必填，首次登录只要求 UPDATE_PASSWORD，不触发 VERIFY_PROFILE；Supervisor
建号写用户名、可选邮箱，以及由显示名拆出的名字/姓氏），并作为同名 claim 发给
web/cli/pi/pat/verification client。个人访问令牌 client `labweaver-pat`：
public、`consentRequired=false`、仅授权码 + PKCE S256、默认 scope 含 `basic`/`roles`、
可选 scope 只有 `offline_access`、`labweaver-api`
audience、回调 `https://<portal>/auth/tokens/callback`（由 gateway 处理）、client 级
offline session 90 天。生效的策略摘要写入受保护的 `realm-policy-<stage>.json`。

## 已有共享底座时的 stage-only bootstrap

共享 Harbor/Keycloak/operators/Cilium/CRI 已就绪时，以
`LABWEAVER_BOOTSTRAP_STAGE_ONLY=1 cargo xtask cluster bootstrap --stage test`
运行专用 playbook。它先只读核验 Cilium values、RuntimeClass、共享 controller UID/
镜像、各 CRI 配置/凭据/CA 哈希与活动进程 NO_PROXY；任何需要改 Cilium 或 CRI 的
差异都停止，不安装 Helm shared release、不改节点、不重启 CRI、不新推 registry tag。
结束时再次比较共享快照。receipt 明确区分复用共享 registry 的 read/pull 与首次 push。

只建立目标 Namespace/realm/用户/client、CNPG/S3、stage admission 和独立公共证书。
S3 仅以 UID + resourceVersion JSON Patch 追加本 stage listener，不重写共享 Gateway，
CAS 冲突仅重跑幂等 stage 步骤，绝不 force/replace。跨 stage 探针使用真实 worker SA
的 server-side dry-run，双向验证拒绝而不创建/删除另一 stage 的对象。
test 模板由真实已构建 migration Job 的 immutable runner digest 执行现有
`lw-migrate` 协调器；当前 canonical catalog/SQL 校验 SHA 后只挂入目标 stage 的
migration Job。成功后 `lw_test_template` 标为模板并关闭连接，不从 dev 数据库克隆。

ConfigMap 的 `..data`/时间戳投影目录不能直接作为严格 catalog 扫描根；init helper
只将已注册文件物化到独立 emptyDir，再让原迁移器校验/执行，不关闭额外 SQL 检查。

下载一律放在保护目录下独立新建的空 `downloads/<artifact>-<random>/` 中，脚本、
values、凭据不与下载内容混放；按唯一版本锁校验后才使用。stage-only bootstrap
与 Helm post-render 的 Python 以 `python3 -I` 运行，cwd 始终为可信工作树，不从下载
目录执行解释器/构建工具，也不将下载目录加入 Python import path。

## Bootstrap 的实际顺序

```sh
cargo xtask cluster bootstrap --stage dev
```

1. 校验私有输入、kube-system UID、权威 cleanup receipt、API `/readyz`、三个 Ready
   节点和 Cilium/CoreDNS/cert-manager。旧业务 Namespace 或 `lw-env-*` 仍存在就停止。
   保留的 cert-manager 控制器直连出网（ACME 与 Cloudflare DNS-01）：原 Deployment 中的
   `HTTP(S)_PROXY=49.52.27.95:7897` 已失效（CONNECT 返回 EOF），2026-11-23 经确认移除；
   该 Deployment 不由 bootstrap 管理，重新安装 cert-manager 时不要再配置该代理。
   两 worker 的 containerd 同样移除了指向该代理的 `containerd.service.d/99-proxy.conf`
   （2026-11-24 经确认，备份于 `/root/containerd-99-proxy.conf.bak-20261124`），改为直连
   `docker.1ms.run` 等镜像源；bootstrap 管理的 `zz-labweaver-v3-registry-proxy.conf`
   （Harbor 的 NO_PROXY）不变。`.63` 的 CRI-O 仍配置该代理。
   只建立当前 stage Namespace 及共享 `lw-ingress/lw-registry/lw-identity/lw-monitoring`。
   随后仅对既有 Cilium 1.19.8 release 执行 `helm upgrade --reuse-values`，增加
   `policyCIDRMatchMode: [nodes]`；滚动 agent 并探测全部节点间健康连接，失败恢复原值。
   RuntimeClass `labweaver-task` 使用同名 runsc handler（M7 由旧 handler `labweaver-sandbox`
   改名：handler 不可变，先删除再由 bootstrap 重建）；scheduling 只选择实际验证 handler 的两 worker 标签。
   worker 原有 `/etc/containerd/config.toml` 中的 `labweaver-sandbox` handler 定义保留未用
   （不改写既有 handler 配置），已没有 RuntimeClass 指向它。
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

### dev/test Mailpit 与统一认证模拟

dev/test 的 stage bootstrap 在 `lw-<stage>` 部署 Mailpit（`versions.lock.yml`
`platform_foundation.mailpit` 的 digest），Service `mailpit`：SMTP `1025`、HTTPS API
`8025`。证书由 stage CA 签发（SAN `mailpit.lw-<stage>.svc`），SMTP 要求 AUTH；凭据生成
一次并保存在受保护的 `mailpit-<stage>.json`（`smtpUsername/smtpPassword` 供 realm 与
Supervisor，`apiUsername/apiPassword` 供验收读取 API），Secret `mailpit-auth` 只给
Mailpit 使用。NetworkPolicy `mailpit` 只放行本 stage Pod（SMTP + API）和 `lw-identity`
（仅 SMTP）。共享 Keycloak 的 JVM 信任库不含 stage CA，因此 Keycloak → Mailpit 这一跳
在集群内不做 STARTTLS；Supervisor 用 STARTTLS 并校验 stage CA。邮件只存于 Pod 的
emptyDir（最多 5000 封），Pod 重建即清空。

验收读取送达邮件：

- 集群内 runner：`lw-verification-auth` 的 `mailpit {apiBase, username, password}`，
  `containers/cluster_auth.py` 导出 `LABWEAVER_TEST_MAILPIT_API_BASE`
  （`https://mailpit.lw-<stage>.svc:8025/`）、`LABWEAVER_TEST_MAILPIT_USERNAME`、
  `LABWEAVER_TEST_MAILPIT_PASSWORD_FILE`；CA 用 `LABWEAVER_TEST_CA_FILE`。
- 工作站：
  ```sh
  kubectl -n lw-dev port-forward service/mailpit 18025:8025 &
  kubectl -n lw-dev get configmap stage-ca -o jsonpath='{.data.ca\.crt}' > "$EVIDENCE/stage-ca.crt"
  curl --cacert "$EVIDENCE/stage-ca.crt" --resolve mailpit.lw-dev.svc:18025:127.0.0.1 \
    -u "acceptance:$(jq -r .apiPassword "$PRIVATE_DIR/mailpit-dev.json")" \
    'https://mailpit.lw-dev.svc:18025/api/v1/search?query=to:new-user@example.edu'
  ```
  `GET /api/v1/messages` 列出邮件，`GET /api/v1/message/<ID>` 取正文（含 Keycloak
  execute-actions 链接）。

统一认证模拟：realm `lw-<stage>-campus-mock`（属性 `labweaver-managed-by=v3-campus-mock`，
不接管同名无归属 realm），confidential client `campus-broker`（PKCE S256，回调
`https://<site.keycloak>/realms/lw-<stage>/broker/campus/endpoint`），ID/access token 带
`studentNumber`、`department`、`staffType` claim。两名测试用户 `campus-student`
（学号 `20260001`、`staffType=student`）与 `campus-staff`（`10260001`、`faculty`），
`department` 均为 `computer-science`；口令生成一次保存在受保护的
`campus-mock-<stage>.json`，每次 bootstrap 复位为该值，并写入 `lw-verification-auth`
的 `campus {identityProvider, issuer, users}`（runner 得到
`LABWEAVER_TEST_CAMPUS_IDP_ALIAS` 与 `LABWEAVER_TEST_CAMPUS_USERS_FILE`）。`lw-<stage>`
中的 IdP `campus` 指向该 realm，经此登录的用户名为学号。

受保护目录的 `identities-<stage>.json` 保存首次 realm/client/user ID 和凭据摘要，
后续 bootstrap 只允许新增条目（如 M8 新 client `labweaver-pat`），已记录的 ID/摘要
变化或消失即失败；不重建用户/密码、不轮换已有 robot/client secret。
`acceptance-<stage>.json`、`s3-bucket-<stage>.json` 和 Cilium 连接回执是机器证据；
失败的 subprocess 输出/异常只写同目录 `failure-<action>.json` /
`exception-<action>.json`，终端只显示 Ansible task 名，不输出 Secret。

共享组件有新建和保留对象 UID 接管路径；没有归属证据的同名对象会失败，不捏造
installation-id。`deploy/ansible` 只保留 v3 bootstrap 引用的 playbook、`gpu_device_plugin`
role 与 v3 文件；旧 v1 安装/wipe playbook、角色和 inventory 已删除。

Web 的功能开关由 profile/apply 的 `features: sandbox|full` 生成 `web-runtime-config`
ConfigMap，单文件只读挂载为 `/usr/share/nginx/html/runtime-config.json`，内容为
`{"features":"sandbox"}` 或 `{"features":"full"}`。Deployment 以该 JSON 摘要触发
滚动更新；nginx 对此精确路径使用 JSON/no-store，缺文件返回 404，绝不 SPA fallback。
当前 `--suite web` 只在集群 runner 执行 `pnpm --dir web test`（Vitest）；独立真实
浏览器 suite 尚待接入，不调用已删除的 `test:e2e:live` 或旧 user_acceptance harness。

## M1 平台底座（V0）

`v3-bootstrap.yml` 在 `v3-node-prerequisites.yml` 之后依次导入以下 playbook，全部可重复执行；
共享对象只在完整 bootstrap 中变更，stage-only 运行发现差异即停止。

1. **`v3-data-disk.yml`（只作用于 `.158`，先于 Rawfile）**：`blkid` 必须显示 UUID
   `e89120dd-a32c-43b1-b6f0-457c30fa0b48` 且唯一为 `ext4`，否则 STOP；从不运行
   mkfs/wipefs/fdisk。按 UUID 写 fstab（`defaults,nofail`）挂到 `/var/lib/labweaver/data`，
   建 `{nfs,rawfile}` 子目录，再把 `data/rawfile` bind mount 到 `/var/lib/labweaver/rawfile`
   （`x-systemd.requires-mounts-for`）。`/etc/exports.d/labweaver-data.exports` 只导出
   `data/nfs` 给 `.63/.97/.158` 三个地址；原 `/srv/nfs/k8s` 导出与 `nfs-rwx` 不变。
   随后建 StorageClass `lw-nfs-data`（`nfs.csi.k8s.io`，Delete，可扩容）和
   PrometheusRule `lw-data-disk`（可用 <15% warning，<5% critical）。
2. **`v3-user-runtime.yml`（两 worker，逐台）**：`v3-node-config.py runtime` 是
   `/etc/containerd/labweaver-v3.toml` 的唯一写者，写 `labweaver-user`、
   `labweaver-privileged`（runc v2、SystemdCgroup、后者 `privileged_without_host_devices`）和
   带 `TypeUrl/ConfigPath` 的 runsc handler `labweaver-task`；`/etc/containerd/runsc-labweaver.toml` 只在
   有宿主驱动 GPU 的节点写 `nvproxy = "true"`。配置有变化时才经两分钟 `cri-restart` 门重启。
   Localhost seccomp `labweaver/user-nested.json` 由锁定的 moby profile 生成（追加
   unshare/setns/mount/umount2/pivot_root/keyctl/add_key/request_key/clone/clone3 以及嵌套 runc
   需要的 sethostname/setdomainname/fsopen/fsconfig/fsmount/fspick/move_mount/open_tree/
   mount_setattr/umount 无条件允许；moby 只在 CAP_SYS_ADMIN 条件下放行后者，内核仍按 Pod
   用户命名空间检查能力），
   AppArmor `labweaver-user-nested` 用 `apparmor_parser -r -W` 加载。之后按探测事实
   打标签：`labweaver.io/user-runtime=true`；`gpu-node=true` 只给 `.158`（检测结果与清单不符即
   STOP）；直连 `https://pypi.org/simple/pip/` 返回 200 才保留 `egress-direct=true`；
   `node-group` 只在缺失时设为 `general`。RuntimeClass：`labweaver-user`、
   `labweaver-privileged`（选 `user-runtime`）、`labweaver-task`（handler `labweaver-task`，
   选 `runsc-verified`）；保留 `nvidia`。旧 handler/RuntimeClass `labweaver-sandbox` 已在 M7 删除。
3. **`v3-rawfile.yml`**：OpenEBS chart 4.6.2（sha256 与全部 `helm.sh/images` 摘要在
   `platform_foundation.openebs`）只启用 Rawfile；lvm/zfs/hostpath/mayastor、loki、alloy
   与快照全部关闭。安装前先 `helm template`，渲染出任何非 Rawfile 对象或未锁定镜像即
   STOP。Namespace `openebs` 为 PSA privileged；控制器与节点插件只调度到 `user-runtime`。
   存储池 `default`：`/var/lib/labweaver/rawfile/`，`reservedCapacity: 30%`（plain）。
   StorageClass `lw-rawfile`：WaitForFirstConsumer、可扩容、ext4、`thinProvision`、`-m 0`。
   不部署 snapshot controller。
4. **`v3-kueue.yml`**：只安装锁定的 Kueue 控制器；ResourceFlavor/ClusterQueue/LocalQueue
   由 Resource worker（M5）收敛，bootstrap 不再渲染。
5. **`v3-gpu-device-plugin.yml`**：单个 DaemonSet `kube-system/nvidia-device-plugin`
   （v0.17.0 digest 锁定，`runtimeClassName: nvidia`，nvml 发现 + cdi-annotations，
   选 `gpu-node=true`），init/sidecar `config-manager` 按节点标签
   `nvidia.com/device-plugin.config` 从 ConfigMap `nvidia-device-plugin-configs` 选配置
   （`exclusive`、`time-slice-{2,4,8,10,16}`，`renameByDefault` → `nvidia.com/gpu.shared`）。
   标签只在缺失时设为 `exclusive`。迁移时先等新插件让 `.158` 出现 `nvidia.com/gpu: 1`，
   再按观测 UID 删除旧 `nvidia-gpu-device-plugin-{exclusive,shared}` DaemonSet/ConfigMap
   和 `labweaver.io/gpu-mode` 标签。
6. **docker-mirror**：`lw-registry/docker-mirror`（registry 3.0.0 digest，`proxy.ttl 168h`，
   PVC 100Gi `lw-nfs-data`，经站点文件 `site.egressProxy` 出网；未声明代理时直连 443）。Service
   `docker-mirror.lw-registry.svc:5000` 纯 HTTP；CNP 入站只允许项目 Namespace 中带
   `labweaver.io/docker-mode in (rootless,privileged)` 的 Pod，出站只允许 DNS 和代理（或无代理时 443）。
7. **stage action**（`v3-stage-isolation.yaml.j2` + `cluster_platform.images_namespace`）：
   - `lw-resource-project` 增加 `secrets`、`configmaps`、`pods/log` 与 CDI `datasources`；
     `lw-<stage>-worker-bootstrap` 可 get 四个 LabWeaver RuntimeClass。
   - `lw-node-reader`（nodes get/list/watch）为每个 stage 的 resource-worker 绑定；
     集群范围 pods list/watch 只存在于 `lw-node-admin`。
   - VAP `lw-node-admin-labels`：stage worker 更新 Node 时只能改 `labweaver.io/node-group`
     与 `nvidia.com/device-plugin.config`（值有白名单），spec/taints/annotations 不可变。
   - `worker-boundary`：项目 Namespace enforce 只能是 baseline，或在
     `labweaver.io/privileged-containers=true` 时为 privileged；warn/audit 固定 baseline。
     worker 删除 Kube-OVN `ips` 只允许 `podType: VirtualMachine`、子网为 `lw-<stage>-net-*`、
     Namespace 为本 stage 项目 Namespace 的对象：`--keep-vm-ip` 为已停止 VM 保留地址，
     删除链路/子网时 worker 释放这些地址后 Subnet finalizer 才能完成。
   - VAP `lw-<stage>-project-pods`：除按实时读取的 virt-controller/cdi-deployment SA
     精确放行外，项目 Pod 必须 `hostUsers:false`（或 `labweaver-task`），不用 host
     网络/PID/IPC/hostPath/hostPort，privileged 只能配 `labweaver-privileged` +
     `hostUsers:false`，Localhost 配置只能是两个 LabWeaver profile，RuntimeClass 只能是三者之一。
   - Namespace `lw-<stage>-images`：PSA baseline、`labweaver.io/stage`，RoleBinding
     `lw-<stage>-worker` → `lw-resource-project`；CNP 只放行 DNS、本 stage `minio:9000`
     与 `images.linuxcontainers.org:443`，`lw-<stage>` 中额外 NetworkPolicy 只向该
     Namespace 开放 MinIO 9000。导入 Job（`labweaver-task`）与 selftest（`labweaver-user`）
     都在这里运行。
8. **verify**：三个 RuntimeClass 的 handler/selector、两 worker 的标签与 seccomp/AppArmor、
   `.158` 挂载 UUID 与 bind、两个 StorageClass、Rawfile 节点插件在两 worker Ready、Kueue 与
   docker-mirror Available、device plugin Ready 且 allocatable 与模式一致、docker-mirror
   真实上游拉取。dev/test 还创建 1Gi `lw-nfs-data` + `lw-rawfile` 读写探针和两 worker 的
   `labweaver-user` 用户命名空间探针（uid_map ≥65536、AppArmor、嵌套 unshare），并以
   resource-worker 身份 dry-run 证明 project-pods 拒绝 hostPath Pod、标签白名单生效。
   证据写受保护目录 `platform-<stage>.json`。

### node-admin 移交

节点分组和 GPU 模式只由一个 stage 持有，取自受保护 bootstrap 变量
`labweaver_node_admin_stage`（默认 `dev`）。该 stage 的 bootstrap 创建
`ClusterRoleBinding/lw-<stage>-node-admin`；其他 stage 的 bootstrap 按 UID precondition 删除
自己的同名绑定，Resource 设置渲染 `node_admin=false`，页面只读并显示持有 stage。
M7.4 移交 prod：把变量改为 `prod`，先 `cargo xtask cluster bootstrap --stage prod`，再重跑
dev 与 test 的 bootstrap 撤销其绑定，最后用
`kubectl auth can-i patch nodes --as=system:serviceaccount:lw-<stage>:resource-worker`
确认只有 prod 为 yes。

### Rawfile 容量与告警

- `.158` 的池在 3.6 TB 数据盘上（bind mount），`.97` 的池在根盘 `/var/lib/labweaver/rawfile`。
  每池保留 30%，卷精简置备：申请容量之和可以超过实际空间，写满由告警发现。
- ServiceMonitor `openebs/rawfile-localpv-node` 抓取节点插件指标；PrometheusRule
  `lw-rawfile`：`rawfile_pool_remaining_capacity_bytes` <20 GiB warning、<10 GiB critical，
  `.158` 根盘可用 <15% critical；`lw-data-disk` 见上。Resource 的节点页面从同一指标读余量，
  无样本时显示"不可用"。
- Rawfile 卷是节点本地卷：节点故障期间卷不可用，挂载它的容器/VM 固定在该节点。

### GPU 模式切换

- 由 node-admin stage 的 Resource 修改站点 `gpu` 角色节点的 `nvidia.com/device-plugin.config`；
  config-manager sidecar 发现标签变化后切换配置并向插件发送 SIGHUP，allocatable 在
  `nvidia.com/gpu: 1`（exclusive）与 `nvidia.com/gpu.shared: N`（time-slice-N）之间切换。
- 有任何 stage 的 Pod 占用 `nvidia.com/gpu*` 时 Resource 返回 409 `gpu_in_use`；时间片
  没有显存隔离。站点 `vfio-gpu` 节点的 V100 绑定 vfio-pci，只用于 VM 直通，不提供切换。
- 手工核对：`kubectl get node <gpu 角色节点名> -o jsonpath='{.status.allocatable}'`。

### V100 直通 VM 的来宾驱动

平台只把 V100（`nvidia.com/Tesla_V100`）经 KubeVirt hostDevices 交给 VM，来宾驱动由用户
在 VM 内安装；VM 创建没有用户 cloud-init 字段，步骤经 `lw vm ssh` 执行。2026-11-22 dev
验收（Ubuntu 24.04 cloud 镜像，VM 出网策略允许访问 Ubuntu 软件源）实测可用：

```sh
lw vm ssh <id> -- -l ubuntu sudo ubuntu-drivers install --gpgpu nvidia:580-server
lw vm ssh <id> -- -l ubuntu 'sudo apt-get install -y linux-modules-nvidia-580-server-$(uname -r)'
lw vm ssh <id> -- -l ubuntu sudo modprobe nvidia
lw vm ssh <id> -- -l ubuntu nvidia-smi   # 实测输出 Tesla V100-SXM2-32GB
```

- `ubuntu-drivers` 装的是 `linux-modules-nvidia-580-server-6.8.0-151-generic`，而来宾运行
  `linux-image-virtual` 的 `6.8.0-147-generic`（镜像中没有 151 内核），因此必须再装与
  `uname -r` 一致的模块包，否则 `modprobe nvidia` 报模块不存在。
- 实测第一次从 `security.ubuntu.com` 下载超时，重试成功。
- 已知问题（实测一次）：一台 V100 直通 VM 首次启动后约 10 分钟 VMI
  `status.interfaces[0]` 没有 `ipAddress`，`lw vm ssh` 均为 `tunnel_upstream_unavailable`
  （close 1011，virt-api 拨 `:22` connection refused），virt-handler 首次 SyncVMI 报
  `DeadlineExceeded`；经业务 API 停止再启动后取得 IP（`10.0.1.179`），SSH 与驱动安装正常。
  原因未查明。

### 残余风险

- `labweaver-user`/`labweaver-privileged` 是 runc：与宿主共享内核，隔离依赖 Pod 用户
  命名空间、seccomp 与 AppArmor；`user-nested` 放开的嵌套命名空间 syscall 扩大了内核攻击面。
- NFS `/srv/nfs/k8s` 仍以 `no_root_squash` 导出给整个 `/24`；新数据盘导出只给三个节点地址，
  但同样 `no_root_squash`：任一节点 root 可读写全部 `lw-nfs-data` 卷。
- `.158` 同时是 NFS 服务器、数据盘与 P40 所在节点：该节点故障时全部 NFS 卷不可用。
- 数据盘挂载为 `nofail`：盘缺失时节点照常启动，但 bind 目标为空目录；verify 会因 UUID
  不符失败，Rawfile 池不得在未挂载状态下使用。
- docker-mirror 是单副本、无认证的只读缓存；声明 `site.egressProxy` 时依赖该外部代理。

## Build / apply / promote

```sh
cargo xtask cluster build --stage dev
cargo xtask cluster apply --stage dev --features sandbox
cargo xtask cluster promote --from dev --to test --features sandbox
cargo xtask cluster promote --from test --to prod --features sandbox
```

`cluster build` 默认 `--features sandbox`，只构建 V0 的镜像（Resource API/worker
共用 resource-service）；`--features full` 才增加 Workspace/Experiment。full apply
明确要求这两个额外 digest，不会以缺少的 crate 或假镜像填充 V0 清单。

运行时镜像（`runtime-images/*`）同样进入 `digests.json`，Resource 启动配置只引用其
Harbor digest：`toolbox`、`task-io`、内置 `ubuntu-24.04`/`ubuntu-24.04-docker`/
`cuda-check`，以及 build 任务用的 `buildkit`。`buildkit` 由
`runtime-images/buildkit/Containerfile` 以 `FROM` 版本锁
`platform_foundation.buildkit_rootless`（moby/buildkit v0.31.1-rootless digest）原样
重新推送到 `<registry>/labweaver/buildkit`，节点不直接从 docker.io 拉取；
`cluster_service_configs.py` 将其写为 Resource `buildkitImage`，清单缺少该 digest 时
启动配置生成失败（与 toolbox 相同，不静默关闭镜像构建）。build Job 在
`labweaver-task`（gVisor）中以 uid 1000、`allowPrivilegeEscalation: true`、仅
`SETUID/SETGID` 能力、`RuntimeDefault` seccomp 运行，带 `labweaver.io/docker-mode:
rootless` 标签以经 docker-mirror 拉取 `FROM docker.io/...` 基础镜像。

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

迁移失败后若修复需要不同 Git/build identity，必须先显式解决观察到的失败 attempt，
不能改旧 identity 冒充新镜像，也不能直接 SQL 清除失败标记：

```sh
cargo xtask cluster migration-resolve --stage dev --attempt <failed-attempt-uuid> --reason '<reviewed failure cause and fix>'
cargo xtask cluster apply --stage dev --features sandbox
```

`migration-resolve` 支持 dev/test/prod，使用该 stage 当前 digest manifest 中的真实
migration 镜像启动一个 `backoffLimit:0`、有时限的独立 Job；使用与 apply 相同的
coordinator/六个 migration Secret 与 cluster/release/commit/build 身份，新建
Job/attempt ID，不带管理员 kubeconfig。命令返回真实 Job 退出码。
执行的是 canonical `lw-migrate resolve --attempt ... --reason ...`：持有全局 release
锁，所有 domain 必须为 Ready/Behind/Missing，不接受 Ahead/Incomplete/ChecksumMismatch
或未知状态；只允许解决最新未解决的失败 attempt，并仅设置它的 resolved_at。JSON
审计报告保留在该 Job 日志，报告中记录 Job 名及回执。
此命令不应用业务迁移；解决成功后仍须显式 apply，失败 Job/历史继续保留。

V0 `sandbox` apply 没有显式 `serviceConfigFiles` 时，从该 stage 的 profile、
bootstrap 保护文件、真实 kubeadm/Cilium CIDR、RuntimeClass selector 和本阶段
`digests.json` 生成启动配置。配置及稳定 cluster UUIDv7/session key 只写仓库外
0700/0600 目录与本 stage Secret；不会把管理 kubeconfig 复制进业务 Pod。
Resource API 自身执行 Pod exec/文件流，因此经主代理明确批准与 worker 共用
`lw-dev/resource-worker`（其他 stage 对应 namespace）的既有受准入约束 SA。
两进程 kubeconfig 引用 projected `tokenFile` 和集群 CA，token 由 kubelet 按
3600 秒寿命续转，不生成长期 token Secret、不导出 token、不使用 admin 身份。
Secret 投影为 0440/fsGroup 可读，由同 UID 的短 init helper 复制到内存 emptyDir
的 0600 文件，满足服务严格 Secret 文件权限；每服务设置其实际要求的配置环境变量。
镜像保留 canonical `/workspace/migrations`，worker 不配置不存在的 TCP readiness。

静态 Web nginx 在 Service 8080 使用 stage CA 的 `web-tls` 证书，SAN 含
`web.<namespace>.svc`。Gateway 的专用 `web.upstream/web.caFile` 只代理匿名
GET/HEAD 静态内容，剥离凭据；未知 API 不落入 SPA。业务 API 仍使用独立服务
audience/Caller JWT 和严格 TLS。公开入口仍只在 access-gateway 终止公共证书。

构建容器使用 host network 访问既有本机代理，显式保留大小写 proxy/NO_PROXY，
不修改 Docker daemon、宿主代理或其他工作负载。`LABWEAVER_CLUSTER_DIAGNOSTICS_DIR`
可指向仓库外既有 0700 目录，失败 subprocess 的 stdout/stderr 只以 0600 保存，
终端只显示诊断文件 locator，不打印可能含凭据的诊断内容。

工件下载保持授权后 302 到五分钟 presign，不经 Gateway 二次代理。各 stage S3
公开主机来自站点文件 `site.stages.<stage>.s3`。apply/bootstrap 只为当前 stage 建 Cloudflare DNS-01
公共证书、追加同一 lw-ingress Gateway 的 SNI passthrough listener，并在 stage
建 TLSRoute 到 stage-local `s3-public:8443` 只读 nginx；它校验 stage CA/SAN 后以
HTTPS 访问内部 MinIO:9000，并保持签名的公共 Host。公共主机仅允许 artifacts 桶的
GET/HEAD/OPTIONS，拒绝 PUT 和 MinIO admin/console 路径；精确 portal-origin CORS
只声明 GET/HEAD。MinIO 保留内部证书和独立公共 SNI 证书；桶开启 versioning。
`presignEndpoint` 仅用于浏览器工件 GET，Task Pod 的 GET/PUT presign 一律为内部
endpoint。不开任意 origin、不跨 stage 发 Cookie、不降低 TLS、不把签名 query 写日志。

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
集群内 runner（非 web suite）还以 `labweaver-resource` 向 `labweaver-supervisor` audience
换取 `LABWEAVER_TEST_SUPERVISOR_SERVICE_TOKEN_FILE`；并且每个用例前用两名普通用户和管理员
的 token 读取真实 stage Supervisor 的 `/api/v1/policies/current`，未接受时按当前版本
`POST /api/v1/policies/accept`。gateway 用例的同意检查查询的就是该 stage Supervisor，
因此管理员在 dev/test 发布新版使用规范不会让 suite 以 `consent_required` 失败。
Web/Vitest/Playwright 同样在独立 Web runner Job 执行，不把 fixture 页面当业务验收。

### M8 账号停用、保留期与访问快照

- Gateway 每次处理交互用户的 `/api/v1/*` 请求时，先不经缓存查询数据库视图
  `platform.disabled_accounts`（迁移 `platform/0009_disabled_accounts.sql`：只含
  `issuer, subject`，`status='disabled'` 的账号行；授予 `lw_access_runtime` 对 schema
  `platform` 的 `USAGE` 和对该视图的 `SELECT`，不授予 `platform.accounts` 本身；Supervisor
  仍是唯一写入者）。Supervisor 在接受停用命令的同一事务中把账号置为 `disabled`，所以停用
  被接受后所有 Gateway 副本的下一次请求即返回 401 `account_disabled`（包括 `/api/v1/me`
  等免同意路径和 Gateway 自己的 `/api/v1/auth/session`、`/api/v1/auth/csrf`），撤销该浏览器
  会话并丢弃该主体缓存的个人访问令牌 access token；Supervisor
  自身对已停用账号同样返回 401 `account_disabled`。查询失败时返回 503
  `cluster_unavailable`，不放行。同意状态仍经 Supervisor `/internal/v1/consent` 读取并
  缓存 `consentCacheSeconds`。
- 会话被撤销后凭证不再可用，但会话行仍保存 `session_sha256 → (issuer, subject)` 的关联
  （`store::ended_session`），所以该浏览器在账号保持停用期间继续得到 401 `account_disabled`，
  不会退化为 `unauthenticated`；账号重新启用后同一会话才回到 401 `unauthenticated`（该会话
  不会复活），重新登录即恢复。`store::cleanup` 在账号停用期间不删除这些已结束的会话行。
  浏览器刷新被拒（`invalid_grant`）时同样先撤销再按账号状态作答。
- 停用由 account worker 在 Keycloak 登出该用户全部会话（含 offline），因此个人访问令牌
  的刷新被拒绝：停用期间仍答 401 `account_disabled`（令牌保留）；重新启用后第一次使用即
  撤销该令牌并返回 401 `unauthenticated`，用户需新建令牌。
- 终端、VNC 控制台和隧道连接在建立时和每次周期复核（终端 3 秒，控制台/隧道 60 秒）都查询
  同一视图：账号已停用时立即以 close code 4401、reason `account_disabled` 关闭（不享受
  暂时故障的宽限）；会话过期等其他 4401 的 reason 为 `unauthenticated`。复核先用连接自身
  已验证的身份查该视图，再重新呈现凭证，所以同一浏览器会话的并发请求已经撤销该会话时，
  关闭原因仍是 `account_disabled`。Resource 在账号停用期间结束流（停止资源：1011、4404、
  4401 `unauthenticated`）时，Gateway 关闭前再查一次该视图并改答 4401 `account_disabled`，
  记录事件 `gateway.relay.closed_disabled`；隧道的正常结束（1000）不改写。新连接返回 401
  `account_disabled`（含 handoff 的浏览器会话已被并发请求撤销的情形，按 ticket 自身已验证的
  主体作答）。启用须等停用命令完成 Keycloak 停用与全部会话登出（step ≥ 2），之前
  返回 409 `account_disabling`。
- Resource worker 每 15 秒以 `since=<已存 revision>` 拉取 `/internal/v1/access-snapshot`，
  写入 `resource.access_*` 表（`resource.access_cursor` 记 revision；`full` 快照整体替换）。
  offboarding 先同步一次，再从该副本找出唯一 owner 的项目。
- Supervisor 每 5 分钟执行保留期检查：到期项目先调用 Resource
  `POST /internal/v1/projects/{id}/purge`（仅 Supervisor 服务身份，幂等），Resource worker
  为项目全部资源发起普通 delete、删除已发布工件，直到 `GET` 同一路径返回 `succeeded`；
  之后项目无引用时由 Supervisor 软删除。非零 Credits 余额、未结算用量等仍会阻止删除，
  日志事件 `supervisor.retention.blocked` 列出引用类型。
- 审计事件的 `actorKind` 由 `platform.actor_kind()` 推导（服务身份 / 项目成员 / 组织管理员 /
  平台管理员）；终端、VNC、隧道连接取 Resource authorize 返回的有效角色。

## 有界生产 canary

```sh
cargo xtask cluster smoke --stage prod
```

operator 先通过真实管理员业务 API 创建专属计费项目 `lw-prod-smoke`，并配置最小
权限与少量 Credits。随后调用 `POST /api/v1/admin/clients` 创建专用 smoke consumer：
`allowedProfiles:["ubuntu-24.04","ubuntu-24.04-docker"]`、`maxActiveSandboxes:1`、`canDelegateSubject:false`，
`billingProjectId` 必须为刚创建的 `lw-prod-smoke` 项目的真实 ID；`defaultClusterId`
从真实已注册集群选取，`allowedTenants` 仅允许该 client 自身的 tenant，`enabled:true`。
跟随返回的 `statusUrl` 等待成功，从一次性凭据响应或指定的 0600 保护回执取得真实
`consumerId/clientId/clientSecret`。管理员凭据不能交给 canary Job。

将以下记录写入 **lw-prod** 的 Secret `lw-smoke-auth` 的 `auth.json`：
`{issuer,clientId,clientSecret,consumerId,smokeOnly:true,vmImageId,profile?,clusterId?,caFile?}`。
`vmImageId` 是 Resource 目录中 `ready` 的全局 `vm_disk` 镜像 UUID（与 dev/test 验收所用的
Ubuntu 24.04 cloud 磁盘同源导入到 prod）；缺失或非 UUID 时 canary 在创建任何对象之前失败并
说明原因，不跳过 VM 步骤。
issuer 必须为生产 realm；秘密只在保护文件/Secret 中转，不输出、不进 Git。
不能发明 consumer/project UUID、写 principal 或用已有管理员 client 代替 smoke
consumer；缺少真实前提时拒绝运行。此处 `lw-prod-smoke` 是付款项目，不是 consumer
会话所在的技术项目，所以创建 Sandbox 时**不传 projectId**。

canary 使用该 consumer 的 client_credentials 取得短期 token（按 `expires_in` 的 60% 刷新），
由 Supervisor 解析它的唯一技术项目。首次创建响应必须属于记录中的 `consumerId`；随后所有
Sandbox 观察（包括删除回读）都检查相同 consumer 和首次返回的 `projectId`，Task/VM 每次
读取都检查 `projectId` 与 `owner.ownerService=project`，发现范围漂移立即失败且不继续修改
该对象。按顺序执行，首个失败步骤终止后续步骤（证据记 `notRun`），每步在自己的 finally
中删除所建对象并读回 `deleted`：

1. `sandbox`：`profile`（缺省 `ubuntu-24.04`）会话执行生成一个文件、发布并按稳定认证路径
   下载/核对 SHA-256，删除回读。
2. `docker`：`ubuntu-24.04-docker`（内置 profile，`dockerMode: rootless`）会话等待 rootless
   dockerd 应答后 `docker run --rm hello-world`，stdout 须含 `Hello from Docker!`；镜像经
   `docker-mirror` 拉取，因此需要 docker-mirror Ready 且 profile 出网为 `public-web`。
   与第 1 步串行（`maxActiveSandboxes:1`）。
3. `task`：在技术项目以内置 `ubuntu-24.04` 容器镜像（须 `ready`）创建 1 CPU/1Gi、出网
   `offline` 的 batch 任务 `echo <marker>`，`observation.phase` 须为 `succeeded`，
   `GET /api/v1/resources/{id}/logs` 含 marker。
4. `vm`：`vmImageId` 须在 `GET /api/v1/images?kind=vm_disk` 中为 `ready`；创建 1 vCPU/2Gi/
   20GiB、`start:false`、出网 `offline` 的 VM，等待 `stopped`（系统盘克隆完成），
   `start` 至 `ready`，`stop` 至 `stopped`，删除回读。项目默认限额（1 台 VM）足够。

不做 GPU 或 GPU 模式切换。它不列出/清理其他 consumer/项目，不改节点/配额/组件、不做
故障注入；跨域 S3 presign 跳转移除 Authorization，禁止 HTTP 降级。账务归专属付款项目，
仍真实记账，不绕过费率/余额。

时间预算：`cargo xtask cluster smoke` 的 Job `activeDeadlineSeconds` 为 2400，并总是设置
`LABWEAVER_SMOKE_BUDGET_SECONDS`（Job 期限减 300 s）。脚本把该变量作为必需输入，缺失或
非整数即失败；其中最后 600 s 只留给 finally 删除，工作步骤的等待截止在预算减 600 s，
清理的等待截止在预算本身，保证 Pod 被终止前完成删除回读。

Sandbox 创建/删除与 Resource 操作观察读取 `status`；命令观察读取 `state`。执行的 failed、
cancelled、timed_out、interrupted，以及 Resource 操作的 failed/cancelled 均终止 canary，
并报告实际状态与 diagnosticCode；HTTP 错误只报告状态码、路径与问题的
`diagnosticCode/detail`。finally 仍删除并等待 deleted，不因失败跳过真实清理。结束时输出
一行 JSON：每步 `passed` 与 ID（sandbox/execution/artifact/resource/operation）、SHA-256、
VM 所在节点，失败步骤的 `failure`，`elapsedSeconds` 和总 `passed`；任一步失败时以非零退出。

## 容量和未验收边界

profile 的 5GiB 等 PVC 数值是**申请容量，非 NFS 硬上限**。共享池可被单个获授权
写入耗尽，需在 UI/容量观测中如实显示。缺 Prometheus 样本为 unavailable，不造零。
`.158` NFS 与单控制面/同站点仍有单点；本包没有备份恢复验收、第二真实集群、MIG 或
厂商授权 vGPU 验收。固定 images/charts 的语法通过不等于真实拉取、登录或业务成功。

## dev 实际 suite / CLI 验收输入

Rust contracts suite 同时包含 Supervisor 的真实身份/凭据行为测试。非 Web suite
从 dev/test 专属 `verification-configuration` Secret 经相同 init helper 得到
0600 配置、服务凭据和 CA，使用真实 Keycloak 临时 user/consumer/service token。
Resource 真实 Kubernetes 测试使用独立本 stage `test-runner` SA 与自动续转
投影 token，仍受相同 stage VAP/RBAC；不会将 operator 管理 kubeconfig 给测试 Job。
每个用例结束删除自己的 CREATEDB 数据库，runner 最后输出实际 passed/failed 和失败
test name，返回首个真实非零退出码，不因第一个失败而伪称后续用例已通过。

手动 CLI 验收：

```sh
export LABWEAVER_BOOTSTRAP_VARS=<受保护站点文件>        # 脚本从 site.stages.<stage>.portal 校验 BASE_URL
export LABWEAVER_BASE_URL=https://<site.stages.<stage>.portal>
export LABWEAVER_CREDENTIALS_FILE=<privateDir>/cli-consumer-<stage>.json   # cluster-verification.py --seed-profile 写出，0600；之后每次运行（含轮换 consumer-1）都改写已有文件
export PATH=$HOME/.local/share/labweaver/pi-acceptance/<node 目录>/node-v22.19.0-linux-x64/bin:$PATH
python3 -I deploy/cluster-cli-verify.py --stage <dev|test> --lw <built lw path> --output <受保护 0700 目录>/cli-evidence.json \
  --vm-image <ready vm_disk 镜像 UUID> [--project <项目 UUID>]
```

仅接受 dev 或 test portal（`--stage`，缺省 dev）和受保护的真实 consumer 凭据文件（`issuer,clientId,clientSecret`，
client-credentials）。consumer 不带委托头时由 Supervisor 映射到自己的技术项目并为
editor，因此同一凭据即可创建 task/VM 与申请 tunnel；`--project` 缺省取 sandbox
create 返回的映射项目，显式给出时必须就是该项目（否则 Sandbox 403）。前提：

- `lw` 启动器使用 PATH 上的 `node`；`lw vm ssh` 需 Node.js ≥ 22.19（全局 WebSocket，
  ProxyCommand 复用同一 node），脚本在 VM 场景前检查并拒绝更低版本。
- `--vm-image` 是 Resource 目录中 `ready` 的 `vm_disk` 镜像（cloud-init Ubuntu，登录
  用户 `ubuntu`）；内置 `ubuntu-24.04` 容器镜像须为 `ready`；项目默认限额（4 CPU、
  8Gi、1 台 VM）足够，各场景串行并各自清理。
- 本机有 `ssh`、`ssh-keygen`。

场景（证据各有 `passed`，0600 写入，不使用业务 Mock）：

- `sandbox`/`csv`：带 `--env A=1 --secret-env TOKEN=@<0600 临时文件>` 创建，两轮
  CSV/PNG/ZIP、exit7、timeout、忽略 TERM 后取消、工件发布与下载 SHA-256，最后真实删除回读。
- `env`（计划 V0-1）：执行 `echo "$A $TOKEN"` 输出等于 `1 <secret>`；`lw exec get` 回读的
  执行记录除 stdout 外（argv、shell、stderr、诊断）不含 secret 值；`sandbox get` 不含 secret
  值、`secretEnvNames` 含 `TOKEN`、`env` 为 `{"A":"1"}`。secret 由 `secrets.token_urlsafe(16)`
  生成并只写入 `0600` 临时文件经 `--secret-env TOKEN=@<file>` 传入，证据只记布尔值。
  整个运行中每次 `lw` 调用的 stderr、以及除该执行（及其回读）外的 stdout 都检查是否含
  secret；命中时证据 `cliOutputOmitsSecret:false` 并在 `secretExposedBy` 只列命令名，
  `passed` 为 false。写出前若序列化结果含该值，则只写失败记录。
- `task`：解析内置 `ubuntu-24.04` 容器镜像，`lw task create --output-path out/result.txt`
  （输出路径相对任务 `/workspace`，且为单个普通文件）至 `succeeded`，`lw task logs`
  含 `task-ok`，经 `GET /api/v1/resources/{id}/artifacts`（`lw` 无该列表命令）取工件并
  下载校验内容与 SHA-256；第二个 `sleep 600` 任务运行后 `lw task cancel --wait` 为
  `cancelled`。两者以 `DELETE /api/v1/resources/{id}`（经 `lw vm delete`）删除并回读 `deleted`。
- `vm`：临时 ed25519 密钥创建 2 vCPU/4Gi/20GiB VM，`--start --wait` 至 `ready`；`lw vm ssh
  … -l ubuntu uname -a` 最多重试 5 分钟直到输出含 `Linux`；`lw vm stop --wait` 回读
  `stopped`；删除回读 `deleted`。

未给 `--vm-image` 时证据记 `vm: skipped`，`passed` 为 false，进程以非零退出并提示 VM
覆盖被跳过；任一场景失败同样非零退出。

Worker leadership 的实际 Lease 名为 `resource-<clusterUuidSimple>`；bootstrap/apply
只授予本 stage Namespace 的 Lease get/create/update/patch，测试的独立 clusterId
不会争抢业务 leader。旧固定 `resource-worker` Lease 已不被服务消费，协调时仅在
归属校验后按实际 UID precondition 删除。RuntimeClass 权限为只读 GET 且限定
`labweaver-user`、`labweaver-privileged`、`labweaver-task`，不是开放任意 RuntimeClass 修改。
测试 SA 的 Lease 必须为 `test-resource-<runUuidSimple>`，不能抢占生产 worker 的
`resource-<clusterUuidSimple>`；VAP 同时检查 Namespace 与各自前缀。项目 RoleBinding
也只允许调用者绑定自己的 SA，不能借测试身份授权 resource-worker 或其他主体。

在测试真源等待完整集成时，`cluster build --services-only` 构建全部七个 V0
部署镜像（包含独立编译的 migration），写实际 `digests.json`，仅不构建两个测试
runner。apply 只要求部署镜像；测试入口仍要求对应 runner digest，缺少时明确失败。
若需重用本轮专属固定 BuildKit 缓存，可指定 `LABWEAVER_BUILDX_BUILDER`；入口验证
stage 名及唯一版本锁中的实际 BuildKit image。完成后只删除自己创建的 builder。

Resource 的 `s3.presignEndpoint` 指向当前 stage 的公开只读 S3 HTTPS 主机，仅用于
浏览器工件 GET。Task Pod 的 GET/PUT 和服务自身 I/O 仍使用内部 endpoint。验证配置
设置 workerServiceAccount=test-runner 和独立 test-resource-<runUuidSimple> Lease；
每个 Resource fixture 进一步使用自身 run UUID，不能共享业务 worker 的 Lease。
公共工件下载必须实际跟随 302 并核对字节/hash，内部文件 API 或前端 Ready 不能替代。

contracts runner 以自己的 projected token 执行真实 Kubernetes admission case：
跨 stage Namespace dry-run 拒绝、自己的 Namespace/固定 RoleBinding 创建成功、
stage relabel/绑定另一个 SA/抢占生产 Lease 前缀拒绝，以及自身 Lease dry-run 允许。
只创建一个本 stage 临时项目 Namespace，按观察 UID precondition 删除并等待不存在；
不向测试容器发 admin kubeconfig，不触碰测试/生产对象，不把 dry-run 声称为实体部署。
该 case 与 Rust 用例一起计入真实 passed/failed 统计，保留 Namespace UID 供核对。

首次业务 apply 成功后，operator 运行 `python3 -I deploy/cluster-verification.py
--stage dev --seed-profile`，通过真实管理员 API 用 If-Match/幂等键固定 python-data
运行镜像，并创建真实 consumer，将凭据写验证 Secret；CLI consumer 凭据仅写
bootstrap 的私有目录 `cli-consumer-dev.json`（0600），不会打印秘密。

失败迁移的日志使用 `deploy/cluster-job-diagnostics.py --stage dev --job <name>
--output-dir <protected directory>` 采集。原始日志只存 0600 文件；工具从本 stage
迁移 Secret 提取精确数据库 URL/口令并生成脱敏副本，终端只输出 Pod UID、imageID、
退出状态和 locator。失败 Job 保留，不清库、不绕过 migration gate 部署应用。

CLI 手动脚本先核对真实 workspace 文件的 CSV/PNG/ZIP 与执行退出/超时/取消，
再发布和下载工件。workspace 文件读取与工件下载分别记录，后者失败会明确令整个
scenario 失败；不会把内部文件 API 成功冒充公共工件 302 下载成功。

dev/test apply 成功后可运行 `LABWEAVER_STAGE=dev LABWEAVER_BOOTSTRAP_VARS=<站点文件> python3 -I deploy/cluster-portal-check.py`，
以正常 CA/SAN 校验检查真实门户文档、sandbox runtime-config、到对应 Keycloak realm
的登录重定向及六个应用进程的 Pod Ready/UID/imageID。输出不包含 Cookie、OIDC state
或完整认证 query；它不创建业务资源，不替代后续真实登录/CLI/集群 suite。

所有上游下载均视为不可信数据：每份新下载在保护目录下独立的新建空目录中落盘，
校验唯一版本锁 SHA-256/digest 后才供 Helm/二进制等消费者使用；缓存 locator 与
手写脚本留在下载目录外。绝不从下载目录启动解释器/构建工具。读取下载内容的
Python 使用 `python3 -I`，只有受信任的仓库 helper 目录被显式加入导入路径；
CLI 每次下载也使用独立目录，不把工件、脚本或输入 CSV 混在同一目录。

Supervisor 的配置 init container 还挂载其私有 PVC，以同一非 root UID 创建
`/var/lib/labweaver/supervisor-credentials`（0700），然后才启动服务。不会因目录缺失
而放宽服务权限校验，也不会 chmod/接管已存在的其他目录。应用启动故障可通过
`python3 -I deploy/cluster-job-diagnostics.py --stage dev --pod <actual-pod-name>
--output-dir <protected-directory>` 获取保护日志；脱敏副本覆盖该 Pod 挂载/引用的
真实 stage Secret 值，终端只显示对象身份和日志 locator。

Keycloak 26.7 的受管 client 必须保留标准 `basic` client scope，令真实签发的访问
token 带 `sub`。常规 client 配置 basic/profile/email/roles；只读 directory client
使用 basic/roles 编码真实 subject 与已授予权限，管理权限仍只有 view-users。不要因
token 缺少 subject 而放宽 JWT 校验或补造 principal；先修复发行方 scope，再用新 token 验收。
既有 client 的 scope 分配使用真实 `/default-client-scopes/{scopeId}` Admin API，
scopeId 从本 realm 查询得到；不能只 PUT ClientRepresentation 的 defaultClientScopes
字段就假定绑定已经改变。bootstrap 保存实际 before/after scope 名称，身份/秘密保持不变。

## Step 12：附属网络、GPU 与注册集群

附属网络安装入口是 `deploy/ansible/playbooks/v3-attached-networks.yml`，**不是主 CNI
替换入口**。它只支持首次安装：拒绝已有同名 Multus/Kube-OVN 对象、CRD 或新增 CNI
配置文件，不接管其他安装。明确的 inventory 必须包含站点文件的全部 `worker` 节点；Cilium
委托配置必须确为 `/etc/cni/net.d/05-cilium.conflist`。

**前提：Cilium `cni.exclusive=false`。** chart 默认 `true` 会在 agent 启动时把其他 CNI
配置改名为 `*.cilium_bak`，使 Multus/Kube-OVN 静默失效。bootstrap 的 `cilium` action
显式设置 `cni.exclusive=false`、`policyCIDRMatchMode=[nodes]` 和
`updateStrategy.rollingUpdate.maxUnavailable=1`（agent 逐节点重启），失败回滚到原值；
playbook 读取 `cilium-config` 的 `cni-exclusive`，不是 `false` 即停止。stage-only bootstrap
发现它不是 `false` 也停止。

**Kube-OVN 地址是受保护部署事实，不用 chart 默认值**（默认 `10.16.0.0/16` 落在 Cilium
`10.0.0.0/8` 内，join `100.64.0.0/16` 落在 Headscale `100.64.0.0/10` 内）。受保护目录中的
`kube-ovn-ranges.json` 为 `{"defaultCidr":"172.25.0.0/16","joinCidr":"172.26.0.0/16",
"serviceCidr":"10.96.0.0/12"}`。prepare 在渲染时断言 default/join 不与 `10.0.0.0/8`、
`100.64.0.0/10`、`172.16.0.0/16`（访问网络）、`172.17–172.24.0.0/16`（节点 Docker 网桥）
重叠，三者互不重叠，且 serviceCidr 等于实时 kube-apiserver `--service-cluster-ip-range`。

两阶段执行，每阶段后独立检查（`deploy/ansible/files/v3-network-check.py`）：

```sh
E=/protected/attached-networks            # 0700
python3 -I deploy/ansible/files/v3-network-check.py baseline --evidence $E/baseline.json
python3 -I deploy/ansible/files/v3-network-check.py connect  --workers <站点 worker 节点名逗号列表> --evidence $E/before-connect.json
for phase in canary expand; do            # canary=attached-network-central 节点，expand=其余 worker；检查通过才进行下一阶段
  ANSIBLE_ROLES_PATH=deploy/ansible/roles ansible-playbook -i /protected/inventory.yml \
    deploy/ansible/playbooks/v3-attached-networks.yml -e @"$LABWEAVER_BOOTSTRAP_VARS" \
    -e attached_network_phase=$phase -e attached_network_journal=$E/journal.json \
    -e attached_network_baseline=$E/baseline.json -e attached_network_ranges=$E/kube-ovn-ranges.json
done
```

`baseline` 记录全部 Running Pod（Cilium 组件除外）的 UID、重启次数、IP 和三节点 agent
状态；`compare` 发现任何原有 Pod 改 IP 或重启即 STOP；`connect` 在临时 Namespace
跨两 worker 做 Pod→Pod、Pod→ClusterIP、DNS 检查，并要求探针 Pod IP 等于其
CiliumEndpoint 且属于所在节点的 Cilium podCIDR（即普通 Pod 仍走 Cilium）；
`restart-agent` 以 UID precondition 替换该节点的 Cilium agent。每个阶段的 playbook
依次执行：安装 → 主 CNI checksum 不变 → compare → connect → 替换该节点 agent →
`00-multus.conf`/`90-kube-ovn.conflist` 仍存在 → 再 compare。证据写在 journal 同目录。

输入的单一版本真源是 `deploy/versions.lock.yml`。已下载的 Kube-OVN v1.17.0 chart
SHA-256 为 `49eda23dd2e87c17c89505bf91c7f6dcae6da2b8f61b9b26175f0ed21921c4ff`；
chart 不含 `values.schema.json`，实际 values 和 CNI 模板使用的字段是
`cni_conf.NON_PRIMARY_CNI=true`，不是 `cni.nonPrimaryCNI`。Multus v4.3.2 上游
manifest 自带 snapshot 镜像，helper 在使用时明确替换为锁内的 `v4.3.2-thick`，
不直接安装 snapshot。OVN 生成的 CNI 文件使用 90 优先级且不覆盖基础插件。

canary 只把 Pod 型附属组件放在 `.97`，等 daemon/controller Ready，并创建新探针 Pod，
核对 Pod IP 与真实 CiliumEndpoint 的地址一致、三节点 Cilium agent Ready、原有
Pod UID 的主 IP 未变及主 CNI 配置 checksum 未变；expand 要求 `.97` 已有、`.158` 尚无两个
新增文件，才扩 DaemonSet 到 `.158`。OVN central/controller 仍固定 `.97`。
play 不设 `connection: local`：play 级 local 会被 `delegate_to: <worker>` 的任务继承，
使 worker 上的 stat/checksum/删文件实际在控制机执行（2026-11-14 canary 即因此误报"两文件
缺失"，且 rescue 删的是 `.63` 的空路径）。`tests/ansible/test_delegated_connection.py`
扫描全部 playbook 拒绝此组合。

**回滚（rescue）实际做什么**：任一阶段失败都按顺序删除 (1) 本次创建的每个 CRD 的全部实例
（Vpc/Subnet/IP/NAD 等，由仍在运行的 kube-ovn-controller 清理其 finalizer），(2) journal 中
其余对象按创建逆序（含 controller/central/DaemonSet），(3) 最后删 CRD；全部以 UID
precondition 删除并等待消失，然后只删除两 worker 上新增的 `00-multus.conf`、
`90-kube-ovn.conflist`，再从 canary 重新开始。不删 Cilium、不清存储根、不运行上游全局移除
finalizer 的卸载 hook；卡住会停止，需按实际 controller 原因处理，不将 Terminating 当回收成功。

**回滚不会清理的节点残留**（ovs-ovn/kube-ovn-cni 写在宿主上，Pod 删除后仍在）：
`ovn0`（join 地址）及其路由 `<defaultCidr> via <join 网关> dev ovn0`、OVS datapath 设备
`ovs-system`/`br-int`/`mirror0`、已加载的 `openvswitch` 内核模块、`/opt/cni/bin/{kube-ovn,
multus-shim}`、`/etc/origin/{ovn,openvswitch,ovs_ipsec_keys}`、`/run/ovn`、
`/var/run/openvswitch`、`/var/log/{ovn,openvswitch}`。它们不影响主网络（新 Pod 仍取第一个
配置 `05-cilium.conflist`），但重试前文件/目录须按"创建时间不早于本次运行开始"逐项核对后
删除。OVS datapath 设备是 openvswitch 端口，`ip link del` 返回 `Operation not supported`，
宿主又没有 `ovs-vsctl`/`ovs-dpctl`；模块 refcount 不为 0 时不能卸载。这些设备与模块
保留到重新安装（ovs-ovn 会接管同名 datapath）或经批准的节点维护处理。

2026-11-14 首次 canary 的旧回滚先删了 kube-ovn-controller，留下 6 个带
`kubeovn.io/kube-ovn-controller` finalizer 的 Vpc/Subnet/IP 卡住 3 个 CRD；经集成方批准，
按"UID 与记录一致、创建时间不早于运行开始、managedFields 为 kube-ovn-controller"三重核对，
以带 `metadata.uid` test 的 JSON patch 只移除该 finalizer。新回滚顺序避免再出现此情况。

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

若 CLI 创建在有界等待后仍 creating/unknown，不直接重试。脚本在 finally 清理前
以真实 consumer 读取 Resource 和其 operation，并保存该项目 Namespace 的
StatefulSet/PVC/Pod/events、stage Lease holder/renewTime 与创建时段 worker 日志。
`deploy/cluster-resource-diagnostics.py` 只读，不修复数据、不加 RBAC、不重放创建；
原始诊断只写指定 0700 目录的 0600 文件，主场景仍明确失败并执行显式删除。
