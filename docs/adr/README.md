# 架构决定

现行产品与架构方向见 [ADR 0019](0019-general-resource-and-sandbox-platform.md)，运行时、存储与隔离见 [ADR 0020](0020-runtime-storage-isolation.md)，实施步骤见 [平台交付计划](../plans/labweaver-platform-delivery-plan.md) 与 [v3 重构执行计划](../plans/labweaver-v3-plan.md)。ADR 0015–0018 和更早的 ADR 只解释旧实现，不能覆盖 ADR 0019。

仍适用的领域行为包括生命周期代次与回收、防重、冻结提交、统一控制台能力与确定性评测。

新增 ADR 只记录真实跨域或高风险选择及其代价；任务进度和测试结果写在提交说明与完成报告中，不维护第二套状态库。
