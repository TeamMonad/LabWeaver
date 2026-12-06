# LabWeaver — 架构设计与开发指南

## 1. 六服务域架构与单一数据归属（ADR-0002 / 0004 / 0015 / 0019）
| 服务 | 职责 | PG Schema（唯一写入者） |
|---|---|---|
| `access-gateway` | 浏览器 OIDC Auth Code+PKCE BFF、Host-only Secure Cookie、CSRF、连接交接与 HTTP/WS/SSE 代理（令牌绝不放 URL） | `access` |
| `supervisor-service` | 项目/成员/组织/账号/PAT/外部调用方/公告/站点设置/协议同意/审计汇总，管理本环境 Keycloak client | `platform` |
| `resource-service` | K8s/KubeVirt 容器、VM、Task、网络、存储、GPU、执行、文件、终端、noVNC 控制台、S3 工件目录及 Credits 计费（API + 每集群 worker 同 crate） | `resource` |
| `sandbox-service` | Sandbox 会话、外部绑定、Profile 版本、TTL/代次重建（REST + MCP 共用应用层，底层复用 Resource） | `sandbox` |
| `workspace-service` | 多资源 Workspace 编排、模板版本与原生 pi 会话绑定（M10+） | `workspace` |
| `experiment-service` | 课程/小组、实验发布、冻结不可变提交归档、确定性评测尝试、成绩与申诉（LLM 不写确定性分） | `experiment` |

## 2. 关键技术决策（ADR 精华）
- **契约与 SDK 单一真源（ADR-0005）**：`crates/contracts` → OpenAPI JSON → `@labweaver/client-sdk`（`@hey-api/openapi-ts`）；生成物不入 Git，按需生成。
- **零信任与运行时隔离（ADR-0001 / 0006 / 0009 / 0012 / 0016 / 0020）**：内部调用采用 Keycloak client credentials（目标 `audience: labweaver-<svc>`）+ `X-Labweaver-Caller-Token` + 严格 CA/SAN TLS；普通容器 `hostUsers:false` 非特权运行，批量任务用 gVisor（`runsc`），内核/特权实验用 KubeVirt VM；控制台统一经 Gateway 交接（xterm / noVNC）；工件存不可变版本化 S3（`crates/artifact-store`）；队列准入与抢占由 Kueue 管理（ADR-0018）。
- **高性能控制面**：Worker 基于 PostgreSQL `LISTEN/NOTIFY`（`persistence::wake::PgWake`）事件唤醒 + 批量排空（低延迟且降空载查询）；`resource-service` 对 Supervisor 项目鉴权采用 3s 正向短 TTL 缓存；HTTP/DB 连接池启用 `tcp_nodelay` 与常驻连接。
- **顺序迁移与阶段提升**：PostgreSQL 升级走 `migrations/` 顺序迁移（`lw-migrate`），绝不清库；集群按 `dev → test → prod` 提升同一 release digest，支持 `site.registryMirrors` / `site.harborProxyCache`；当前里程碑：V0(M7) 已上线 prod，M8 平台基础收尾，M9–M12 依次推进。

## 3. 常用命令
```sh
cargo xtask contracts generate && pnpm --dir web contracts:generate && pnpm --dir packages/client-sdk build
cargo check --workspace --exclude sandbox-runtime --exclude task-io --tests --locked
VITE_API_PROXY_TARGET=https://<dev-portal> pnpm --dir web dev
cargo xtask cluster build --stage dev --services-only --skip-runtime --fast && cargo xtask cluster apply --stage dev --features sandbox
```
