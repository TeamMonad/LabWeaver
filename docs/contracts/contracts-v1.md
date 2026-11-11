# 公共契约

`crates/contracts` 是 Rust wire DTO 与集中操作目录的唯一真源。生成链固定为 `cargo xtask contracts generate`（输出 `schemas/openapi/labweaver-public.v1.json`）→ `pnpm --dir web contracts:generate`（输出 `packages/client-sdk/src/generated`）。`@labweaver/client-sdk` 以 `pnpm --dir packages/client-sdk build` 构建 ESM JS 和 `.d.ts`，同时供门户、REST 参考客户端与原生 pi 扩展消费；不手改生成物。漂移检查为 `pnpm --dir web contracts:check`。

当前分支保留旧 `web/src/generated/contracts` 仅供前端完成 import 切换；新生成链不再写该目录。前端单一写入者需增加 `"@labweaver/client-sdk":"file:../packages/client-sdk"` 并更新自己的锁文件，迁移全部源码/fixture/e2e import 后删除旧目录，不增加重导出别名。新包额外导出 `/client`、`/client.gen` 与 `/core/*`，保留 transport/session epoch 的真实边界。

## Supervisor 当前接口

新领域 DTO 位于 `contracts::platform`，操作目录为 `platform_catalog::PLATFORM_ROUTES`，与真实 Axum router 一起交付：

|路由|请求 / 返回 DTO|
|---|---|
|`POST/GET /api/v1/projects`|`CreatePlatformProject` → `PlatformProject` / `PlatformProjectPage`|
|`GET/PATCH/DELETE /api/v1/projects/{id}`|`UpdatePlatformProject` → `PlatformProject`；删除结果 `{id,deleted:true}`|
|`GET/POST /api/v1/projects/{id}/members`|`SetProjectMember` → `ProjectMember` / `PlatformMemberPage`|
|`GET/PATCH/DELETE /api/v1/projects/{id}/members/{subjectId}`|`SetProjectMember`；GET/DELETE 另有必填 query `issuer`；删除 `{deleted:true}`|
|`PUT /api/v1/projects/{id}/billing`|`SetBillingProject` → `PlatformProject`|
|`GET /api/v1/projects/operations/{id}`|`PlatformOperation`|
|`GET /api/v1/user-operations`|`UserOperationPage`（按权限过滤的来源操作投影，不是全局 operation 注册表）|
|`POST/GET /api/v1/admin/clients`|`CreateConsumer` → `AcceptedOperation` / `ConsumerPage`|
|`GET/PATCH/DELETE /api/v1/admin/clients/{id}`|`ConsumerSettings` → `AcceptedOperation`；GET `Consumer`|
|`POST /api/v1/admin/clients/{id}/rotate`|`AcceptedOperation`|
|`POST /internal/v1/external-subjects/resolve`|无身份参数 → `PlatformProject`；服务/Caller 两张 JWT|
|`GET /internal/v1/consumer`|当前已验证 consumer 的 `Consumer` 策略；服务/Caller 两张 JWT，无可信身份参数|
|`POST /internal/v1/user-operations`|`UserOperationEvent` → 204；仅已配置的来源服务 JWT，可幂等重送|

所有 mutation 必须带 `Idempotency-Key`。项目 PATCH/DELETE、付款绑定、consumer PATCH 另带 `If-Match:<revision>`；冲突 409，不能覆盖草稿。业务对象、原 status/body、operation 在同一事务提交，同 scope 同摘要回放原响应，异摘要 409。列表只接受 `cursor?,limit?`，默认 50、上限 200，按 `createdAt/id DESC`，返回 `{items,nextCursor}`；cursor 只包含位置，下一页仍重新查完整权限。无效 cursor 返回 400。

项目创建同时提交 owner membership；角色仅 `owner|editor|viewer`，平台角色为 `platform_admin`。owner/管理员改项目设置与成员，不能移除最后一名 owner；创建 body 不接受任意付款账户。不存在或无范围权限返回 404；已在本项目但动作无权返回 403，成员变动下一请求生效。非空项目 DELETE 返回 409 与 `references:[{service,objectId,kind}]`，不级联假删业务资源或历史账目。

`Consumer` 字段为 `{consumerId,clientId,allowedTenants,allowedProfiles,maxActiveSandboxes,defaultClusterId,billingProjectId,canDelegateSubject,enabled,revision,createdAt}`，默认 maxActiveSandboxes=20。admin 创建/修改/轮换/停用返回 202 `{operationId,status:"accepted",statusUrl}`，跟随 URL 查询 `accepted|running|succeeded|failed|cancelled`。Keycloak 操作使用持久短 claim，HTTP 副作用不持 DB 锁；未完成命令可在进程重启后接续，不伪造成功。

Keycloak confidential client 由 Supervisor 创建，含 `labweaver.consumerId` owner 标记和 `labweaver-api` audience mapper；拒绝接管没有相同标记的已有 clientId。Secret 只写部署配置指定的 mode0700 `credentialDirectory` 下 mode0600 文件 `<consumerId>-<operationId>.json`，操作结果只给 `consumerId` 与 `credentialFile`。不要把目录放进 Git、普通日志或用户工作目录。停用首先在本地事务拒绝下一请求，再由 worker 在 Keycloak 停用；轮换使用同一持久意图的受保护随机 Secret，不重复生成另一份凭据。轮换 disabled client 不会隐式重新启用。

外部 consumer 绑定来自 JWT `azp` 与本地 enabled 记录，不来自未签名身份头。只有 `canDelegateSubject=true` 才接受成对 `X-Labweaver-Tenant/Subject`，且 tenant 必须在 allowlist；普通用户带这两个头即 403。非代调用 consumer 的 tenant 为其 clientId、subject 为其真实 JWT sub，allowlist 需包含该 tenant。显式内部 resolve 将 `(consumerId,tenantId,subjectId)` 唯一映射到技术项目，并继承已授权的一跳计费项目。付款绑定只由 platform_admin 或同时管理目标/计费项目的 owner 设置，不允许循环或链式账户。

内部 HTTP 必须使用服务器 TLS 与私有 CA。`auth::caller` 验证 `labweaver-api` 原始 JWT，并用现有 `ServiceTokenVerifier/ServiceTokenClient` 验证/缓存目标 audience 的 client-credentials JWT（Supervisor 为 `labweaver-supervisor`，服务角色 `invoke`）。Gateway 先验证公开 Bearer，再调用 `forward_caller` 覆盖 Authorization 与所有公开 Caller-Token 值。下游同时验两张 JWT；后台来源操作投影只用 worker 自身服务身份与已提交 actor 事实，不要求重放已过期用户 token。`operationSources` 显式将服务 clientId 绑定到其唯一来源，拒绝改 actor、issuer、对象、时间或终态。

Supervisor 配置由 `LABWEAVER_SUPERVISOR_CONFIG` 指向 YAML，字段：`bindAddress,issuer,allowedClientIds,allowedServiceClientIds,operationSources,jwtAlgorithms,caSecretRef,certificateSecretRef,privateKeySecretRef,databaseUrlSecretRef,keycloakAdminBase,keycloakAdminClientId,keycloakAdminSecretRef,credentialDirectory,migrationsRoot`。Keycloak adminBase 为 HTTPS `/admin/realms/<stage>/`；其独立 client 只需要 realm-management 的 manage-clients/view-clients。Secret refs 为受保护文件，不内联密码。`/healthz` 是进程存活，`/readyz` 比较 platform migration history；未知/落后/checksum 不符不可就绪。

共享 JSON 使用 camelCase，ID 生成 UUIDv7，时间 RFC3339 UTC，金额沿用 `resource::FixedDecimal` 字符串。ProblemDetails 保留 `status,diagnosticCode,detail,requestId,violations`；新代码采用 `unauthenticated,forbidden,not_found,conflict,idempotency_conflict,invalid_argument,quota_exceeded,insufficient_credits,rate_missing,capability_unavailable,cluster_unavailable,path_outside_workspace,output_limit_exceeded,resource_creation_failed`。旧 LW_* 诊断只为尚未切换的旧服务暂留。

人类 CLI 原生 OAuth helper 位于 `auth::device`：Keycloak Device Authorization Grant public client 固定 `labweaver-cli`，token 文件 `$XDG_CONFIG_HOME/labweaver/tokens.json`（无 XDG 则 `$HOME/.config`），0600，logout 删除本人文件。它不是伪造用户或长期固定 token。原生 pi 使用预注册 `labweaver-pi` 的本地 callback 与原生 refresh；CLI/UI 包在各自工作包接入这些真实入口，不另写 Agent loop。

## Resource v3 契约

通用 DTO 位于 `contracts::resource`，新路由目录为 `resource_catalog::RESOURCE_ROUTES`。`ResourceKind` 完整包含 `container|vm|task|volume|network`；未部署能力必须返回 `capability_unavailable`，不能返回伪成功。`CreateResource` 固定携带 projectId、clusterId、owner、kind、spec。场景服务的 container spec 可带不可变 profile 快照与绝对 maxExpiresAt；普通 project 调用使用服务器授权默认值。VolumeMount 通过稳定 volume resourceId 引用卷，private 卷只允许所属 Workspace 挂载。

Rust 调用方使用 `resource-client::ResourceClient`，显式传入 CA 验证的 HTTP client、HTTPS base URL 和现有 ServiceTokenClient。新动作使用 `Authorization::Caller`，转发目标 audience 服务 JWT 与原始 Caller JWT；已受理场景操作的恢复使用 `Authorization::Continuation(operationId)`，只发送服务 JWT 与 `X-Labweaver-On-Behalf-Of-Operation`。Resource 必须回读来源服务的 operation 并验证 project、owner、action 和 intent；不得把该头当作无条件授权或保存用户 token。

Execution 接受可选稳定 executionId、argv/shell 二选一、cwd 和 timeoutSeconds；waitSeconds 仅用于有界观察，不属于业务幂等摘要。文件 PUT 是原始字节，If-Match 为内容 SHA256；工件路径是稳定认证下载 URL，不能把五分钟 presign 存作永久链接。终端返回稳定 terminalId，Gateway 通过内部 stream/authorize 端点使用双 JWT 连接并重新授权，真实输入才延长活动时间。

Resource 进程使用 `resource-service --mode api` 或 `--mode worker`，配置文件由 `LABWEAVER_RESOURCE_CONFIG` 指定（完整字段真源为 `services/resource-service/src/settings.rs::Config`）。API 仅监听服务器 TLS；worker 只使用显式 kubeconfigSecretRef，不回退本机管理员凭据，并核对 apiServer 和实际 kube-system UID。每集群在本 stage Namespace 竞争 Kubernetes Lease，失去领导权中断派发并将投影置 unknown；重新 list/watch 后恢复。项目 Namespace 先创建固定受准入保护的 `lw-{stage}-worker` RoleBinding（唯一 `lw-resource-project` ClusterRole 与本 stage resource-worker SA），再配额、默认隔离和计算。

stagingDirectory 必须是本 stage API 与 worker 共享的受保护持久卷路径，不能用 Pod 临时目录；文件以 mode0600 冻结，业务意图提交后才由 worker 发起 runtime/S3 副作用。S3 配置必须启用版本，并固定 uploadTtlSeconds=300。文件写入保存原内容摘要和派发检查点，进程重启后只确认同一已写摘要或继续未完成写入，不覆盖后来变更；工件先冻结、逐个流式上传/回读校验、最后整批发布，失败清 staging。NFS diskGiB 是 PVC 申请容量，不是每会话硬配额，单会话仍可能耗尽共享池。

`POST /api/v1/resources/operations/{id}/retry` 使用新幂等键重试原失败 operation，保留已观察 UID/步骤，不重建成功资源。表单 PATCH 与 manifest PUT 都保存 native generation/spec 摘要；已应用步骤保存自己的 applied 摘要，部分失败重试不能覆盖外部修改。直接 manifest PUT 仍要求 resourceVersion/If-Match。`GET /api/v1/clusters` 与 `/{id}` 只返回已注册事实，不暴露 credential locator；不存在的 clusterId 返回 404。此批只开放 container 与 volume，vm/task/network 仍明确 capability_unavailable，后续库接线不得视为已验收能力。

共享卷 `VolumeResourceSpec.shared=true,private=false` 可由同项目其他 Workspace 挂载；private 卷只能同 owner Workspace 挂载，且不能通过通用文件根读取。容器删除只清专属 runtime/workspace PVC，不删除显式绑定卷。retain 是场景 teardown 策略，授权的显式 DELETE volume 在无容器引用后真正回收 PVC。普通用户不能直接修改场景所有资源。

私有 pi 传输为 `POST /internal/v1/resources/{id}/pi/{op}`。piStart/piStop/piWriterAcquire/piWriterRelease/piInput 返回 202 AcceptedOperation，查询 ResourceOperation.result 得到原始 runtime 结果，无额外 result 嵌套；piStatus/piOutput 返回 200 原始观察。只有 piStatus 可被 viewer 读取；piOutput 包含原生会话内容，即使只读也要求 editor/owner。控制动作统一由 Resource 注入 operationId 作为 deliveryId；runtime 对不确定投递明确 interrupted、不自动重发。配置 gatewayClientIds 明确允许 Gateway 双 JWT 调用状态、输出、writer 和 input 数据面；启动/停止仍只属于 Workspace 服务。`PUT .../pi/credentials` 只接受所属 Workspace 服务与已受理 operation，intent 只存 bodySha256，秘密正文不落 Resource DB/receipt；runtime 原子写私有卷。终端使用 runtime 返回的 session/socketPath/attachArgv 映射，不硬编码 pi 的 tmux socket，也不创建第二个 Agent loop。

`piWriterRenew` 为独立的临时连接租约心跳：只允许 gatewayClientIds 中的服务携带当前 editor/owner Caller token，立即返回 200 runtime ack，不创建业务 operation、不重放输入、不续 Sandbox 活动时间。Gateway 断开后由 runtime writer lease 到期释放写者；状态 ping 不能代替真实终端输入。

`resource_platform` 测试只在集群运行，使用 `LABWEAVER_TEST_DATABASE_URL` / `LABWEAVER_TEST_DATABASE_TEMPLATE=lw_test_template` 克隆每例独立 DB；同时需要真实 OIDC、受保护用户/服务 token 文件、`LABWEAVER_TEST_KUBECONFIG` 和 `LABWEAVER_TEST_RESOURCE_CONFIG`。本机只做 no-run。旧 `src/credits/` 完整保留但不编译，由 Credits 工作包迁移；旧财务行为测试源码也保留、默认不自动发现，不能因此宣称新 Credits 行为已通过。

## 尚未切换的旧服务参考（不重新部署）

以下小节只描述保留源码中旧调用者的行为。新 Supervisor 项目接口以本页上方和生成 OpenAPI 为准；其余旧服务及这些参考在对应新领域接管后删除。


## 任务进度查询

`GET /api/v1/projects/{projectId}/agent-runs/{runId}/task-progress` 使用原 AgentRun 读取权限。`GET /api/v1/projects/{projectId}/me/evaluation-tasks/{runId}` 使用学生自己的评测读取权限，并在 Evaluation 检查项目与 actor；其他人的 run 返回 404。两者只读，不授予新的取消或重试权限。

学生从 Freeze 接受响应取得 submissionId 后，可用 `GET /api/v1/projects/{projectId}/me/evaluation-tasks/submissions/{submissionId}` 查询最近创建的所属评测 Run，返回同一进度 DTO。异步任务尚未创建时返回 404；其他项目或其他 actor 的提交也返回 404。该查询不创建任务，重试同一 URI 即可刷新。

响应以 `current` 返回每个 track/step 的当前尝试，以 `history` 分页返回旧尝试。查询只接受 `cursor` 与 `limit`（默认 50，范围 1–100），删除 `page`、`pageSize` 和 `hasMore`，不保留 offset 兼容入口。响应 `nextCursor=null` 表示历史末页；续页保留各 track/step 的当前尝试，不能把旧失败显示为当前进度。Agent 的同一业务尝试可能包含多个执行代次，旧代次留在历史；Evaluation 未领取的步骤以 attempt 0 表示，尚无 TaskRunId。

游标沿用服务端 HMAC-SHA256、规范化 base64url JSON 和 current/previous 密钥轮换，签名覆盖版本、key ID、端点、actor、项目、run、该 run 的权威 course_id（包括 `null`），以及提交查询的 submissionId。跨范围或篡改返回 400 / `LW_TASK_PROGRESS_PAGE_INVALID`。每次请求重新验证当前会话与项目权限，Evaluation 在签发/验证边界时核对已签名课程与run记录，并在 SQL `LIMIT` 前限定项目、actor 和 run；游标不授予访问权限。Agent 按不可变 `(attempt, executionGeneration, track)` 降序，Evaluation 按 PG 原始精度 `(created_at, step_run_id, attempt)` 降序读取 `limit+1`；不回查仍存活的上一页末项。删除锚点不阻断续页，边界之前的新历史需刷新首页。这是当前事实的 keyset 遍历，不是跨 HTTP 数据库快照；提交关联了较新的 run 时旧续页失败，重新从首页读取。

Web 进度消费者通过共享 cursor helper 读完所有历史页，再发布本次完整读取；缺失/空串/非法类型或重复 `nextCursor` 失败关闭，不把部分历史计作完整历史。保留的上一份成功进度仍明确为旧读取，读取失败不会冒充新进度。

Work 配置脚本执行沿用现有环境和 Agent 已保存的执行意图；进度显示该阶段，但不补造新的 sandbox TaskRunId。生成阶段的旧执行代次保留在历史。

`phase` 来自业务检查点和 Resource 权威事实，区分等待批准、分配、执行和待清理。`diagnosticCode` 保留当前阻塞或失败原因；`taskRunId` 和 `resourceRequestId` 关联真实记录。`nextSteps` 只列已有操作 ID，客户端仍按项目、角色及服务端状态检查使用；没有公共入口的 Evaluation 取消/重试不会以可用按钮列出。

进度读取不返回命令、凭据、评分输入、分数或 Kubernetes 对象。Resource 绑定缺失或暂时不可用返回 503 / `LW_TASK_PROGRESS_RESOURCE_UNAVAILABLE`，不返回旧失败作为新进度。读取时 owner 改变则有界重读，仍不稳定时返回 409 / `LW_TASK_PROGRESS_CHANGED`。响应使用 `Cache-Control: no-store`，事件用于提示刷新，不能替代权威查询。

跨课程、有课与无课的边界重用作为无效游标以 HTTP 400 拒绝。Evaluation 的 Resource 响应项目或申请者身份不符返回 HTTP 409 / `LW_TASK_PROGRESS_IDENTITY_MISMATCH`；三轮重读后 run revision 或尝试集合仍变化返回 HTTP 409 / `LW_TASK_PROGRESS_CHANGED`。这些下游身份和并发读冲突不是游标边界错误。

这两个接口读取指定任务，不新增全项目任务聚合。项目 AgentRun 与 Resource 项目申请列表使用下文的稳定游标，并保留各领域的权威状态。客户端不能把单页或可见项数量当作全项目完整任务数。

## 格式与错误

标识使用现有领域 UUID 类型，revision 和业务序列继续使用既有约束。输入拒绝冲突、未知字段、路径越界和非法数值。错误使用可读 Problem Details 与稳定 diagnostic，保留足够上下文但不记录 Secret 或用户正文。

内容摘要和镜像 digest 用于真实输入与产物完整性；运行时不要求开发证明包或固定镜像数量。生成与校验命令以当前 xtask 和 Web scripts 为准，修改公共契约必须重新生成并检查所有消费者。


## 课程日历与名单导入

Control 是课程开放/截止、时区和迟交规则的唯一事实来源。日历输入接受带 offset 的 RFC3339 instant（可含亚毫秒，统一截到 UTC 毫秒后持久化）；响应始终为 `Z` 结尾的 UTC 毫秒。`timeZone` 必须是数据库可识别的 IANA 时区，仅用于用户输入/展示换算，不改变已解析 instant。开放区间为 `[openAt, dueAt)`：恰好 openAt 时开放，恰好 dueAt 时已迟交或关闭。`allow_with_mark` 在 dueAt 起允许迟交，直至可选 `lateUntil`；到达 lateUntil 即 hard close，未设置则允许迟交而不设自动关闭时间。`hard_close` 在 dueAt 起拒绝提交，不可同时设置 lateUntil。

`PATCH /api/v1/courses/{courseId}/calendar` 使用 `If-Match` 更新既有修订；首次创建不传 If-Match，教师身份本身不够，仍须当前课程 instructor 成员。不存在的日历读返回 404，旧修订更新返回 409。TA 可浏览但不能更改日历或名单。学生视图通过 `GET /api/v1/courses/{courseId}/student-view` 只返回调用者自己的成员事实与课程日历。

名单 CSV 必须含 `campusUsername` 列，可含 `role` 列；角色允许 `participant` 或 `teaching_assistant`，不提供 role 时按 participant 处理。未知列、无效角色或 malformed row 拒绝，不允许 CSV 授予 instructor。`POST /api/v1/courses/{courseId}/roster/import` 要求幂等键；Access 先以精确校园用户名查询身份，再将解析后的 actor ID 交由 Control。逐行结果标记新建、已是成员或本文件重复行；同请求重试返回原结果，不能新增第二条 membership。已撤权或已过期的旧成员重新导入时修订递增并重新激活，新增/重新激活都在成员事务中发出 `member_authorization.changed.v1`；已有有效成员不重复发事件。

### 课程实验个人与小组策略

`POST /api/v1/courses/{courseId}/experiments` 通过 `policy=individual|group` 绑定模板 release。当前课程 instructor 可创建，TA 和学生不能发布；平台管理员保留管理权限。创建要求 `Idempotency-Key`。

`POST /api/v1/courses/{courseId}/experiments/{experimentId}/groups` 只接受小组策略。创建前提交成员列表、成员付款人 `payerActorId`、付款项目 `payerProjectId` 与 `payerConsent=true`；不自动分账。相同幂等键与相同正文返回原小组，换正文返回 `LW_IDEMPOTENCY_CONFLICT`。既有小组的付款人与付款项目不能被成员变更替换。

Resource 启动准入与审批事务、Evaluation 冻结协调器都读取该课程和 release 对应的 Control 日历：开放前返回 `LW_COURSE_EXPERIMENT_NOT_OPEN`，截止且不允许迟交或到达 `lateUntil` 后返回 `LW_COURSE_EXPERIMENT_CLOSED`。开放窗口与允许迟交窗口均可继续；拒绝不创建新的租约、用量、费用或冻结提交。审批前取得的运行绑定不能绕过审批时的日历检查。FrozenSubmission 当前没有迟交标记字段（`CONTRACT_GAP`），不要从冻结对象推断迟交状态。

## 组织账号搜索

`GET /api/v1/directory/users` 仅用于按关键词选取项目成员，不是组织账号的全量浏览接口。必须提供至少 2 个字符的 `query`，可选 `limit` 范围为 1–50（默认 25）。Keycloak Admin 用户接口没有稳定的续页键，因此响应只返回有限的 `items` 和 `truncated`；`truncated=true` 时应缩小关键词，不能使用 `page`、`pageSize`、`offset` 或续页游标。传入未知或已删除的分页参数返回 400。精确用户名添加流程仍使用独立的 exact lookup。

材料上传的查询、取消、恢复和限额见[材料上传与内容身份](material-uploads.md)。学生冻结提交继续使用[Collector 契约](submission-collector-v1.md)。
项目 Credits 账户、预占与不可变账目接口见 [项目 Credits](project-credits.md)。Rust 真源位于 `resource::credits`，Schema/OpenAPI 与 Web SDK 从此真源生成。
当前用户通知、已读状态、提醒与邮件投递边界见 [通知契约](notifications.md)。

## 项目进行中列表

`GET /api/v1/projects/{projectId}/agent-runs` 和
`GET /api/v1/projects/{projectId}/resource-requests` 保留各领域服务的权威状态，不做跨服务聚合。
两者均支持重复的 `state` 查询参数、`limit`（1–100，默认 50）和不透明的 HMAC 签名 `cursor`；响应统一为
`{items, nextCursor}`。游标签名覆盖项目范围、状态过滤、快照上界以及排序键
（`createdAt DESC, id DESC`），下一页不得复用其他过滤条件的游标；首次查询的快照上界由数据库
查询开始时的 `clock_timestamp()` 捕获。

AgentRun 游标绑定项目和状态过滤；ResourceRequest 游标另外绑定可选课程和 actor 范围。非管理员资源申请列表
只返回当前会话 actor 自己提交的申请，管理员才可读取项目内全部申请。非法、篡改或跨范围游标返回
`LW_AGENT_RUN_HISTORY_CURSOR_INVALID` 或 `LW_RESOURCE_REQUEST_CURSOR_INVALID`；项目权限失败仍返回
`LW_ACCESS_DENIED`。

## Access 与 Evaluation 列表续页

Access 的 SSH 公钥列表和环境 AccessGrant 列表复用 `{items, nextCursor}`。
`limit` 范围为 1–100，默认 50。把响应中的非空 `nextCursor` 原样传给下一次请求；
`nextCursor=null` 表示本次读取没有后续记录。不要从公开的毫秒时间戳自行构造游标。
SSH 公钥按数据库 `created_at ASC, key_id ASC` 排序；AccessGrant 按
`created_at DESC, grant_id DESC` 排序。数据库先限制当前 actor、环境、状态与 endpoint，
再取页，因此其他用户的记录和不匹配 endpoint 的记录不占页容量。
游标绑定 actor 及过滤条件，不能跨用户、环境或过滤条件重用。非法游标返回
`LW_CONTRACT_DOCUMENT_INVALID`。这两类游标不是新的授权凭据；每次查询仍应用真实会话权限。

Evaluation release 列表按 `published_at DESC, release_id DESC` 排序；学生结果列表按
不可变的 `created_at DESC, run_id DESC` 排序，而不是会随重评、清理更新的 `updated_at`。
游标保存完整的数据库排序键和查询范围，不依赖签发游标的那条记录继续存在或仍为 active。
原 release 被撤回后，后续页仍可继续。学生结果游标不能跨 actor 复用。

这些续页是 keyset 读取，不是跨 HTTP 请求保持的数据库事务快照。并发删除的记录不再返回；
新增记录若排在已访问边界之前，需要刷新列表才能看到。并发新增/删除不会移动既有记录的排序键，
也不会因为删除上一页末项而重复或跳过仍符合过滤条件的记录。状态或权限改变后，每页采用当前权限，
不承诺重放已失效的记录。Agent 历史游标同样保留 PostgreSQL 微秒精度，公开 DTO 仍使用毫秒。

## Resource 管理、目录与账务列表

以下 GET 接口统一使用 `cursor` 与 `limit`（默认 50，范围 1–100），返回 `{items, nextCursor}`：

- `/api/v1/resource-requests`：平台管理员的全局申请。
- `/api/v1/resource-leases`：平台管理员的全局租约。
- `/api/v1/projects/{projectId}/resource-leases`：项目租约；保留可选 `courseId`，非管理员仅可见本人申请的租约。
- `/api/v1/resource/rates`、`/api/v1/resource/gpu-catalog`：已授权调用者可读的费率/GPU 目录历史。
- `/api/v1/projects/{projectId}/charges`、`/api/v1/projects/{projectId}/usage`：平台管理员的项目费用与用量。
- `/api/v1/projects/{projectId}/credits/ledger`、`/api/v1/projects/{projectId}/credits/holds`：当前项目成员或平台管理员可读的账目与预占。

这些接口不再返回无界数组，也不接受 `page`/`pageSize`。各集合按 Resource0024 生成的不可变唯一 `ordinal DESC` 排序；目录的显示分组或费率生效时间不作为续页键。迁移时已有记录获得稳定序号，但不承诺用该序号还原历史提交时序。每页在 SQL `LIMIT` 前应用项目、课程和 owner 过滤，并读取 `limit+1` 判断是否确有下一页。末页返回 `nextCursor=null`，不额外提供空续页。

客户端只把显式 `nextCursor=null` 视为末页；续页值必须为非空字符串。缺失游标、空字符串、布尔值、数值、数组或对象均为无效响应，显示中文诊断并拒绝整次集合读取，不把已读的部分费率或 GPU 目录当作完整结果。重复游标同样报错，不循环读取或静默终止。

复用 Resource 已有 canonical base64url/HMAC-SHA256 编码、当前/上一把签名密钥和轮换规则。签名绑定集合、项目、课程和 owner 范围，篡改或换范围重用游标返回 `400/LW_RESOURCE_REQUEST_CURSOR_INVALID`；每次查询仍验证真实身份及当前权限。游标保存序号，不回查上一页锚点。删除锚点、同时间戳、状态更新不改变剩余行的续页位置。并发插入分配的新序号排在边界之前，要刷新首页才能看到；这不是跨 HTTP 请求的事务快照，不承诺包含尚未提交的并发写。账务流水仅做只读分页，不合并、不重算、不删除原有账目。项目申请列表保持上一节已有的时间+ID快照游标，不改变其状态过滤契约。

## Environment 清理身份检查点

持久化及内部 NATS 使用的 `EnvironmentOperation` 包含可选 `cleanupTarget`：namespace、原 UID
及 shared namespace 待删 Work 对象的 `ExecutionObjectRef`。新接受的操作持久写入
`cleanupProtocolVersion=1`，证明首次 DELETE 必须先观察、经 owner lease/CAS 保存身份。
缺少标记且没有绑定的旧 Accepted/Running/Cancelling 操作和已排定重试只诊断，不得接管后重新捕获。
这两个字段不属于客户端清理授权参数，也不会出现在公开环境详情或公开操作快照中。
详情使用显式 `PublicEnvironmentInstance`/`PublicEnvironmentOperation` 投影；Access 对公开字段
继续复用权威 aggregate 的校验，不重建或推导私有清理身份。Schema/SDK 从 Rust 真源生成，
列表接口、分页响应及操作状态枚举不变，前端继续使用公开快照与已有诊断。

