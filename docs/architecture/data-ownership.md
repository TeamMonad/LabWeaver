# 数据所有权

每环境一个业务数据库、六个领域 schema。`platform` 由 Supervisor 写项目、成员、调用方与操作投影；`resource` 由 Resource 写资源投影、执行、终端、物理工件目录、用量与 Credits；`sandbox`、`workspace`、`experiment` 分别由同名场景写自己的事实和 Resource 绑定；`access` 仅由 Gateway 写浏览器会话与连接交接。场景不复制 Resource 的物理元数据或原生 spec，Gateway 不保存第二套业务。

mutation 的业务行、operation、规范 JSON 摘要和原始幂等响应在同一短事务提交，然后才执行外部副作用。恢复使用持久待办、稳定 ID、UID/代次与真实回读，不在持有业务锁时等待跨服务 HTTP、Kubernetes 或进程退出。顺序迁移和 readiness 使用 `migrations/catalog.yaml` 与独立迁移/运行角色；正常部署不会清库。具体职责见[服务边界](service-boundaries.md)。
