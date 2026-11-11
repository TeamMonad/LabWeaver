# 公共契约（Sandbox V0）

Rust `crates/contracts` 是 DTO、领域 route catalog 和 OpenAPI 的唯一真源。JSON 使用 camelCase、UUIDv7、UTC RFC3339、字符串 decimal/cursor；分页为 `{items,nextCursor}`，默认50、上限200。Mutation 的方法、route template、路径参数和 JCS body 摘要与业务行/operation 同事务保存；同身份 scope 同键同摘要返回原始受理，不同摘要409。

长操作使用所属领域的 statusUrl，不建立全局 operation 聚合路径。不可见对象404、已知项目但动作无权403；错误为 ProblemDetails。Resource 是执行、文件、工件与终端的物理权威，Sandbox 保存会话和稳定 Resource ID 绑定。原 Caller token 不入库；后台仅凭服务 JWT 与已受理场景操作的 verified scope、billingProjectId、owner、exact intent 继续，不伪造用户。

## V0 运行与隔离

Resource 使用 `--mode api|worker` 与 `LABWEAVER_RESOURCE_CONFIG`。配置真源为 settings::Config。计算和 PVC 保留真实 UID，DELETE 受理不等于清理完成；worker 必须按已保存身份回读对象消失。执行由 lw-runtime 管理，API/worker/SSE 连接不拥有进程寿命。终端持久映射到原 tmux，重连不创建空 shell，只有真实输入更新活动。

生产 worker 默认在 `lw-{stage}` 使用 `resource-<clusterUuidSimple>` Lease，`workerServiceAccount` 默认为 resource-worker；可用 `workerLeaseName` 显式配置同 stage 领导 Lease。验证 worker 使用 test-runner、唯一 `test-resource-<runUuidSimple>` Lease，仍位于 lw-dev/lw-test；其 watch、原生操作和临时 staging 均限制到该例新建的项目/目录。固定项目 RoleBinding 只引用 lw-resource-project ClusterRole 与配置的本 stage SA，不扩大权限。

文件 PUT 为原始流，If-Match 为 SHA256，失败不覆盖旧文件。工件先冻结、流式上传、回读 hash，最后整批发布；缺文件不伪造目录项。下载重新授权后302到五分钟 GET presign。S3 的可选 `presignEndpoint` 只决定浏览器 GET 签名主机；server-side I/O 与 task-pod GET/PUT 签名仍使用内部 endpoint，不通过字符串替换主机伪造签名。

执行事件是 serde `type` 内部 tag 的 union；生成器将 JSON Schema const 下调为等价单值 enum，避免丢失各分支字面量。文件 content 和工件下载声明 application/octet-stream 的 string/binary；文件 list/text 保留各自 JSON schema。SDK 仍由单一生成链产生，不能手改。

NFS diskGiB 表示 PVC 申请容量，不是会话硬配额。private 卷只能挂到所属 Workspace 的 `/var/lib/labweaver`，不能挂到 viewer 可读的 `/workspace` 或子目录；此规则不能由普通表单绕过。

## 范围和验证

当前交付 V0。已合并的 Credits、VM/images/Task、网络/GPU/多集群扩展代码可以保留为未暴露库，但 V0 不注册这些新路由、不接计费准入/计量，也不开放 /mcp/resources、/mcp/workspaces 或 Workspace pi 控制。未启用的 kind 必须明确拒绝，不能返回半成功能力。

真实行为测试只在集群，以 lw_test_template 克隆每例独立数据库，使用真实 OIDC、Kubernetes 与 S3；本机只编译 no-run。资源平台 fixture 的 Supervisor 使用真实 directory 客户端与临时随机加密 keyring，需与 Supervisor suite 相同的 LABWEAVER_TEST_DIRECTORY_CLIENT_ID、LABWEAVER_TEST_DIRECTORY_SECRET_FILE、LABWEAVER_TEST_KEYCLOAK_ADMIN_BASE。旧 Resource 资金准入、租约、NATS、SQL 测试及 helpers 已清退。

生成链为 `cargo xtask contracts generate` → `pnpm --dir web contracts:generate`，唯一 SDK 输出为 `packages/client-sdk/src/generated`，包名 `@labweaver/client-sdk`。检查使用 contracts check、SDK check 和 Rust 编译；本机编译通过不代表集群行为已验收。
