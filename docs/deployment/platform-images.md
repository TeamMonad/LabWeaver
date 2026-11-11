# Cluster image builds

The v3 deployment entrypoint is [`cargo xtask cluster`](cluster-v3.md). The old
package manifests, encrypted application bundles, approval-proof executor and Kind
workflow are not inputs to this command.

`cluster build --stage dev` builds locally with the Rust/Node base images and
BuildKit daemon pinned in `deploy/versions.lock.yml`. It pushes each completed image
to `harbor.labweaver.2018wzh.top/labweaver/<component>` and records the digest from
BuildKit's metadata, never a guessed tag resolution. The per-stage manifest is
`.tmp/cluster/<stage>/digests.json`. A partial build cannot replace this manifest.
The build requires bootstrap's successful registry/OIDC receipt and the protected
Docker login directory in `DOCKER_CONFIG`; production cannot build.

The manifest contains all six service binaries, Web, the Rust runner, Web runner,
migration image and the `python-data` runtime. Service and runtime implementations
must be present in the integrated source tree before building. A missing Cargo
package or runtime Containerfile is an error, not a substitute image.

`cluster promote --from dev --to test --features sandbox` and then
`--from test --to prod` reuse every image reference unchanged. They do not invoke
Docker, rebuild images, copy databases or seed existing business data. Target stage
configuration and credentials are independent. Migration failure prevents the
application Helm deployment, with no automatic database rollback/reset.

The Rust test runner compiles `cargo test --no-run --message-format=json --locked`
in its fixed Debian builder. `containers/cluster-test-inventory.py` collects actual
Cargo executable paths and each executable's `--list`; no hashed path is guessed.
Runner and builder are the same stage and glibc. Sources, migrations, fixtures and
packages remain at `/workspace`, including compile-time source-relative paths.
Only compilation and listing happen locally; behavior runs as stage-scoped Jobs.
