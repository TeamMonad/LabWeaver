# 资源用量与 Credits

Resource 是资源身份、原生对象观察、用量和账目的唯一写入者。每个资源保存稳定 resource ID、cluster ID、原生 UID/代次、所属 project 与创建时的 billingProjectId 快照；场景只关联该身份。监控展示真实 CPU/内存，账务依据可证明的实际分配时长与存储保留时长，失联/缺口保持 unknown，不伪造零或通过浏览器轮询计量。

金额使用六位小数字符串和精确 decimal；grant/transfer/adjust/reverse 保留理由、幂等操作和追加账目，不改写旧记录。新建/重启的余额与费率门槛不能由客户端换付款人绕过，已经运行的资源可以形成欠额，删除、停止和授权下载不被欠额阻断。完整费率开启门槛和实现范围以 Resource 当前 API 为准；V0 billingEnabled=false 只表示不扣费，不表示无真实用量。NFS PVC 数值是申请容量而不是硬上限。见[v3 集群工作流](../deployment/cluster-v3.md)。
