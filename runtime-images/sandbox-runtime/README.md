# Sandbox runtime (`lw-runtime`)

This is the concrete local execution/file/terminal data plane used by Resource, not a
second API service. The managed process is independent of REST/SSE/kube-exec lifetimes.
The shell runner's private process groups/PID start-time fence and the collector's
capability-relative access are retained; old Control/Agent admission types are not.

## Container contract

* Run `lw-runtime serve` as **PID1, UID/GID 0**, `allowPrivilegeEscalation: false`, drop
  all capabilities and add only `SETUID, SETGID, KILL, CHOWN`. It also restricts its
  own permitted/effective set and enables `no_new_privs`.
* Inject `LW_POD_UID` from the actual Pod UID and **required** `LW_MAX_EXPIRES_AT`
  as an absolute RFC3339 time. `LW_MAX_TIMEOUT_SECONDS` defaults to 3600 (positive
  integer). Optional `LW_CONTAINER_ID` must be the observed real container ID, never
  a fabricated identifier. Generation also records PID1 start ticks and a per-start
  runtime UUID. Container ID is null if not provided.
* Mount the UID1000 workspace PVC subpath at `/workspace`; mount a **different,
  root-owned subpath** at `/var/lib/lw-runtime`, mode 0700. Do not mount the latter
  anywhere accessible to children. Receipts/logs survive Pod replacement on that PVC.
  The runtime chowns the workspace root, not all existing files.
* `/run/labweaver/control.sock` is root-owned 0600. Only the platform's fixed
  kube-exec command `lw-runtime request` (container runtime UID0) may use it. Workload
  children, file helpers and PTYs drop all saved IDs to 1000:1000, clear groups and
  capabilities, and receive no platform environment or credentials.
* `/run/labweaver` is traversable (0755) solely so UID1000 can reach its tmux socket
  in `/run/labweaver/activity`. This does not grant control-socket access.
* Use gVisor in deployment. Local Docker tests use runc and are **not** gVisor or
  cluster acceptance. NFS capacity is a PVC request, not a per-session hard quota.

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
There is no implicit shell for argv. An explicit shell always uses `/bin/bash -lc`.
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
export CARGO_TARGET_DIR=/var/tmp/labweaver/targets/v3-runtime
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0
cargo fmt -p sandbox-runtime
cargo clippy -p sandbox-runtime --all-targets -- -D warnings
docker build -f runtime-images/python-data/Containerfile -t labweaver-python-data:r1 .
python3 runtime-images/sandbox-runtime/tests/run_behavior.py labweaver-python-data:r1
```

The runner creates only uniquely labelled temporary Docker containers, uses the
actual image/PID1/four capabilities and removes its own containers in finally blocks.
It covers process exit, timeout, TERM/KILL, descendant/escaped-session cleanup,
FIFO cancellation, immutable replay, restart interruption, binary offsets/files,
atomic upload/CAS, path confinement, output cap, persistent tmux and absolute TTL.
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
