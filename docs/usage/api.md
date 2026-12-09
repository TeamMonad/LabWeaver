# API 说明

LabWeaver 门户、CLI 与脚本都通过 `/api/v1` 下的公开 HTTP API 工作。本页由仓库内的
OpenAPI 3.1 文档 `schemas/openapi/labweaver-public.v1.json` 生成：在 `web/` 目录运行
`npm run docs:api` 重新生成端点列表，随代码一起提交。所有写操作都要求 `Idempotency-Key`
请求头；同一 key 重复提交返回同一结果，不会重复执行。

<!-- generated:api -->

## 认证方式

每个端点声明它接受的认证方式（OpenAPI 的 `security` 字段）：

| 方案 | 说明 |
| --- | --- |
| `bearerJwt` | Bearer JWT，经 `Authorization: Bearer <token>` 提交 |
| `bffSession` | 门户浏览器会话 cookie（`__Host-labweaver_session`），门户登录流程签发 |
| `serviceJwt` | Bearer JWT，经 `Authorization: Bearer <token>` 提交 |

门户页面使用会话 cookie；CLI（`lw`）与脚本使用个人访问令牌（Bearer）。服务间调用使用
服务 JWT，不经过公网入口。

## 错误格式

所有错误都是 `application/problem+json`（RFC 9457），模式为
`ProblemDetails`：

| 字段 | 类型 | 出现 | 说明 |
| --- | --- | --- | --- |
| `detail` | string | 总是 |  |
| `diagnosticCode` | string | 总是 | 稳定的平台诊断码，页面据此链接手册锚点 |
| `instance` | string | 总是 |  |
| `requestId` | string | 总是 | 本次请求的标识，报障时提供 |
| `retryable` | boolean | 总是 | 是否可安全重试 |
| `status` | integer | 总是 |  |
| `title` | string | 总是 |  |
| `traceId` | string | 可能 | 分布式追踪标识（可选） |
| `type` | string | 总是 |  |
| `violations` | array | 可能 | 逐字段的校验失败列表 |

HTTP 状态码表达大类（400 请求无效、401 未认证、403 无权限、404 不存在或不可见、
409 冲突、422 校验失败、503 依赖不可用），`diagnosticCode` 表达确切原因。

## 端点列表

共 258 个端点，按服务标签分组。

### Supervisor（68）

| 方法 | 路径 | 操作 | 说明 |
| --- | --- | --- | --- |
| GET | `/api/v1/admin/accounts` | `listAccounts` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/admin/accounts` | `createAccount` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/admin/accounts/disable` | `disableAccounts` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/admin/accounts/import` | `importAccounts` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/admin/accounts/{id}` | `getAccount` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| PATCH | `/api/v1/admin/accounts/{id}` | `updateAccount` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/admin/accounts/{id}/disable` | `disableAccount` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/admin/accounts/{id}/enable` | `enableAccount` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/admin/accounts/{id}/reset-password` | `resetAccountPassword` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/admin/announcements` | `listAnnouncements` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/admin/announcements` | `createAnnouncement` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| DELETE | `/api/v1/admin/announcements/{id}` | `withdrawAnnouncement` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/admin/audit` | `listAuditEvents` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/admin/clients` | `listConsumers` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/admin/clients` | `createConsumer` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| DELETE | `/api/v1/admin/clients/{id}` | `disableConsumer` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/admin/clients/{id}` | `getConsumer` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| PATCH | `/api/v1/admin/clients/{id}` | `updateConsumer` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/admin/clients/{id}/rotate` | `rotateConsumer` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/admin/feedback` | `listFeedback` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/admin/feedback/{id}/resolve` | `resolveFeedback` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/admin/organizations` | `listOrganizations` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/admin/organizations` | `createOrganization` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| DELETE | `/api/v1/admin/organizations/{id}` | `deleteOrganization` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/admin/organizations/{id}` | `getOrganization` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| PATCH | `/api/v1/admin/organizations/{id}` | `updateOrganization` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/admin/organizations/{id}/admins` | `listOrganizationAdmins` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/admin/organizations/{id}/admins` | `addOrganizationAdmin` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| DELETE | `/api/v1/admin/organizations/{id}/admins/{subjectId}` | `deleteOrganizationAdmin` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/admin/organizations/{id}/import` | `importOrganizationMembers` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/admin/organizations/{id}/members` | `listOrganizationMembers` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/admin/organizations/{id}/members` | `addOrganizationMember` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| DELETE | `/api/v1/admin/organizations/{id}/members/{subjectId}` | `deleteOrganizationMember` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/admin/organizations/{id}/rules` | `listAssignmentRules` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/admin/organizations/{id}/rules` | `createAssignmentRule` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| DELETE | `/api/v1/admin/organizations/{id}/rules/{ruleId}` | `deleteAssignmentRule` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/admin/policies` | `listPolicies` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/admin/policies` | `publishPolicy` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/admin/site-settings` | `getSiteSettings` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| PUT | `/api/v1/admin/site-settings` | `updateSiteSettings` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/announcements` | `listCurrentAnnouncements` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/directory/users` | `searchDirectoryUsers` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/feedback` | `createFeedback` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/me` | `getMe` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/me/ssh-keys` | `listSshKeys` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/me/ssh-keys` | `addSshKey` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| DELETE | `/api/v1/me/ssh-keys/{id}` | `deleteSshKey` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/notifications` | `listNotifications` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/notifications/read` | `markNotificationsRead` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/organizations/{id}/usage` | `getOrganizationUsage` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/policies/accept` | `acceptPolicies` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/policies/current` | `getCurrentPolicies` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/projects` | `listPlatformProjects` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/projects` | `createPlatformProject` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/projects/operations/{id}` | `getPlatformOperation` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| DELETE | `/api/v1/projects/{id}` | `deletePlatformProject` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/projects/{id}` | `getPlatformProject` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| PATCH | `/api/v1/projects/{id}` | `updatePlatformProject` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/projects/{id}/audit` | `listProjectAuditEvents` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| PUT | `/api/v1/projects/{id}/billing` | `setPlatformBilling` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/projects/{id}/members` | `listPlatformMembers` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| POST | `/api/v1/projects/{id}/members` | `setPlatformMember` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| DELETE | `/api/v1/projects/{id}/members/{subjectId}` | `deletePlatformMember` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/projects/{id}/members/{subjectId}` | `getPlatformMember` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| PATCH | `/api/v1/projects/{id}/members/{subjectId}` | `updatePlatformMember` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/site` | `getSite` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/site/logo` | `getSiteLogo` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |
| GET | `/api/v1/user-operations` | `listUserOperations` | Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomi… |

### Resource（84）

| 方法 | 路径 | 操作 | 说明 |
| --- | --- | --- | --- |
| GET | `/api/v1/admin/billing-settings` | `getBillingSettings` | — |
| PUT | `/api/v1/admin/billing-settings` | `putBillingSettings` | — |
| POST | `/api/v1/admin/credits/batch` | `batchCredits` | — |
| GET | `/api/v1/admin/credits/operations` | `listCreditOperations` | — |
| POST | `/api/v1/admin/credits/operations` | `createCreditOperation` | — |
| GET | `/api/v1/admin/devices` | `listAdminDevices` | — |
| GET | `/api/v1/admin/egress-policies` | `listEgressPolicies` | — |
| POST | `/api/v1/admin/egress-policies` | `createEgressPolicy` | — |
| DELETE | `/api/v1/admin/egress-policies/{name}` | `deleteEgressPolicy` | — |
| GET | `/api/v1/admin/egress-policies/{name}` | `getEgressPolicy` | — |
| PATCH | `/api/v1/admin/egress-policies/{name}` | `updateEgressPolicy` | — |
| GET | `/api/v1/admin/images` | `listAdminImages` | — |
| POST | `/api/v1/admin/images` | `createImage` | — |
| GET | `/api/v1/admin/images/lxc-catalog` | `getLxcCatalog` | — |
| DELETE | `/api/v1/admin/images/{id}` | `deleteImage` | — |
| GET | `/api/v1/admin/images/{id}` | `getImage` | — |
| PATCH | `/api/v1/admin/images/{id}` | `updateImage` | — |
| POST | `/api/v1/admin/images/{id}/complete` | `completeImageUpload` | — |
| GET | `/api/v1/admin/nodes` | `listAdminNodes` | — |
| PATCH | `/api/v1/admin/nodes/{nodeName}` | `updateAdminNode` | — |
| GET | `/api/v1/admin/project-limits/{projectId}` | `getAdminProjectLimits` | — |
| PUT | `/api/v1/admin/project-limits/{projectId}` | `putAdminProjectLimits` | — |
| GET | `/api/v1/admin/queues` | `listAdminQueues` | — |
| PUT | `/api/v1/admin/queues/{nodeGroup}` | `putAdminQueueQuota` | — |
| GET | `/api/v1/admin/rates` | `listRates` | — |
| POST | `/api/v1/admin/rates` | `publishRate` | — |
| GET | `/api/v1/admin/usage` | `getAdminUsage` | — |
| DELETE | `/api/v1/artifacts/{artifactId}` | `deleteArtifact` | — |
| GET | `/api/v1/artifacts/{artifactId}` | `getArtifact` | — |
| GET | `/api/v1/artifacts/{artifactId}/download` | `downloadArtifact` | — |
| GET | `/api/v1/billing/projects/{projectId}/account` | `getProjectCreditAccount` | — |
| GET | `/api/v1/billing/projects/{projectId}/alert-threshold` | `getProjectBalanceAlert` | — |
| PUT | `/api/v1/billing/projects/{projectId}/alert-threshold` | `putProjectBalanceAlert` | — |
| GET | `/api/v1/billing/projects/{projectId}/charges` | `listProjectCharges` | — |
| GET | `/api/v1/billing/projects/{projectId}/entries` | `listProjectCreditEntries` | — |
| GET | `/api/v1/billing/projects/{projectId}/usage` | `listProjectUsage` | — |
| GET | `/api/v1/clusters` | `listClusters` | — |
| GET | `/api/v1/clusters/{id}` | `getCluster` | — |
| POST | `/api/v1/consoles/{consoleId}/connect` | `connectConsole` | — |
| GET | `/api/v1/egress-policies` | `listEgressPolicySummaries` | — |
| GET | `/api/v1/images` | `listImages` | — |
| GET | `/api/v1/me/devices` | `listMyDevices` | — |
| DELETE | `/api/v1/me/devices/{deviceId}` | `deleteMyDevice` | — |
| GET | `/api/v1/node-groups` | `listNodeGroups` | — |
| GET | `/api/v1/pools` | `listPools` | — |
| GET | `/api/v1/pools/{id}` | `getPool` | — |
| PATCH | `/api/v1/pools/{id}` | `updatePool` | — |
| GET | `/api/v1/pools/{id}/allocation` | `getPoolAllocation` | — |
| GET | `/api/v1/project-limits/{projectId}` | `getProjectLimits` | — |
| GET | `/api/v1/reservations` | `listReservations` | — |
| POST | `/api/v1/reservations` | `createReservation` | — |
| GET | `/api/v1/resource-requests` | `listResourceRequests` | — |
| POST | `/api/v1/resource-requests` | `createResourceRequest` | — |
| POST | `/api/v1/resource-requests/{id}/approve` | `approveResourceRequest` | — |
| POST | `/api/v1/resource-requests/{id}/cancel` | `cancelResourceRequest` | — |
| POST | `/api/v1/resource-requests/{id}/reject` | `rejectResourceRequest` | — |
| GET | `/api/v1/resources` | `listResources` | — |
| POST | `/api/v1/resources` | `createResource` | — |
| GET | `/api/v1/resources/operations/{id}` | `getResourceOperation` | — |
| POST | `/api/v1/resources/operations/{id}/cancel` | `cancelResourceOperation` | — |
| POST | `/api/v1/resources/operations/{id}/retry` | `retryResourceOperation` | — |
| DELETE | `/api/v1/resources/{id}` | `deleteResource` | — |
| GET | `/api/v1/resources/{id}` | `getResource` | — |
| PATCH | `/api/v1/resources/{id}` | `updateResource` | — |
| GET | `/api/v1/resources/{id}/artifacts` | `listResourceArtifacts` | — |
| POST | `/api/v1/resources/{id}/artifacts` | `publishResourceArtifacts` | — |
| POST | `/api/v1/resources/{id}/consoles` | `createResourceConsole` | — |
| GET | `/api/v1/resources/{id}/executions` | `listResourceExecutions` | — |
| POST | `/api/v1/resources/{id}/executions` | `createResourceExecution` | — |
| GET | `/api/v1/resources/{id}/executions/{executionId}` | `getResourceExecution` | — |
| POST | `/api/v1/resources/{id}/executions/{executionId}/cancel` | `cancelResourceExecution` | — |
| GET | `/api/v1/resources/{id}/executions/{executionId}/events` | `streamResourceExecutionEvents` | — |
| GET | `/api/v1/resources/{id}/files` | `getResourceFiles` | — |
| PUT | `/api/v1/resources/{id}/files` | `putResourceFile` | — |
| GET | `/api/v1/resources/{id}/logs` | `getResourceLogs` | — |
| GET | `/api/v1/resources/{id}/manifest` | `getResourceManifest` | — |
| PUT | `/api/v1/resources/{id}/manifest` | `putResourceManifest` | — |
| GET | `/api/v1/resources/{id}/metrics` | `getResourceMetrics` | — |
| POST | `/api/v1/resources/{id}/start` | `startResource` | — |
| POST | `/api/v1/resources/{id}/stop` | `stopResource` | — |
| POST | `/api/v1/resources/{id}/terminals` | `createResourceTerminal` | — |
| POST | `/api/v1/resources/{id}/tunnels` | `createResourceTunnel` | — |
| GET | `/api/v1/terminals/{terminalId}` | `getResourceTerminal` | — |
| POST | `/api/v1/terminals/{terminalId}/connect` | `connectTerminal` | — |

### Sandbox（23）

| 方法 | 路径 | 操作 | 说明 |
| --- | --- | --- | --- |
| GET | `/api/v1/admin/sandbox-usage` | `getAdminSandboxUsage` | sessionSeconds counts only each session's overlap with [from, to); executions are those created in the window. |
| GET | `/api/v1/sandbox-profiles` | `listSandboxProfiles` | — |
| POST | `/api/v1/sandbox-profiles` | `createSandboxProfile` | — |
| DELETE | `/api/v1/sandbox-profiles/{name}` | `deleteSandboxProfile` | — |
| GET | `/api/v1/sandbox-profiles/{name}` | `getSandboxProfile` | — |
| PATCH | `/api/v1/sandbox-profiles/{name}` | `updateSandboxProfile` | — |
| GET | `/api/v1/sandbox-usage` | `getSandboxUsage` | sessionSeconds counts only each session's overlap with [from, to); executions are those created in the window. |
| GET | `/api/v1/sandboxes` | `listSandboxes` | — |
| POST | `/api/v1/sandboxes` | `createSandbox` | — |
| GET | `/api/v1/sandboxes/operations/{id}` | `getSandboxOperation` | — |
| DELETE | `/api/v1/sandboxes/{id}` | `deleteSandbox` | — |
| GET | `/api/v1/sandboxes/{id}` | `getSandbox` | — |
| GET | `/api/v1/sandboxes/{id}/artifacts` | `listSandboxArtifacts` | — |
| POST | `/api/v1/sandboxes/{id}/artifacts` | `publishSandboxArtifacts` | — |
| GET | `/api/v1/sandboxes/{id}/executions` | `listSandboxExecutions` | — |
| POST | `/api/v1/sandboxes/{id}/executions` | `executeSandbox` | — |
| GET | `/api/v1/sandboxes/{id}/executions/{executionId}` | `getSandboxExecution` | — |
| POST | `/api/v1/sandboxes/{id}/executions/{executionId}/cancel` | `cancelSandboxExecution` | — |
| GET | `/api/v1/sandboxes/{id}/executions/{executionId}/events` | `sandboxExecutionEvents` | — |
| GET | `/api/v1/sandboxes/{id}/files` | `getSandboxFiles` | — |
| PUT | `/api/v1/sandboxes/{id}/files` | `putSandboxFile` | — |
| POST | `/api/v1/sandboxes/{id}/renew` | `renewSandbox` | — |
| POST | `/api/v1/sandboxes/{id}/terminals` | `createSandboxTerminal` | — |

### Experiment（44）

| 方法 | 路径 | 操作 | 说明 |
| --- | --- | --- | --- |
| POST | `/api/v1/appeals/{id}/resolve` | `experimentResolveAppeal` | — |
| GET | `/api/v1/assignments/{id}` | `experimentGetAssignment` | — |
| POST | `/api/v1/assignments/{id}/reset` | `experimentResetAssignment` | — |
| GET | `/api/v1/courses` | `experimentListCourses` | — |
| POST | `/api/v1/courses` | `experimentCreateCourse` | — |
| GET | `/api/v1/courses/{id}` | `experimentGetCourse` | — |
| POST | `/api/v1/courses/{id}/archive` | `experimentArchiveCourse` | — |
| POST | `/api/v1/courses/{id}/copy` | `experimentCopyCourse` | — |
| POST | `/api/v1/courses/{id}/force-upgrade` | `experimentForceUpgrade` | — |
| GET | `/api/v1/courses/{id}/groups` | `experimentListGroups` | — |
| POST | `/api/v1/courses/{id}/groups` | `experimentCreateGroup` | — |
| GET | `/api/v1/courses/{id}/invite` | `experimentGetInvite` | — |
| POST | `/api/v1/courses/{id}/invite` | `experimentSetInvite` | — |
| GET | `/api/v1/courses/{id}/members` | `experimentListMembers` | — |
| POST | `/api/v1/courses/{id}/members` | `experimentSetMember` | — |
| POST | `/api/v1/courses/{id}/roster/import` | `experimentImportRoster` | — |
| GET | `/api/v1/courses/{id}/sections` | `experimentListSections` | — |
| POST | `/api/v1/courses/{id}/sections` | `experimentCreateSection` | — |
| GET | `/api/v1/evaluations` | `experimentListEvaluations` | — |
| POST | `/api/v1/evaluations` | `experimentEvaluate` | — |
| GET | `/api/v1/evaluations/{id}` | `experimentGetEvaluation` | — |
| POST | `/api/v1/evaluations/{id}/cancel` | `experimentCancelEvaluation` | — |
| POST | `/api/v1/evaluations/{id}/regrade` | `experimentRegrade` | — |
| GET | `/api/v1/experiments` | `experimentList` | — |
| POST | `/api/v1/experiments` | `experimentCreate` | — |
| GET | `/api/v1/experiments/operations/{id}` | `experimentGetOperation` | — |
| GET | `/api/v1/experiments/{id}` | `experimentGet` | — |
| GET | `/api/v1/experiments/{id}/assignments` | `experimentListAssignments` | — |
| POST | `/api/v1/experiments/{id}/assignments` | `experimentCreateAssignment` | — |
| GET | `/api/v1/experiments/{id}/extensions` | `experimentListExtensions` | — |
| POST | `/api/v1/experiments/{id}/extensions` | `experimentGrantExtension` | — |
| GET | `/api/v1/experiments/{id}/gradebook` | `experimentGradebook` | — |
| GET | `/api/v1/experiments/{id}/gradebook/export` | `experimentExportGradebook` | — |
| POST | `/api/v1/experiments/{id}/gradebook/{attemptId}` | `experimentAdjustGrade` | — |
| POST | `/api/v1/experiments/{id}/grades/release` | `experimentReleaseGrades` | — |
| POST | `/api/v1/experiments/{id}/preview` | `experimentPreview` | — |
| GET | `/api/v1/experiments/{id}/releases` | `experimentListReleases` | — |
| POST | `/api/v1/experiments/{id}/releases` | `experimentPublishRelease` | — |
| POST | `/api/v1/experiments/{id}/rubric-scores` | `experimentSetRubricScores` | — |
| GET | `/api/v1/experiments/{id}/submissions` | `experimentListSubmissions` | — |
| POST | `/api/v1/experiments/{id}/submissions` | `experimentSubmit` | — |
| GET | `/api/v1/submissions/{id}` | `experimentGetSubmission` | — |
| GET | `/api/v1/submissions/{id}/appeals` | `experimentListAppeals` | — |
| POST | `/api/v1/submissions/{id}/appeals` | `experimentAppeal` | — |

### Gateway（10）

| 方法 | 路径 | 操作 | 说明 |
| --- | --- | --- | --- |
| GET | `/api/v1/auth/csrf` | `getCsrfToken` | — |
| GET | `/api/v1/auth/session` | `getAuthSession` | — |
| GET | `/api/v1/me/tokens` | `listPersonalTokens` | — |
| POST | `/api/v1/me/tokens` | `createPersonalToken` | — |
| DELETE | `/api/v1/me/tokens/{tokenId}` | `revokePersonalToken` | — |
| POST | `/api/v1/me/tokens/{tokenId}/reveal` | `revealPersonalToken` | — |
| GET | `/auth/callback` | `completeBrowserLogin` | — |
| GET | `/auth/login` | `loginBrowserSession` | — |
| POST | `/auth/logout` | `logoutBrowserSession` | — |
| GET | `/auth/tokens/callback` | `completePersonalTokenGrant` | — |

### Workspace（29）

| 方法 | 路径 | 操作 | 说明 |
| --- | --- | --- | --- |
| DELETE | `/api/v1/pi-sessions/{id}` | `deletePiSession` | — |
| GET | `/api/v1/pi-sessions/{id}` | `getPiSession` | — |
| POST | `/api/v1/pi-sessions/{id}/resume` | `resumePiSession` | — |
| GET | `/api/v1/templates` | `listTemplates` | — |
| POST | `/api/v1/templates` | `createTemplate` | — |
| POST | `/api/v1/templates/{id}/versions` | `createTemplateVersion` | — |
| GET | `/api/v1/templates/{id}/versions/{version}` | `getTemplateVersion` | — |
| GET | `/api/v1/templates/{id}/versions/{version}/export` | `exportTemplateVersion` | — |
| GET | `/api/v1/workspaces` | `listWorkspaces` | — |
| POST | `/api/v1/workspaces` | `createWorkspace` | — |
| GET | `/api/v1/workspaces/operations/{id}` | `getWorkspaceOperation` | — |
| POST | `/api/v1/workspaces/operations/{id}/retry` | `retryWorkspaceOperation` | — |
| DELETE | `/api/v1/workspaces/{id}` | `deleteWorkspace` | — |
| GET | `/api/v1/workspaces/{id}` | `getWorkspace` | — |
| PATCH | `/api/v1/workspaces/{id}` | `updateWorkspace` | — |
| GET | `/api/v1/workspaces/{id}/pi-sessions` | `listWorkspacePiSessions` | — |
| POST | `/api/v1/workspaces/{id}/pi-sessions` | `createWorkspacePiSession` | — |
| POST | `/api/v1/workspaces/{id}/resources` | `addWorkspaceResource` | — |
| DELETE | `/api/v1/workspaces/{id}/resources/{resourceId}` | `deleteWorkspaceResource` | — |
| PATCH | `/api/v1/workspaces/{id}/resources/{resourceId}` | `updateWorkspaceResource` | — |
| POST | `/api/v1/workspaces/{id}/resources/{resourceId}/cancel` | `cancelWorkspaceTask` | — |
| GET | `/api/v1/workspaces/{id}/resources/{resourceId}/manifest` | `getWorkspaceResourceManifest` | — |
| PUT | `/api/v1/workspaces/{id}/resources/{resourceId}/manifest` | `putWorkspaceResourceManifest` | — |
| POST | `/api/v1/workspaces/{id}/resources/{resourceId}/start` | `startWorkspaceResource` | — |
| POST | `/api/v1/workspaces/{id}/resources/{resourceId}/stop` | `stopWorkspaceResource` | — |
| POST | `/api/v1/workspaces/{id}/start` | `startWorkspace` | — |
| POST | `/api/v1/workspaces/{id}/stop` | `stopWorkspace` | — |
| POST | `/api/v1/workspaces/{id}/upgrade` | `upgradeWorkspace` | — |
| POST | `/api/v1/workspaces/{id}/upgrade-preview` | `previewWorkspaceUpgrade` | — |

<!-- /generated:api -->
