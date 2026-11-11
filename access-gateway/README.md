# Gateway static web origin

Configure a separate static origin, never as an API route:

```yaml
web:
  upstream: https://web.lw-dev.svc:8080/
  caFile: /etc/labweaver/ca.pem
```

The web nginx certificate must have the upstream Service hostname in its SAN and
chain to this CA. The gateway validates the hostname and certificate. API/MCP
upstreams remain HTTPS-only and use their existing service audience configuration.

For a static-only in-cluster HTTP origin, `webUpstreamPlainHttpInCluster: true`
is an explicit opt-in and emits a startup warning; it does not relax API TLS.

Unmatched non-reserved paths (including `/runtime-config.json` and SPA assets)
allow anonymous GET/HEAD and stream the origin response. Cookies, Authorization,
all X-Labweaver-* headers, CSRF and forwarding headers are stripped, and origin
Set-Cookie headers are discarded. Redirects are not followed. Unknown `/api/*`,
`/mcp/*`, `/connect/*`, `/auth/*`, and metadata paths return 404 ProblemDetails,
not SPA content. Mutations to static paths return 405.

## Terminal WebSocket close codes

Established `/connect/terminals/{terminalId}` connections use:

| Code | Meaning | Client action |
| --- | --- | --- |
| 4401 | Unauthenticated or expired browser/Bearer identity | Refresh/login, then obtain a new one-use handoff |
| 4403 | Current project/scenario permission denied | Stop reconnecting until permission is restored |
| 4404 | Terminal or owning resource gone | Refresh resource state; do not reconnect the deleted ID |

The gateway reauthenticates cookie and Bearer connections and checks terminal
authorization every three seconds. An upstream transient failure uses 1011, not a
misleading permission/deletion code. Upstream terminal 4401/4403/4404 close frames
are preserved. Before upgrade, authentication/authorization failures are normal
HTTP 401/403/404 (or 410), not a WebSocket close frame. No token is put in a URL.

The enabled Supervisor route must include `/api/v1/directory`; directory requests
use the same verified caller token replacement and HTTPS service credentials as
project requests. Unknown directory/API paths never fall through to static web.
