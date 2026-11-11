# Ansible 与集群部署

业务入口为 `cargo xtask cluster {bootstrap,build,apply,test,smoke,promote}`，受保护输入、阶段隔离、TLS、节点维护条件及命令示例见 [v3 集群工作流](cluster-v3.md)。使用 `deploy/ansible/requirements.yml` 和 v3 inventory；bootstrap 调用 v3 playbooks，以及公共入口、Harbor、RuntimeClass 的现有具体实现。不要运行旧安装 site/wipe 或 Bundle 应用 playbook 恢复已清退业务。

首次业务清理是单独授权的维护动作；普通 apply 只运行顺序迁移并在成功后部署 digest，失败不清库、不降级数据。Node/CNI/CRI/GPU 更改必须遵守独立维护范围与停止条件，保留宿主模型和网络服务。dev/test suite 使用隔离身份和限时 Job，prod 只运行有限 smoke；源码与模板检查不构成真实集群验收。
