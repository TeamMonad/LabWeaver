# 服务边界

LabWeaver 保留六个独立构建与部署的服务域，公共契约来自 Rust，客户端只消费 `@labweaver/client-sdk`。浏览器入口经 Gateway；内部请求使用目标服务 audience 的短期服务 JWT，并携带经过验证的原始 Caller token，经验证 CA/SAN 的 TLS 传输。普通读取不经过消息队列。长期动作在所属领域持久受理，以稳定 operation ID 查询和恢复，不建立跨领域的全局操作真源。

## Resource

`resource-service` 是 Kubernetes/KubeVirt 资源、执行、文件、终端和工件物理目录的唯一权威。API 与每集群 worker 是同一 crate 的不同进程角色；worker 观察原生对象及 UID/代次，更新查询投影，真实回读删除结果。Resource 同时拥有真实用量、不可变费率、Credits 账户及账目；场景不能绕过其 owner/profile 限制。

## Sandbox

`sandbox-service` 保存会话、外部绑定、规格版本、TTL、操作与 Resource ID 关联。REST 与 MCP 共用同一应用和持久操作。执行、文件、终端、工件复用 Resource；重新创建是显式的新会话代次，读取不会偷偷恢复已删除的工作目录。

## Supervisor

`supervisor-service` 拥有项目、成员、外部调用方、技术项目映射、设置和操作汇总投影。它管理本环境 Keycloak client 并校验项目归属，不复制资源 spec、执行结果或账目。管理员表单通过对应业务域执行动作。

## Workspace

`workspace-service` 拥有多资源组合、模板版本、依赖进度、升级预览和原生 pi 会话关联。它通过稳定 Resource ID 编排同项目同集群资源，真实执行由 Resource 负责。项目共享卷与单个 Workspace 的专属资源按显式删除策略区分。

## Experiment

`experiment-service` 拥有课程、课程成员及小组、实验发布、assignment、冻结提交、评测尝试、成绩调整和申诉。评测输入是不可变归档；一次尝试对应一次真实任务，基础设施失败不伪造零分。教师/助教/学生只是课程角色，不是全站角色切换。

## Access Gateway

`access-gateway` 拥有浏览器 OIDC Authorization Code + PKCE、host-only Secure Cookie、CSRF、连接交接及 HTTP/WebSocket/流式代理。只在 `access` schema 保存身份会话和交接事实；对象权限与业务状态始终由所属领域校验。运行入口与门户注册域隔离，令牌不放 URL。

部署与验证门槛见 [v3 集群工作流](../deployment/cluster-v3.md)。本文描述代码职责，不代表全部硬件与生产旅程已经验收。
