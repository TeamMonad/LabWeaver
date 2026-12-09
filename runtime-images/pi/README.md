# Native pi runtime image

Build from the repository root:

```sh
docker build -f runtime-images/pi/Containerfile -t labweaver-pi:w1 .
docker run --rm --entrypoint pi labweaver-pi:w1 --version
```

The image verifies the Node **22.19.0 linux-x64** archive against SHA256 `c0649af18e6a24f6fe5535a3e86b341dd49a8e71117c8b68bde973ef834f16f2`. Native `@earendil-works/pi-coding-agent` is exactly **1.5.2**, installed with `npm ci --ignore-scripts` from the committed npm lock. The image build checks its version. The native Resource extension and the unique `@labweaver/client-sdk` are built from their own committed pnpm locks with scripts disabled at install time. No platform credentials or model keys are image inputs.

`lw-runtime serve` remains UID0 PID1 with only CHOWN/KILL/SETUID/SETGID, no privilege escalation; native pi, tmux and tool subprocesses run as UID/GID1000 with cleared capabilities. A per-pi subreaper owns detached tool processes. Session stop TERM/KILLs and reaps that tree; other pi sessions stay independent. Unexpected loss without a cleanup receipt stops PID1 rather than falsely claiming orphaned processes are gone.

Resource must mount the project shared `nfs-rwx` directory at `/workspace`, a dedicated management volume at `/var/lib/lw-runtime`, and the Agent-only private PVC at `/var/lib/labweaver`. The private PVC contains `pi-config` and `pi-sessions/<piSessionId>`, never a generic file API root. Allocation is not an NFS hard quota; shared-pool exhaustion remains an operational risk.

Supervisor provisions a project/Workspace-bound, non-delegating editor identity. Workspace passes its one-time secret over TLS to Resource, which invokes `piCredentials` for an atomic mode0600 file at `pi-config/labweaver.json`. The pi extension obtains short-lived API tokens and refreshes them; native pi still owns model OAuth/BYOK, sessions and agent loop. Do not put model keys in Workspace templates, public examples, logs or general `/workspace` files.

RPC uses the native `pi --mode rpc --session-dir ...` protocol: LF-only framing, separate private stderr, continuous runtime-owned stdout draining and resumable byte offsets. It does not depend on an API/Gateway connection. One writer has a thirty-second runtime lease, renewed every ten seconds by the authorized Gateway; disconnect explicitly releases it and Gateway loss eventually expires it. Read-only native transcript access also requires editor/owner because tool output can contain private data; viewers get session status metadata only.

The image seeds the platform model endpoint as native pi configuration. `models.json` declares the OpenAI-compatible provider `qengine` at `http://49.52.27.63:8080/v1` with model `qwen4-35b-a3b`, and `settings.json` selects that provider and model by default. The provider's `apiKey` is `$LABWEAVER_MODEL_API_KEY`; the platform does not distribute the key. An administrator or user supplies it through native pi configuration (set the environment variable in the Workspace template, store a credential with pi's own login flow, or replace the provider key in the private `pi-config` volume). The entrypoint copies the two defaults only when the private file is absent, so the user's later edits win.

The real native RPC behavior script is `runtime-images/sandbox-runtime/tests/pi_behavior.py`, run inside a dev/test Agent against PID1. It is not a simulated model loop. Real model acceptance must inject the endpoint's credential through native pi configuration after deployment; the image does not hard-code any key.
