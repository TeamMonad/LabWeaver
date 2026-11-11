# v3 持久化与可用性边界

当前安装入口和真实执行门槛见 [v3 集群工作流](cluster-v3.md)。旧 Bundle 驱动的
Rook/Ceph、三节点 JetStream 和 platform-foundation 部署入口不属于 v3，不应再执行。

- dev/test 业务 API 各1副本，prod API/Gateway/Web 各2副本并跨两个 worker 调度。
- Resource worker 在生产2副本，通过 namespaced Kubernetes Lease 选主；Lease 是协调事实，
  不能以副本数代替后台幂等/持久恢复正确性。
- 生产 PostgreSQL 用唯一版本锁内的 CloudNativePG，2实例位于 `.97/.158` 的独立
  local-path PVC，开发/测试1实例。主备切换需要真实恢复 suite 验收，不以 Pod Running 宣称通过。
- MinIO 和共享工程目录继续使用 `.158` 的 NFS；明确存在 NFS 存储单点，不引入 Ceph。
  PVC 的容量是申请值，非每会话 NFS 硬上限；一个获授权写入者可以耗尽共享池。
- 单控制面、同站点和现有硬件故障域不因应用多副本而消失。监控从共享
  kube-prometheus-stack 93.1.1 读取真实数据，缺样本显示 unavailable，不造零。

完整备份、连续 WAL、独立备份 S3、7天保留和只向 lw-test 恢复的演练属于计划步骤15。
本工作包只交付步骤3的部署代码，没有执行备份/切主/恢复，不能报告实际 RPO/RTO 或
站点灾备通过。升级始终前向迁移；没有授权可据此清库、格式化磁盘或覆盖生产恢复。
