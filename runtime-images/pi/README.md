# Native pi runtime image

Build from the repository root after generating `packages/client-sdk/src/generated` through the normal contract pipeline:

```sh
docker build -f runtime-images/pi/Containerfile -t labweaver-pi:w1 .
docker run --rm --entrypoint pi labweaver-pi:w1 --version
```

The image verifies the Node **22.19.0 linux-x64** archive against SHA256 `c0649af18e6a24f6fe5535a3e86b341dd49a8e71117c8b68bde973ef834f16f2`. Native `@earendil-works/pi-coding-agent` is exactly **1.5.2**, installed with `npm ci --ignore-scripts` from the committed npm lock. The image build checks its version. The native Resource extension and the unique `@labweaver/client-sdk` are built from their own committed pnpm locks with scripts disabled at install time. No platform credentials or model keys are image inputs.

`lw-runtime serve` remains UID0 PID1 with only CHOWN/KILL/SETUID/SETGID, no privilege escalation; native pi, tmux and tool subprocesses run as UID/GID1000 with cleared capabilities. A per-pi subreaper owns detached tool processes. Session stop TERM/KILLs and reaps that tree; other pi sessions stay independent. Unexpected loss without a cleanup receipt stops PID1 rather than falsely claiming orphaned processes are gone.

Resource starts `/opt/labweaver/bin/lw-runtime serve` from the read-only Toolbox, sets `LW_PI_AGENT=true` only for a validated Agent, disables service account tokens, SSH, sudo and Docker, and mounts the shared project at `/workspace`, private management state at `/var/lib/lw-runtime`, and the Agent-only private PVC at `/var/lib/labweaver`. The private PVC contains `pi-config` and `pi-sessions/<piSessionId>`, never a generic file API root. Allocation is not an NFS hard quota; shared-pool exhaustion remains an operational risk.

The extension and defaults live under `/opt/pi`, outside the Toolbox mount. Native pi starts in the root-owned private volume root with project trust and context-file discovery disabled. Use absolute paths under `/workspace` for shared work. No shared project settings, template environment, proxy variables or model keys are forwarded to the process.

Supervisor provisions a project/Workspace-bound, non-delegating editor identity. Workspace passes its one-time secret over TLS to Resource, which invokes `piCredentials` for an atomic mode0600 file at `pi-config/labweaver.json`. The pi extension obtains short-lived API tokens and refreshes them; native pi still owns model OAuth/BYOK, sessions and agent loop. Do not put model keys in Workspace templates, public examples, logs or general `/workspace` files.

RPC uses the native `pi --mode rpc --session-dir ...` protocol: LF-only framing, separate private stderr, continuous runtime-owned stdout draining and resumable byte offsets. It does not depend on an API/Gateway connection. One writer has a thirty-second runtime lease, renewed every ten seconds by the authorized Gateway; disconnect explicitly releases it and Gateway loss eventually expires it. Read-only native transcript access also requires editor/owner because tool output can contain private data; viewers get session status metadata only.

`lw-runtime serve` seeds native pi configuration directly from `/opt/pi/defaults` only when each private file is absent. `models.json` declares the OpenAI-compatible provider `qengine` at `http://49.52.27.63:8080/v1` with model `qwen4-35b-a3b`, and `settings.json` selects it by default. `$LABWEAVER_MODEL_API_KEY` is a reference, not a distributed key. Do not paste keys into the terminal, put them in templates or send them over HTTP. Native pi 1.5.2 may echo `/login` input. Model use requires a separately authorized secure endpoint.

Run `runtime-images/sandbox-runtime/tests/pi_behavior.py` alongside `behavior.py` inside an isolated test Agent against PID1. It exercises real native pi without a model call. It does not verify an authenticated model loop.
