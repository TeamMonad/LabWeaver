# 数据库迁移

每个 stage 使用独立 PostgreSQL 业务数据库。当前 catalog 依次只接受 `platform/resource/sandbox/workspace/experiment/access`；Supervisor、Resource、Sandbox、Workspace、Experiment、Gateway 分别拥有对应 schema 的写权限。`platform_meta` 仅保存迁移 Job 的执行历史，不是场景业务真源。

迁移真源为 `migrations/catalog.yaml`：bootstrap 和所有顺序 SQL 都必须登记实际字节的 SHA-256。缺 hash、内容漂移、编号断层或未登记 SQL 均拒绝。`migrations/legacy` 是未部署旧服务的临时源码归档，不属于新 catalog、不被新 bootstrap/readiness/部署使用；旧服务最后调用者切换后连同旧 Domain 变体一起删除，不得再次部署旧业务。

## Bootstrap 与 apply

构建入口：`cargo build -p persistence --bin lw-migrate`。运行时 API 不执行 DDL，不自动 drop/reset，不改写已应用迁移，不在迁移失败时切换应用。

1. 首次 foundation 使用上游 PostgreSQL 工具执行 `migrations/bootstrap/0001_roles_and_schemas.sql`，或用授权 provisioner 运行 `lw-migrate bootstrap`。SQL 无密码/变量，可重入；角色属性或 schema owner 不符时失败而不是隐式接管。仅首次 provisioner 具备建角色/指定 owner 的权限。
2. provisioner 在受保护步骤分别注入新密码。`lw_<schema>_owner` 为 NOLOGIN；`lw_<schema>_migration` 只能 SET ROLE 到本域 owner；`lw_<schema>_runtime` 仅本域 DML，不能 DDL、改 migration history 或获得其他 owner。不要给测试 Job 角色管理能力。
3. 迁移 Job 执行 `lw-migrate apply`。每域使用独立 migration 登录连接，校验 `current_user` 和 `search_path`，按 catalog 事务应用、记录 checksum。服务 readiness 只比较自己的已应用历史，不修复错误。

两个命令均要求 `LABWEAVER_MIGRATIONS_ROOT=/workspace/migrations`。bootstrap 另外要求 `LABWEAVER_PROVISIONER_DATABASE_URL`。apply 要求：

- `LABWEAVER_COORDINATOR_DATABASE_URL`（`lw_release_coordinator` 登录）；
- `LABWEAVER_{PLATFORM,RESOURCE,SANDBOX,WORKSPACE,EXPERIMENT,ACCESS}_MIGRATION_DATABASE_URL`，各自对应域登录；
- `LABWEAVER_CLUSTER_UID`、`LABWEAVER_RELEASE_ID`、`LABWEAVER_GIT_COMMIT`、`LABWEAVER_BUILD_DIGEST`、`LABWEAVER_JOB_ID`、`LABWEAVER_ATTEMPT_ID`，最后一个每次尝试唯一。

连接 URL 从 Secret 注入，不放命令参数、Git 或报告。stdout 只输出安全的迁移报告；失败退出非零。失败后查明实际事务与 history，只允许审核后的前滚修复；应用回退不等于数据库回退。

## 事务防重与操作

`persistence::mutation` 使用 `(scope,operation,key)` 唯一键。普通 scope 为 `(issuer,clientId,sub)`；授权代调用为 `(issuer,consumerId,tenantId,subjectId)`。摘要覆盖 HTTP 方法、路由模板、参数与 JCS body，文件额外包含流式字节 SHA-256。短事务内同业务行、operation 和原 HTTP status/body 一起提交。唯一键冲突只等待这段事务，不等待 Keycloak/Kubernetes；同摘要回放原响应（包括运行中的原 202），异摘要 409。

五个业务 schema 各有 operations 与 mutation_receipts；access 只保存身份/连接事实。数据库 deferred constraint 拒绝没有响应/operation 的提交。活跃对象 receipt 不能删除；物理删除后至少保留七天。当前没有提前清理 receipt 的后台任务。operation 带 actor issuer、actor、client、object、action、status 和同步标志，长期任务不得持业务锁进行跨服务 HTTP。

## 真实测试数据库

行为测试仅在 dev/test 集群运行；本机只编译 `cargo test --no-run`。测试读取 `LABWEAVER_TEST_DATABASE_URL`（本 stage CREATEDB 登录）和 `LABWEAVER_TEST_DATABASE_TEMPLATE=lw_test_template`，每个测试自行创建并删除 `lw_case_<uuid>`，不使用 Docker/testcontainers，也不克隆业务库。

foundation 先创建**无业务数据**的测试模板，以 canonical migration owners 应用同一 catalog；仅在模板内给测试账号所需 schema/表/序列/function 权限，保留真实 owner 元数据，不授予业务角色成员关系或 stage 业务库权限。模板设为允许克隆、禁止普通连接。新用例验证 scope 隔离、并发 receipt 回放/冲突、无响应事务拒绝、保留期、owner ACL、readiness 与 checksum 漂移。Supervisor 测试另消费 runner 注入的真实短期 OIDC token/CA 文件，不伪造 principal。

## SQLx 版本固定

仓库暂时将 SQLx 全部子 crate 固定到上游提交 `f1e94ec34dd5f11ad6488a3a8ac7988439a3f757`。该提交包含 PostgreSQL 取消 `BEGIN` 时的事务回滚修复（上游 #4394）；当前 crates.io 的 0.9.x 发布版尚未包含此修复。Cargo workspace 使用同一个 git revision，避免 `sqlx`、`sqlx-core` 和各数据库 driver 版本分裂。

上游发布确实包含 #4394 的正式 SQLx 0.9.x 版本，并且该版本通过 `cancelled_begin_postgres` 真实 PostgreSQL 回归后，维护者才可以将根 `Cargo.toml` 的 git 依赖切回对应的 crates.io `version`，重新生成 `Cargo.lock`；不得仅因版本号发布就切回。

在上游 #4445 修复发布前，生产代码禁止在已有 `Transaction` 上再次调用 `begin()` 或 `begin_with()` 创建嵌套事务。SQLx 0.9 的 PostgreSQL driver 虽已包含 #4394，但嵌套 begin 取消仍可能回滚外层事务。根目录 `clippy.toml` 通过 `disallowed_methods` 拦截 `sqlx::Acquire::begin`、`sqlx::Connection::begin` 和 `sqlx::Connection::begin_with`；`sqlx::Pool::begin_with` 是从 Pool 获取新连接并开启事务的固有入口，不属于嵌套事务。新获取的 PoolConnection/PgConnection 开始事务的审计例外必须用 `#[expect(clippy::disallowed_methods, reason = "fresh connection, not nested")]` 标注。上游修复 #4445 并完成回归验证后，才可以解除这些限制。

git 依赖扩大了供应链风险：构建必须固定完整 commit，不得改用可变分支或 tag；更新前必须复核上游 commit、依赖源码、许可证和 Cargo.lock 的 source/revision，并重新运行取消 BEGIN 的真实 PostgreSQL 回归及 workspace 门禁。维护者应在 PR 中记录复核结果。

离线或镜像站构建必须在进入 `--network=none` 的编译步骤前完成 SQLx git revision 的 `cargo fetch --locked`，并将同一 Cargo git 缓存挂载到编译步骤；构建环境还必须能访问 `github.com` 获取该仓库，或由维护者预先准备并复核完整缓存/ vendored 源码。只挂载 registry 缓存不足以构建 git 依赖。

