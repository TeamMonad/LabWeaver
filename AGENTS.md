# LabWeaver 开发红线与协作约定
1. **服务域边界**：保留六服务域，公共实现放 `crates/*`，各 PG schema 严格单服务写入，顺序迁移不清库。
2. **安全与隔离**：生产路径严禁固定 principal 或跳过鉴权；内部走双 JWT + TLS；容器 `hostUsers:false` / 任务 gVisor / 特权 KubeVirt VM；密钥与未授权数据不进 Git/日志。
3. **业务与计费正确性**：费率不可覆盖、用量按代次幂等去重、余额/配额不足明确失败、LLM 不写确定性成绩；Agent 协作使用原生 pi 且无集群管理员权限。
4. **保护文件与集群**：不改动 `.env`/`.auth/`/`.private/`/`docs/reviews/`/`deploy/helm/labweaver/values.schema.json`；不降级 K8s/CNI 或停宿主基础设施。
5. **事实透明**：本机增量验证优先（`cargo check`/`cargo test`/`pnpm --dir web test`），只汇报实测结果与真实风险。
6. **快速导航**：检索前先读 `docs/AGENT-MAP.md`（模块边界、全栈改动清单与 OS 安全验证命令）。
