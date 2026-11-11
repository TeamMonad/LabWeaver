# 公共契约

Rust `crates/contracts` 是 DTO、领域 route catalog 和 OpenAPI 的唯一真源。公共 JSON 使用 camelCase、UUIDv7、UTC RFC3339、字符串 decimal/cursor；分页为 `{items,nextCursor}`，默认50、上限200。公共 mutation 使用 Idempotency-Key，方法、route template、路径参数和 JCS body 摘要与业务行/operation 同事务持久保存；同 scope 同键同摘要返回原始响应，不同摘要409。

长操作使用所属领域的 statusUrl，不建立全局 operation 聚合路径。不可见对象404、已知项目但动作无权403；错误为 ProblemDetails。Resource 的稳定身份、执行、文件、产物与终端由同一实现提供，Sandbox/Workspace/Experiment 只保存场景事实和绑定。当前路由与类型以生成的 `schemas/openapi/labweaver-public.v1.json` 和实际服务为准。

生成链为 `cargo xtask contracts generate` → `pnpm --dir web contracts:generate`，唯一 SDK 输出为 `packages/client-sdk/src/generated`，包名 `@labweaver/client-sdk`；禁止手改生成物或增加兼容重导出。检查为 `cargo xtask contracts check`、`pnpm --dir web contracts:check` 和 SDK build。身份与服务职责见[访问边界](../architecture/access-trust-boundary.md)及[服务边界](../architecture/service-boundaries.md)。
