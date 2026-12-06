# LabWeaver Web Frontend

基于 Vue 3 + TypeScript + Vite 的 LabWeaver 门户前端。

## 技术栈

- Vue 3（Composition API）
- TypeScript
- Vite
- Pinia（状态管理）
- Vue Router
- Vitest（单元测试）
- ESLint（代码检查）

## 快速开始

```sh
cd web
pnpm install
pnpm dev
```

开发服务器默认运行在 http://localhost:5173。

## 常用命令

| 命令 | 说明 |
|---|---|
| `pnpm dev` | 启动开发服务器 |
| `pnpm build` | 生产构建 |
| `pnpm preview` | 预览生产构建 |
| `pnpm lint` | ESLint 检查 |
| `pnpm test` | 运行单元测试 |
| `pnpm typecheck` | TypeScript 类型检查 |
| `pnpm contracts:generate` | 从 OpenAPI 生成 `packages/client-sdk/src/generated` |

## 环境变量

复制 `.env.example` 为 `.env.development` 或 `.env.production`，并根据实际部署填写：

- `VITE_API_BASE_URL`：后端 API 基础路径
- `VITE_OIDC_AUTHORITY`：Keycloak / OIDC Provider 地址
- `VITE_OIDC_CLIENT_ID`：OIDC Client ID
- `VITE_OIDC_REDIRECT_URI`：登录回调地址

## 目录结构

```
web/
├── src/
│   ├── api/           # API 客户端封装
│   ├── components/    # Vue 组件
│   ├── composables/   # 组合式函数
│   ├── config/        # 运行时配置
│   ├── router/        # 路由配置
│   ├── stores/        # Pinia 状态
│   └── views/         # 页面视图
├── tests/             # 单元测试
├── scripts/           # 工具脚本
```

## 场景导航与运行时配置

导航按场景组织：Sandbox、Workspace、Experiment、Supervisor。部署在 `index.html` 同目录提供 `/runtime-config.json`，内容为 `{"features":"sandbox"}` 或 `{"features":"full"}`，取值与 `cargo xtask cluster apply --features` 一致。`sandbox` 部署只显示 Sandbox 与 Supervisor；Supervisor 仅对 `platform_admin` 显示。该文件缺失或无效时不显示任何场景入口。场景只有在对应页面实现后才出现导航项和路由，不存在空页面。

页面按场景列在 `src/utils/navigation.ts`（Sandbox、资源、Supervisor、个人设置），路由由 `src/router/index.ts` 绑定。Workspace 与 Experiment 尚无页面，因此即使部署为 `full` 也不显示。

用户手册在 `docs/usage/{student,teacher,research,admin}.md`，构建时由 `vite-plugin-manual.ts` 用锁定版本的 `markdown-it` 渲染为 `virtual:labweaver-manual`，门户路由 `/help/:chapter`。标题末尾的 `{#anchor}` 是固定锚点；`src/types/async.ts` 的 `DIAGNOSTIC_HELP` 把诊断码链接到这些锚点，测试保证锚点存在。

项目角色（owner/editor/viewer）由服务端在每次请求时检查；教师、助教、学生只属于 Experiment，门户不提供全站角色切换。

API 类型与调用全部来自 `@labweaver/client-sdk`（`file:../packages/client-sdk`，安装前先 `pnpm --dir packages/client-sdk build`），不在 `web/` 内保留第二份 SDK。

## 开发代理

开发环境下，`/api` 和 `/auth` 请求会通过 Vite proxy 转发到 `http://localhost:8080`。可通过环境变量 `VITE_API_PROXY_TARGET` 覆盖目标地址。
