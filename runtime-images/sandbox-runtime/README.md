# Sandbox runtime (`lw-runtime`)

This is the concrete local execution/file/terminal data plane used by Resource, not a
second API service. The managed process is independent of REST/SSE/kube-exec lifetimes.
The shell runner's private process groups/PID start-time fence and the collector's
capability-relative access are retained; old Control/Agent admission types are not.

## Container contract

The runtime is not baked into workload images. It ships in the files-only `toolbox`
image (`runtime-images/toolbox/Containerfile`):
`/opt/labweaver/bin/{lw-runtime,bash,tmux}` (static musl) and
`/opt/labweaver/share/terminfo` (`xterm-256color`, `screen`, `screen-256color`,
`tmux`, `tmux-256color`).

* Init container: toolbox image, `["/opt/labweaver/bin/lw-runtime","install-toolbox","/toolbox"]`
  with an emptyDir at `/toolbox`. It copies the files root-owned (binaries 0755).
* Main container: any linux/amd64 image, the same emptyDir read-only at `/opt/labweaver`,
  command `["/opt/labweaver/bin/lw-runtime","serve"]` as **PID1, UID/GID 0**.
  Kube-exec uses the absolute path `/opt/labweaver/bin/lw-runtime request`.
* Environment: `LW_POD_UID` (actual Pod UID), **required** `LW_MAX_EXPIRES_AT` (absolute
  RFC3339), `LW_MAX_TIMEOUT_SECONDS` (default 3600), `LW_SUDO` (`true|false`, default
  false), `LW_DOCKER_MODE` (`none|rootless|privileged`, default none),
  `LW_DOCKER_MIRROR` (`host[:port]`, plain HTTP mirror; optional). Optional
  `LW_CONTAINER_ID` must be the observed real container ID, never fabricated.
* User environment: Secret at `/run/labweaver/env/env.json` (0400), a JSON object of
  string values (plain env and secret env merged). PID1 reads it once and keeps it in
  memory. Execution supervisors receive it over a pipe, never argv or files. Values
  are never logged or written to receipts. Names must match `^[A-Za-z_][A-Za-z0-9_]{0,63}$`;
  `PATH`, `HOME`, `USER`, `LW_*`, `LABWEAVER_*` and `LD_*` are rejected.
* Mounts: workspace PVC subPath at `/workspace`; a **different root-owned** subPath at
  `/var/lib/lw-runtime` (0700, never visible to children); in Docker modes a third subPath
  at `/var/lib/lw-docker`. Kubelet creates subPath directories as root. `serve` chowns
  `/workspace` to the account and prepares `/var/lib/lw-docker` (rootless: UID1000,
  privileged: root, 0700).

### Account, shell and child environment

`serve` adopts the image's existing UID 1000 `/etc/passwd` entry (name, primary group,
home). If none exists, it appends `sandbox:x:1000:1000::/home/sandbox:/bin/sh`, and adds
`sandbox:x:1000:` to `/etc/group` when GID 1000 is free. The home is made 0700, owned by
1000 and its primary group. The shell is the image's `/bin/bash` if present, otherwise
`/opt/labweaver/bin/bash`. Shell executions run `<shell> -c` (non-login, so distribution
profiles cannot replace PATH). Terminal sessions run the same shell inside the toolbox
tmux.

Every user process gets a cleared environment: `env.json`, then (taking precedence)
`PATH=<PID1 PATH or /usr/local/bin:/usr/bin:/bin>:/opt/labweaver/bin`, `HOME`, `USER`,
`LOGNAME`, `SHELL`, `LANG=C.UTF-8`, and in Docker modes `DOCKER_HOST`. Terminals also get
`TERM=xterm-256color` and `TERMINFO_DIRS=/opt/labweaver/share/terminfo`. Children drop
all saved IDs to 1000 and keep only the account's primary group, with no capabilities.

### Privilege modes

PID1 restricts itself to `CHOWN, KILL, SETGID, SETUID` and does **not** set
`no_new_privs`. Children set `no_new_privs` only when `LW_SUDO=false` and
`LW_DOCKER_MODE=none`. File helpers and the terminal attach client always set it.

* `LW_SUDO=true`: `/usr/bin/sudo` must exist, be root-owned and setuid. `serve` writes
  `/etc/sudoers.d/labweaver` (0440, `<user> ALL=(ALL) NOPASSWD:ALL`). Otherwise `serve`
  exits with `{"diagnosticCode":"sudo_unavailable"}` in `/dev/termination-log`.
  `LW_SUDO=false` removes that file.
* `LW_DOCKER_MODE=rootless`: `/etc/subuid` and `/etc/subgid` get `<user>:1:999` and
  `<user>:1001:64535` (other users' lines are kept). `dockerd-rootless.sh` runs as UID1000
  with `XDG_RUNTIME_DIR=/run/user/1000`, slirp4netns networking and the builtin port
  driver. Socket: `unix:///run/user/1000/docker.sock`.
* `LW_DOCKER_MODE=privileged`: root `dockerd --group <user gid>`; socket
  `unix:///var/run/docker.sock`.
* Both modes use `--data-root /var/lib/lw-docker`, plus
  `--registry-mirror http://$LW_DOCKER_MIRROR --insecure-registry $LW_DOCKER_MIRROR` when a
  mirror is set. A dedicated root `docker-supervise` subreaper restarts the daemon with
  exponential backoff (1s→30s, reset after a 30s run) and reaps orphaned shims. Daemon
  output goes to `/var/lib/lw-runtime/dockerd.log` (rotated once at 16 MiB).

### Self-test

`lw-runtime selftest` (root, toolbox mounted, no mutation) prints one JSON line and also
writes it to `/dev/termination-log` when that file exists:
`{"user","uid","home","shell":"image|toolbox","sudo":"ok|unavailable","docker":"ok|unavailable","tmux":"ok"}`.
`sudo=ok` means `/usr/bin/sudo` is root-owned and setuid. `docker=ok` means
`dockerd`, `dockerd-rootless.sh`, `rootlesskit` and `slirp4netns` are on the image PATH
(plus sbin), and `newuidmap`/`newgidmap` are root-owned, not group/other-writable and
carry the effective file capabilities `cap_setuid`/`cap_setgid`. Setuid-root mappers are
not accepted: inside a Pod user namespace they fail with `EPERM` writing `uid_map`. A
toolbox tmux that cannot run fails the command.

### Control socket

* `/run/labweaver/control.sock` is root-owned 0600. Only the platform's fixed kube-exec
  command `/opt/labweaver/bin/lw-runtime request` (container UID0) may use it.
* `/run/labweaver` is traversable (0755) solely so UID1000 can reach its tmux socket
  in `/run/labweaver/activity`. This does not grant control-socket access.
* Local Docker tests use runc and are **not** gVisor, user-namespace or cluster acceptance.

Only one managed execution runs at a time. New IDs are durably queued FIFO before
launch. Cancel and dispatch serialize in the runtime. Replaying an ID with the same
normalized request reads the original receipt; another request returns 409. A
container restart marks all unreceipted requests, including queued ones, interrupted;
there is no replay. Finished receipts are created with an atomic hard link and never
rewritten. An unexpected supervisor loss terminates PID1 rather than asserting that
an unprovable process tree stopped; configure the normal container restart policy.

Each execution has a separate root-owned subreaper. Descendants that call setsid or
outlive the group leader are adopted, signalled and reaped. Cancellation/deadline
sends TERM to the group and descendants; after five seconds KILL is sent to survivors.
A terminal receipt is written only after `waitpid` confirms no children remain and
both output pipes reach EOF. An unkillable tree stays running/cancelRequested.
The absolute lifetime is enforced in both PID1 and each supervisor without any API
connection. Timeout is measured from actual process start, not FIFO admission.

### Full data volume

`/workspace` and `/var/lib/lw-runtime` share one PVC filesystem, and receipts/output
must survive Pod restarts, so runtime state cannot move to an emptyDir. PID1 keeps a
32 MiB preallocated `/var/lib/lw-runtime/reserve` (root-only, counted in the PVC) and
tops it up every 10 seconds while space is free. A runtime-state write that fails with
ENOSPC/EDQUOT returns 1 MiB of the reserve and retries; appends are positional, so a
retry never duplicates output or leaves a partial event line. A user filling
`/workspace` therefore gets the program's own ENOSPC exit and stderr in its receipt
while the runtime keeps serving. Once the reserve is spent:

* PID1 requests that must write (start, cancel) fail with 507 `quota_exceeded`;
  user file writes on a full volume report the same.
* An execution supervisor waits (1s retries) for space instead of dropping output or its
  receipt; it still signals the tree on timeout/cancel. Freeing space through the file
  API or a terminal (neither queues behind executions) lets it finish.
* Restart recovery never blocks startup: an `interrupted` receipt that cannot be written
  is retried every 10 seconds, and status/output already report such an execution of an
  earlier runtime generation as `interrupted`.

## Exact request framing and JSON types

This is a private transport, not the public REST DTO. Each invocation reads **one
UTF-8 JSON line, at most 65536 bytes including LF**, followed only for fileWrite by
raw bytes. Close stdin after the payload. Every ordinary response is one JSON line:

```ts
type Response<T> = {ok:true,result:T} | {
  ok:false,error:{status:number,diagnosticCode:string,detail:string}
};
type CancelReason = 'session_deleted' | 'max_lifetime';
type Request =
 | {op:'start',executionId:string,argv:string[],cwd?:string,timeoutSeconds?:number}
 | {op:'start',executionId:string,shell:string,cwd?:string,timeoutSeconds?:number}
 | {op:'status',executionId:string}
 | {op:'cancel',executionId:string,cancelReason?:CancelReason|null}
 | {op:'output',executionId:string,after?:string|null,limit?:number}
 | {op:'fileList',path?:string,cursor?:string|null,limit?:number}
 | {op:'fileRead',path:string,view?:'content'|'text'}
 | {op:'fileWrite',path:string,contentLength:number,ifMatch?:string|null}
 | {op:'terminalOpen',terminalId:string};
```

IDs are UUID strings. argv and shell are mutually exclusive; argv must be nonempty.
There is no implicit shell for argv. An explicit shell uses the resolved shell with `-c`.
`cwd` defaults to `/workspace` and must be a component descendant of that directory.
`timeoutSeconds` defaults to 120 and is in 1..LW_MAX_TIMEOUT_SECONDS.
Unknown JSON fields are rejected. Nullable optional fields can be omitted. For
start, the unselected argv/shell may also be null. The normalized persisted request
contains both fields (unselected one null), cwd and timeoutSeconds.

### Execution results: start, status, cancel

```ts
type ExecutionState = 'queued'|'running'|'succeeded'|'failed'|'cancelled'|
                      'timed_out'|'interrupted';
type Identity = {pid:number,startTicks:number};
type Preview = {text:string,nextOffset:number,truncated:boolean};
type Execution = {
 executionId:string,
 request:{executionId:string,argv:string[]|null,shell:string|null,cwd:string,timeoutSeconds:number},
 generation:{podUid:string,containerId:string|null,containerStartTicks:number,runtimeId:string},
 acceptedAt:string,state:ExecutionState,startedAt:string|null,finishedAt:string|null,
 processGroup:Identity|null,supervisor:Identity|null,exitCode:number|null,
 cancelRequested:boolean,cancelReason:CancelReason|null,diagnosticCode:string|null,
 maxExpiresAt:number,stdout:Preview,stderr:Preview
};
```

Times are RFC3339 UTC except `maxExpiresAt`, which is the absolute Unix **seconds**
configured on serve. Process start ticks are Linux `/proc/PID/stat` field 22. Signal
exit codes use 128+signal. `processGroup` can be null if a very short process exited
before its identity was read. Terminal cancel returns the same immutable result.
Preview is lossy UTF-8 from at most the first 64 KiB **source bytes** of each stream;
nextOffset is the full persisted byte length. Binary-accurate consumers use output
stream events. Diagnostic `output_limit_exceeded` fails the execution after its
combined stdout/stderr exceed 64 MiB; the saved prefix remains available.

### Output

`after` defaults to string `"0"`; it is an unsigned decimal event ID, not a byte
position. The caller maps SSE Last-Event-ID to it. `limit` defaults to 10, range 1..10,
so the JSON response stays below 256 KiB for the 16 KiB maximum binary source chunks.

```ts
type Output = {events:Event[],nextEventId:string,state:ExecutionState};
type Event =
 | {id:string,type:'stdout'|'stderr',offset:number,data:string} // standard base64
 | {id:string,type:'state'|'result',state:ExecutionState,exitCode:number|null,
    diagnosticCode:string|null,cancelReason:CancelReason|null};
```

Event IDs are monotonic across both streams and states. Offsets are independent
byte offsets in the named stream. Poll with the previous nextEventId; an empty
page returns it unchanged. Events and stream bytes are persisted separately; no
UTF-8 boundary reconstruction is needed. Event payloads retain transition state,
not the state at query time. A result event is recorded for queued cancellations
and interrupted recovery as well as actual runs. The Resource SSE adapter must
bound its own connection buffer and split/encode framing as required by the public
SSE contract (base64 increases source-byte size).

### Files

All paths are workspace-relative. Empty path means root for list only. `..`,
absolute paths, symlinks at **any** component and nonregular read/write targets
are rejected. Linux openat2 uses RESOLVE_BENEATH|RESOLVE_NO_SYMLINKS|O_NOFOLLOW;
ENOSYS/EINVAL/EOPNOTSUPP falls back to per-component NOFOLLOW dirfd opens. No
string-prefix authorization or check-then-open pathname resolution is used.
The helper drops privileges **before opening the workspace**.

```ts
type FileList = {entries:{path:string,name:string,type:'file'|'directory'|'symlink'|'other',
                         size:number,modifiedAt:string}[],nextCursor:string|null};
type FileText = {path:string,text:string,sha256:string};
type FileContent = {path:string,contentLength:number};
type FileWrite = {path:string,size:number,sha256:string};
```

* list: path defaults empty, limit defaults 50, range 1..200; lexicographic name
  keyset cursor is base64url without padding. Root-relative child paths are returned.
  List entries describe symlinks without following them. Empty directories return [].
* read text: strict UTF-8, at most 1 MiB; SHA256 is lowercase hex.
* read content (default): the success JSON line is followed by exactly contentLength
  raw bytes and EOF. No JSON/base64 file body. Treat truncated payloads as transport
  failure; files may be edited concurrently by terminal/user code.
* write: supply exactly contentLength raw bytes then EOF; cap 1 GiB. Parents are
  created by UID1000 beneath an open root. Data is streamed to an exclusive temporary
  regular file in the target directory, synced, then atomically renamed. Incomplete,
  excess or failed uploads remove staging and preserve the original target. ifMatch
  is a lowercase content SHA256 without ETag quotes. A runtime-local upload mutex
  serializes cooperating upload/CAS operations without directory flock on NFS.
  Terminal/user code can edit files concurrently;
  this is optimistic editing protection, not a lock imposed on arbitrary programs.
* Missing files: 404/not_found. Wrong object type or digest: 409/conflict.
  Invalid/traversing paths: 400/path_outside_workspace. Directory-symlink resolution
  may return 409/conflict (kernel ENOTDIR), but never follows it.

### Terminals

```ts
type Terminal = {terminalId:string,session:string,socketPath:string,
                 attachArgv:string[],activityPath:string};
```

terminalOpen creates/reuses `t-<uuidSimple>` in the resource's dedicated tmux socket.
Execute attachArgv as the runtime container UID0 with stdin/stdout/TTY; the command
immediately drops privileges, wraps tmux in a PTY, forwards SIGWINCH and updates the
activity marker **only after real stdin bytes**. Closing that attachment detaches
without killing the tmux session. Resource persists terminalId/session mapping,
reads the returned activityPath through its authorized fixed helper/exec and
throttles database activity updates to min(60s,idleTimeout/3). Attach/resize/ping
alone do not create the marker. The marker and tmux socket are UID1000-private data,
not identity or authorization; reauthorize before every attachment. Direct unwrapped
tmux attachment bypasses the activity hook and must not be used by Gateway.
Managed commands and terminal shells share files and may conflict; terminals are
not serialized behind the execution FIFO.

## Local checks

```sh
export CARGO_TARGET_DIR=/var/tmp/labweaver/targets/runtime
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0
cargo fmt -p sandbox-runtime
cargo clippy -p sandbox-runtime --all-targets -- -D warnings
cargo test -p sandbox-runtime --locked
# Build args are the matching entries in deploy/versions.lock.yml (see xtask cluster.rs).
docker build -f runtime-images/toolbox/Containerfile -t labweaver-toolbox:local --build-arg ... .
docker build -f runtime-images/ubuntu-24.04/Containerfile -t labweaver-ubuntu-24.04:local --build-arg ... .
python3 runtime-images/sandbox-runtime/tests/run_behavior.py labweaver-ubuntu-24.04:local labweaver-toolbox:local
```

The runner creates only uniquely labelled temporary Docker containers, uses the
actual image/PID1/four capabilities and removes its own containers in finally blocks.
It covers process exit, timeout, TERM/KILL, descendant/escaped-session cleanup,
FIFO cancellation, immutable replay, restart interruption, binary offsets/files,
atomic upload/CAS, path confinement, output cap, persistent tmux, absolute TTL, and a
full shared volume (a 64 MiB tmpfs Docker volume mounted with `volume-subpath`, Docker
26+): dd's own ENOSPC receipt, continued service, 507 start and restart on a full volume.
No Kubernetes objects are touched. Resource authorization, SSE HTTP behavior,
profile policy and integration/cluster suites remain the caller's responsibility.

## Rust callers

`sandbox-runtime` has a library target (`src/lib.rs`) exporting
`sandbox_runtime::protocol`; consumers can use `default-features = false` (there
are no default features). `Request`/`Start` are the request source of truth.
`Response<T>` and `RuntimeProblem` describe the envelope. Result types are
`ExecutionStatus` (flattened `ExecutionRecord`, plus `Preview`), `OutputPage` and
`OutputEvent`, `FileListResult`/`FileEntry`, `FileText`, `FileContent`,
`FileWriteResult`, and `Terminal`. `Generation`, `ProcessIdentity`, and
`CancelReason` are shared receipt types consumed by the binary itself. The library
does not expose the root server, execution supervisor, or file helper.
