# Contributing

按 [AGENTS.md](AGENTS.md)、[ADR 0019](docs/adr/0019-general-resource-and-sandbox-platform.md) 和 [v3 执行计划](docs/plans/labweaver-v3-plan.md) 开发。在指定独立工作树中实现明确工作包，说明归属、依赖、失败语义与验收条件；保留用户改动，不写其他工作树，不 fetch/push 或改写分支。提交以本地 Git 为真源，不要求 Issue/PR/Actions。

公共契约从 Rust 生成唯一 SDK，迁移须登记 catalog 与 SHA-256。不要保留旧服务、兼容路由、重导出别名或无消费者抽象。检查命令与真实集群验证位置见[开发与测试](docs/development/README.md)；本机编译不能替代权限、执行、恢复与回收的实际旅程。报告真实命令、结果、commit SHA 与未验证风险，不伪造成功或输出秘密。
