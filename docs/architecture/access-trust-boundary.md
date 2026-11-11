# 访问与身份边界

Gateway 以 OIDC Authorization Code + PKCE 建立 HttpOnly/Secure host-only 浏览器会话，对 cookie mutation 校验 CSRF，公开代理先清除外部提供的 Caller header。跨服务用目标 audience 的 client-credentials JWT 以及原始已验证调用方 token，经 CA/SAN 校验的 TLS 传输；下游同时验证服务身份、调用方与当前对象范围。后台恢复只使用已受理 operation 的验证事实，不伪造用户身份。

项目角色为 owner/editor/viewer，加 platform_admin；课程角色只属于 Experiment。资源、执行、终端、文件和工件都从稳定 ID 反查归属，再执行权限判断；不可见对象返回404，已知项目但动作无权返回403。门户 Cookie 不设置 Domain，运行应用入口与门户隔离。运行资源删除或权限撤销必须阻止新连接并关闭现有连接。职责和部署边界见[服务边界](service-boundaries.md)与[v3 集群工作流](../deployment/cluster-v3.md)。
