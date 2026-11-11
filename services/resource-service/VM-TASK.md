# Kueue and Resource VM/Task library

The Resource libraries in `src/kubevirt.rs`, `src/images.rs` and `src/task.rs` render and operate real Kubernetes objects; HTTP/SQL/worker integration is a separate Resource API package. They do not declare capabilities available merely because a renderer exists. `local://vm-task-integration.md` describes that hand-off.

## Installation inputs

Run `deploy/ansible/playbooks/v3-kueue.yml` explicitly from the approved bootstrap workflow with `stage=dev|test|prod`, a protected `KUBECONFIG`, `kueue_cpu_quota`, `kueue_memory_quota`, and `kueue_node_labels` selecting verified batch workers. Optional `kueue_gpu_flavors` entries have `name`, exact `resource_name`, `node_labels`, and `quota`; do not seed unavailable MIG/vGPU modes. The playbook downloads the upstream manifest, verifies its locked SHA256, replaces the controller image with the locked digest before apply, waits for the controller, then applies only `lw-{stage}-*` ResourceFlavors/ClusterQueue. It does not run Kind, replace a CNI or mutate node GPU configuration. Kueue's manager is shared across stages.

`network::project_local_queue(stage, projectId)` renders one `tasks` LocalQueue in the project namespace pointing to `lw-{stage}-tasks`. Provision it together with namespace quota, limits and isolation, before creating suspended Jobs. Task classes `batch`, `build` and `evaluation` share the project's LocalQueue. Resource creates Job `suspend:true`; Kueue owns later admission/suspend transitions. Workload admission and pending reasons are observed, not synthesized. CPU/memory quota includes the transfer sidecar and init requirements. Project fairness uses native BestEffortFIFO, not a platform scheduler.

## Task transfer image

Build `runtime-images/task-io/Containerfile` from the repository root and register its actual digest as the trusted `task_io_image`. The static musl `lw-task-io` supports:

- `download <manifest> <root>`: stream bounded immutable inputs, SHA256 and exact-size check, atomic rename under a capability-scoped directory.
- `upload <manifest> <root> <timeout>`: wait for the trusted completion marker, stream PUT outputs, report exact paths/sizes/hashes in stdout and `/dev/termination-log` (no signed URLs).
- `install <path>`: copy the static binary into the ordinary Task command volume.
- `prepare-private <paths...>`: root-only grader directories, mode 0700.
- `run <result-root> -- <argv...>`: ordinary UID1000 Task supervision and completion marker. Evaluation instead uses `lw-runtime grade -- <trusted argv...>` supplied by the grader image.
- `verify-disk <disk> <raw|qcow2>` and `convert <source> <format> <target>`: inspect with qemu-img, reject backing/external data files, verify qcow2, convert to standalone raw, stream SHA256, report actual disk identity.

Transfer configuration lives in a short-lived Secret mounted only by the relevant init/collector container. Download arrays contain `{path,url,size,sha256}`; upload arrays contain `{path,url,maxBytes}`. URLs must be Resource-issued GET/PUT capabilities for exact immutable inputs or attempt-only staging outputs. No service tokens or storage account credentials enter ordinary/evaluation pods. HTTPS trust must be configured normally; local HTTP is supported for object-store/test endpoints only, never by disabling certificate checks. Source clients/registry clients must use explicit timeouts and disable cross-origin redirects. Resource must refresh expired capabilities while a Job is still suspended, without altering input identities. Keep secrets out of API nativeConfig/logs.

For private object-store TLS, supply trusted `TaskBindings.ca_bundle_config_map` with key `ca.crt`. Only transfer helpers mount it; `LW_TASK_CA_FILE` adds these roots without disabling hostname or chain validation. Rootless build profiles separately allow only SETUID/SETGID mapping helpers, explicit seccomp/AppArmor exceptions and project Harbor robot configuration; these permissions are not granted to ordinary/evaluation Tasks.

Input init mounts only its own Secret and target volume. Hidden materials mount only in the trusted grader at `/grader/private`; the uploader sees only read-only `/grader/results`. The trusted grader writes `.lw-grader-complete.json` after descendant cleanup, and only exitCode 0 permits publication. Missing/invalid result is protocol failure, not zero credit. Resource verifies uploaded sizes/hashes against collector receipts, validates the JSON protocol, promotes staging through its artifact authority and only then annotates the Job with `labweaver.io/result-artifact-id`.

## VM/image lifecycle and recovery

Resolve templates, shared volumes, networks and GPU capabilities under project/cluster authorization before creating `VmBindings`; those bindings are not public request fields. VM creation emits a standalone CDI clone DataVolume followed by a Halted VM. Guest cloud-init has a unique instance-id, fresh SSH host keys and reset machine-id. Shared `/workspace` uses only the authorized PVC via `project-work` virtiofs; no NFS server address is given to a guest. Reject guests without virtiofs support. Start uses `RerunOnFailure`, stop uses `Halted`; never edit virt-launcher pods.

VM export requires an explicit stop confirmation, matching VM UID/revision, observed `runStrategy:Halted` and absent VMI. Resource must serialize the export with VM start/manifest changes until its disk reader Job terminates. Export converts a read-only system claim to a new scratch claim, verifies its terminal disk receipt, then CDI-clones that scratch claim to a distinct template DataVolume. Publish a DataSource only after CDI Succeeded and an actual disk verification receipt. No snapshots or online disk clones are substituted. Retain original VM disks; delete scratch only after reader/importer pods have stopped. Image metadata records architecture, firmware, diskBus, nicModel, bootOrder, initialization, CDI imageRef and actual disk SHA256.

OCI imports verify manifest/config/layer digests and bounded streamed bytes before publishing the immutable manifest to Harbor. Disk uploads must pass `verify_disk_download` before an immutable Resource-issued URL reaches CDI. CDI clone checks the source PVC UID at apply. Registry credentials remain in the Resource worker, not the VM or Task. A cancellation may leave unreferenced immutable registry blobs for registry garbage collection, but must never create published catalog metadata for an incomplete import.

Persist every returned ResourceRef/UID and cancellation cursor before advancing. Ordered deletion closes entries first, removes compute, observes VMI/pods absent, then removes exclusive disks. Shared Resource volumes are never in the VM's exclusive-delete list. A successful DELETE is not completion: only a subsequent NotFound advances progress. Connection errors retain unknown observations, never fake deletion or migration to another cluster.

These inputs have not been applied to a live cluster by this package. Real VM SSH/VNC/virtiofs, export/clone identity, rootless BuildKit push, Kueue admission/cancellation and stage enforcement remain integration-suite acceptance work.
