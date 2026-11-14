# ADR 0020：运行时、存储与隔离分层

状态：维护者批准的现行方向，细化 [ADR 0019](0019-general-resource-and-sandbox-platform.md) 的运行时部分。实施步骤见 [平台交付计划](../plans/labweaver-platform-delivery-plan.md)。

## 决定

### 三种运行时

| 场景 | RuntimeClass | 隔离 |
| --- | --- | --- |
| 普通用户容器（Sandbox 会话、Workspace 容器、课程容器） | `labweaver-user`（runc） | Pod 用户命名空间（`hostUsers:false`），非特权；sudo 与 rootless Docker 为 profile 选项，rootless 模式使用 Localhost seccomp `labweaver/user-nested.json` 与 AppArmor `labweaver-user-nested` |
| 特权 Docker | `labweaver-privileged`（runc，`privileged_without_host_devices`） | 设计为 Pod 用户命名空间内的特权容器，只授予 `privilegedContainers=true` 的项目、不与 GPU 同用。**当前不可用**（2026-11-13 dev 实测 S3）：`privileged:true` 容器不获得 cgroup namespace（containerd 2.4 CRI），runc 因而不把 cgroup 委派给用户命名空间 root，嵌套 `docker run` 报 `mkdir /sys/fs/cgroup/docker: permission denied`。按计划预案，`dockerMode=privileged` 返回 409 `capability_unavailable`，需要特权的工作负载改用 VM |
| 队列任务、镜像导入、评测 | `labweaver-task`（gVisor runsc） | gVisor 用户态内核；GPU 节点开启 nvproxy |
| 需要内核或宿主特权的实验 | KubeVirt VM | 完整 guest 内核；GPU 通过 vfio 直通 |

不提供宿主命名空间的特权容器。项目 Namespace 默认 PSA `baseline`；只有授权项目的 Namespace 为 `privileged`，由 stage VAP `lw-<stage>-project-pods` 约束 `hostUsers`、host 命名空间、hostPath、hostPort、RuntimeClass 和 Localhost 安全配置。配额或能力不足时明确失败，不降规格、不换运行时。

Pod 用户命名空间只映射 65536 个 gid，`net.ipv4.ping_group_range` 上界必须在映射内（渲染为 `0 65535`）；`0 2147483647` 会让 runc 以 `invalid argument` 拒绝整个 Pod sandbox（dev 实测）。

rootless Docker 的 `newuidmap`/`newgidmap` 在 Pod 用户命名空间内必须用文件 capability（`cap_setuid`/`cap_setgid=ep`）：setuid-root 版本写 `uid_map` 返回 `EPERM`，相同二进制带文件 capability 则成功（dev 实测 S2）。镜像能力 `docker=ok` 据此判定；rootlesskit 还需要镜像内有 `ip`（iproute2）。

嵌套容器还需要两处放宽，均只作用于 `user-nested` 配置（dev 实测 S2 通过：`hello-world`、compose 内 HTTP 200）：
- seccomp `labweaver/user-nested.json` 无条件允许 `sethostname, setdomainname, fsopen, fsconfig, fsmount, fspick, move_mount, open_tree, mount_setattr, umount`（moby 默认只在 `CAP_SYS_ADMIN` 下放行，Pod 没有该能力）；
- AppArmor `labweaver-user-nested` 允许写 `/proc/sys/net/**`（rootless dockerd 在自己创建的 netns 中设置转发、IPv6）和 `/sys/net/**`（runc 经脱离挂载的 procfs 设置 `ip_unprivileged_port_start`，在 `attach_disconnected` 下按 `/sys/net/…` 判定）。网络 sysctl 按 netns 隔离，内核仍要求目标 netns 所属用户命名空间中的 `CAP_NET_ADMIN`：同一 Pod 内写自身 netns 的 `ip_forward` 被拒绝（实测）。

GPU 队列任务当前不可用（dev 实测 S5）：`labweaver-task`（gVisor `release-20260914.0`，nvproxy，驱动 580.178.04）中 P40 运行 `cuda-check` 报 `cudaMalloc … invalid argument`，同一镜像在 runc（`labweaver-user`，S4）输出 `4 6`。按计划预案，GPU 任务返回 409 `capability_unavailable`，不改用 runc；GPU 只能经容器或 VM 直通使用。

镜像构建任务（dev 实测 S7）：rootful buildkitd 在 gVisor 中不可用（`--oci-worker-no-process-sandbox` 要求 rootless；不加该参数则 bind mount 返回 `EPERM`），计划预案的 `labweaver-user` + rootless BuildKit 也因 `newuidmap` 写 `uid_map` 返回 `EPERM` 失败。可行路径：已锁定的 `buildkit_rootless` 镜像在 `labweaver-task`（gVisor）中以 uid 1000、仅 `SETUID/SETGID` 能力、RuntimeDefault seccomp 和 `--oci-worker-no-process-sandbox` 运行（产出 digest 并通过 baseline PSA 与 `project-pods` VAP）。构建步骤与 buildkitd 共享同一 gVisor 沙箱，不使用 Unconfined。

### 存储

- 容器工作区与 `backing: local` 卷使用 OpenEBS Rawfile（StorageClass `lw-rawfile`，RWO，节点本地，精简置备，ext4）。Rawfile 支持 Pod 用户命名空间的 idmap 挂载。挂载同一 local 卷的容器和 VM 调度到 PV 所在节点。
- NFS（StorageClass `lw-nfs-data`，`.158` 数据盘）只用于 VM 系统盘、镜像和 `backing: network` 卷。Pod 用户命名空间不能挂载 NFS（`EINVAL`），因此容器挂载 network 卷返回 422 `volume_requires_vm`。
- 现有 `nfs-rwx` 卷不迁移；集群不部署 VolumeSnapshot。

### 节点分组与 GPU 模式

节点分组标签 `labweaver.io/node-group` 与 device plugin 配置标签 `nvidia.com/device-plugin.config` 只由一个 node-admin stage 的 resource-worker 修改（ClusterRoleBinding 只为该 stage 创建，VAP `lw-node-admin-labels` 限定可改的标签和值）。开发期为 `dev`，V0 上线时移交 `prod`。V100 固定为 VM 直通，不提供驱动重绑。

## 代价与残余风险

- runc 容器与宿主共享内核；用户命名空间降低但不消除内核漏洞的影响。需要更强隔离的不可信批任务走 gVisor，需要内核的实验走 VM。
- NFS 导出 `/srv/nfs/k8s` 为 `no_root_squash` 并对整个 `49.52.27.0/24` 开放：任一 worker 的 root 可读写全部 `nfs-rwx` PVC。新的 `/var/lib/labweaver/data/nfs` 导出只允许三个节点地址，但同样 `no_root_squash`。
- `.158` 是 NFS 单点：其宕机时 VM 系统盘和镜像不可用。
- Rawfile 卷节点本地：节点故障时卷上数据在节点恢复前不可访问，节点盘损坏则依赖备份。精简置备的写满风险靠容量告警处理。
- 时间片 GPU 没有显存隔离，页面明示。
