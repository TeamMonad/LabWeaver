# Showcase site: labweaver.2018wzh.top

Independent static site in namespace `lw-static`. It reuses the shared
public entry without modifying it: HAProxy on the public-entry node already forwards
unknown SNI to the shared Gateway (`gatewayVip:443`), so only a new
Gateway listener + TLSRoute and this workload are needed. The retained
HAProxy ConfigMap/DaemonSet, its `labweaver.io/managed-by=v3-bootstrap`
ownership, all portal/Keycloak/S3/VPN listeners and certificates stay
untouched. `static-tls` survives `cluster-bootstrap.py ingress` rebuilds
(the rebuild now preserves `static-*` next to `s3-*`).

## Components

- `build-image.sh [SRC] [--push]` — builds an immutable image from the
  whitelist in SRC (default `/var/tmp/lw-film/public`): regular files at
  depth <= 3 (e.g. `media/*.mp4`) matching the allowlist (html, mp4/webm,
  vtt, pptx, zip, images, css/js/fonts) only; symlinks rejected. Base
  image is `web_runtime` pinned by digest in `deploy/versions.lock.yml`.
- `nginx.conf` + `run.sh` (baked into the image) — TLS on 8443, native
  HTTP Range for mp4/webm (7d cache), html no-cache, others 1d,
  GET/HEAD only, `/healthz`; `run.sh` reloads nginx when cert-manager
  rotates the certificate (hot reload, no Pod restart).
- `showcase.py` — idempotent/CAS operator tool, mirroring
  `cluster-bootstrap.py` `public_issuer`/`cert`/`public_s3`:
  - `cert` — namespace, in-memory copy of the `lw-cloudflare` DNS-01 token
    from `lw-ingress` into `lw-static`, namespaced `public-acme` Issuer
    copy, Certificate for this hostname only. Waits for Ready.
  - `apply --image <harbor.../showcase:tag@sha256:...> --release-approved`
    — cert + Deployment/Service/NetworkPolicy + CAS-additive `static-tls`
    Gateway listener (divergent existing listener is refused) + TLSRoute.
  - `rollback --release-approved` — deletes the TLSRoute and CAS-removes
    only the `static-tls` listener; every other listener is untouched.
  - `check [--probe /film.mp4]` — listener names, certificate SAN/expiry
    (no key material), rollout state, live `/healthz` + Range probe.

Private keys exist only in the `static-public-tls` Secret in `lw-static`;
they are never written to this repo or logs.

## Issuer placement decision (verified against the live cluster)

No secret-sync mechanism exists in the cluster (no reflector /
external-secrets CRDs), so a certificate minted in `lw-ingress` cannot be
relayed to `lw-static` by an existing trusted controller. The isolated
namespaced Issuer above is therefore retained — the same `public_issuer`
pattern already used for `lw-prod`, `lw-dev`, `lw-test`, `lw-identity`
and `lw-registry`, each holding its own `lw-cloudflare` copy. Strict
controls for this copy: it is consumed only by the cert-manager solver;
the workload runs with `automountServiceAccountToken: false`, mounts no
credential Secret (only `static-public-tls`), sits in a baseline-enforced
namespace behind its NetworkPolicy, and the token value is handled only
in memory by `showcase.py cert` (never printed or written to disk).

Production Gateway listeners were verified live (all TLS Passthrough:
`portal-{dev,test,prod}`, `harbor-tls`, `keycloak-tls`, `vpn-{dev,test,prod}`,
`s3-{dev,test,prod}-tls`); `static-tls` follows the same shape and the
ingress rebuild preserves `static-*` listeners (see `cluster-bootstrap.py`),
so a later bootstrap cannot drop it.

## Release sequence (after review)

0. Assemble the static root from the verified inputs (fail-closed,
   idempotent; `--check` validates without writing):
   `python3 -I showcase/deploy/assemble.py`
   Sources: `showcase/site` (subdirectories allowed; temp/intermediate
   material such as `tmp/`, `draft/`, `*.mov` masters is rejected, never
   copied) and `/var/tmp/lw-film/final` (top level only, assembled to
   `media/<file>` — the site references `media/story.mp4` etc.). Output:
   `/var/tmp/lw-film/public` (+ sibling `public.manifest.json`).
   Missing inputs, symlinks, forbidden/private/feedback files, unknown
   extensions, MIME magic mismatches (incl. mp4 without `moov`),
   unresolved HTML/CSS local refs, and cross-source path collisions
   all abort before anything is written.
1. `showcase/deploy/build-image.sh /var/tmp/lw-film/public --push`
2. `python3 -I showcase/deploy/showcase.py apply --image <printed digest> --release-approved`
3. `python3 -I showcase/deploy/showcase.py check --probe /<film>.mp4`
   Expect: `static-tls` present, cert SAN = hostname, `/healthz` 200,
   media probe `206` with `Content-Range`.
4. Rollback if needed: `showcase.py rollback --release-approved`
   (bare hostname returns to the previous TLS EOF; consoles unaffected).
