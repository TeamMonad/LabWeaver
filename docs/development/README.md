# 开发与测试

架构与职责见[六领域服务边界](../architecture/service-boundaries.md)，契约来自 Rust，经 `cargo xtask contracts generate` 和 `pnpm --dir web contracts:generate` 输出唯一 `@labweaver/client-sdk`。不手改生成物，不启动旧六服务或本地 Kind 栈。业务运行和真实验证入口见[v3 集群工作流](../deployment/cluster-v3.md)。

```sh
cargo fmt --all -- --check
cargo check --workspace --locked
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-run
cargo xtask contracts check
pnpm --dir web contracts:check
pnpm --dir web typecheck
```

本机只编辑、生成、构建和编译测试；真实数据库、OIDC、Kubernetes、文件/执行/回收行为在 lw-dev/lw-test 的限时测试 Job 验证。生产仅同 digest 提升后的有限 canary。不能把测试编译、静态 schema、Pod Running 或 mock 回声作为业务验收。迁移与 readiness 见[数据库迁移](database-migrations.md)。
