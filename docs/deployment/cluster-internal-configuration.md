# 集群配置边界

LabWeaver 的基础设施 bootstrap 与业务 apply 分开，dev/test/prod 使用独立数据库、OIDC realm、S3 凭据和运行身份。配置提供实际 HTTPS 服务地址、CA/SAN、Secret 文件引用、Registry digest、集群凭据和存储能力；模型端点是原生 pi 的配置输入，不是平台内置网关。唯一版本真源为 `deploy/versions.lock.yml`，完整入口见[v3 集群工作流](cluster-v3.md)。

Resource worker 按 stage 与项目授权操作 Kubernetes/KubeVirt；普通运行资源不持集群管理凭据。网络可达不替代对象权限。GPU 模式必须对应真实资源名、驱动和硬件，不能以 JSON 目录或普通容器冒充设备可用性。任何维护/删除都必须识别具体对象 UID、存储归属和停止条件；普通 apply 不重建共享基础设施，不清库，不停止受保护宿主服务。
