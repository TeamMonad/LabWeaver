# Python data Sandbox image

Build from the repository root:

```sh
docker build -f runtime-images/python-data/Containerfile -t labweaver-python-data:r1 .
python3 runtime-images/sandbox-runtime/tests/run_behavior.py labweaver-python-data:r1
docker image inspect --format '{{.Id}}' labweaver-python-data:r1
```

The Linux/amd64 image contains CPython 3.13.9, bash/coreutils, tmux and the
`lw-runtime` binary built from the **root Cargo.lock** using Rust 1.97.1. Builder
and runtime bases are pinned to platform-manifest digests. BuildKit caches Cargo
registry, Git and build outputs. There is no independent Rust manifest/lock or
copied runtime source. The Containerfile-specific dockerignore includes the Rust
workspace required to resolve the one lock but excludes frontend/credentials.
The Dockerfile frontend and both base images are pinned by digest. The builder
selects its installed 1.97.1 toolchain explicitly; it does not download the
workspace's host-only clippy/rustfmt components during the image build.
It uses the Git-equipped Bookworm Rust image and Cargo's Git CLI transport because
workspace resolution includes the root lock's SQLx Git revision even though the
runtime itself does not link SQLx. No Git package or Rust toolchain is installed
into the final Python image.

Native tools resolve from the fixed 2025-11-18 Debian snapshot. `requirements.lock`
pins all 16 Python runtime dependencies and SHA256 wheel hashes (including pandas,
NumPy, matplotlib, Pillow and openpyxl). Installation uses `--require-hashes`,
`--only-binary`, `--no-deps` and `pip check`. To intentionally update the declared
versions, edit and run `python3 runtime-images/python-data/lock_requirements.py`,
review the resulting lock and rebuild. That generator fetches official PyPI version
metadata; it does not pick latest versions or install dependencies on the host.
This wheel selection is explicitly CPython 3.13/Linux amd64, not an untested
multiarchitecture claim.

Entry point is `lw-runtime serve`, PID1 UID0. **Required** deployment configuration,
private/workspace volume split, child privileges and the precise JSON/raw-byte
request protocol are in [the runtime contract](../sandbox-runtime/README.md).
Inject a real `LW_POD_UID`, absolute RFC3339 `LW_MAX_EXPIRES_AT`, and optionally
`LW_MAX_TIMEOUT_SECONDS` (default cap 3600). Drop all capabilities except
SETUID/SETGID/KILL/CHOWN and set no-new-privileges. Use the gVisor RuntimeClass in
Kubernetes; the local behavior runner deliberately tests Docker only.

Production must use the pushed OCI digest returned by the registry, not this local
tag. Docker image stores can expose a config or manifest-list ID; record the build's
manifest digest and RepoDigests rather than assuming `.Id` is a pushed image digest.
No image push or cluster rollout is performed by this package.

The standard profile requests 1 CPU, 2 GiB RAM, 5 GiB PVC and `/workspace`. The
profile/cgroup/namespace/network policies are Resource's responsibility, not baked
into the image. PVC size on the shared NFS backend is an **allocation request, not
a per-Sandbox hard disk quota**; one Sandbox can exhaust the shared pool. Capacity
monitoring and user-facing disclosure are required at deployment. No platform keys,
host sockets, model credentials, browsers or office suite are bundled.
