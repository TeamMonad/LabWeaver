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
