# LabWeaver

LabWeaver 是通用资源与 Sandbox 平台，服务教学、科研、环境配置和资源管理。六个服务域（Resource、Sandbox、Supervisor、Workspace、Experiment、Access Gateway）共同提供容器和虚拟机资源、Sandbox、Workspace、原生 pi 协作、教学评测与 Credits。

现行方向见 [ADR 0019](docs/adr/0019-general-resource-and-sandbox-platform.md)，实施步骤见 [v3 重构执行计划](docs/plans/labweaver-v3-plan.md)。目标能力不等于已经通过实机验证；实际变更和测试结果写在本地提交说明与完成报告中。

## 开发

使用仓库固定的 Rust 工具链与前端 package scripts。优先运行受影响范围：

```sh
cargo check -p control-service --locked
cargo test -p contracts --locked
pnpm --dir web typecheck
pnpm --dir web test
```

启动真实业务服务需要显式配置数据库、OIDC、消息与对象存储；模型和集群执行可以在外部边界替换。缺少配置必须明确失败，不启动模拟业务产品。

一次性 Kind 开发环境的准备、启动和清理见[本地六服务开发环境](docs/development/local-stack.md)。

## 文档

- [用户操作说明](docs/usage.md)
- [v3 重构执行计划](docs/plans/labweaver-v3-plan.md)
- [开发约定](AGENTS.md)
- [服务边界](docs/architecture/service-boundaries.md)
- [数据所有权](docs/architecture/data-ownership.md)
- [资源占用与费用](docs/architecture/resource-accounting.md)
- [批准的实验包与执行](docs/architecture/approved-execution.md)
- [访问边界](docs/architecture/access-trust-boundary.md)
- [v3 架构决定](docs/adr/0015-v3-project-work-resource-platform.md)
- [开发与测试](docs/development/README.md)

应用部署与基础组件安装分开。真实 KubeVirt、GPU 和共享集群验证需要对应环境；普通本地测试不能替代实机验证。不得将凭据或用户提交内容放入仓库。
