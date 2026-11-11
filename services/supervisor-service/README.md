# Supervisor UI and credential contract

`GET /api/v1/projects` and project create/get/update/billing responses include
`effectiveRole`: `owner`, `editor`, `viewer`, or `platform_admin`, calculated for
the caller (external mapped clients are editors, not project owners).

## Consumer secrets

Client create and rotate continue returning 202 `AcceptedOperation`. Follow
`statusUrl` (`/api/v1/projects/operations/{id}`). A successful operation result has
`consumerId`, `clientId`, and `credentialFile`. Only the admin who requested the
operation, with the same issuer/subject/client binding, receives `clientSecret`
on the first successful GET. Subsequent reads omit that property. Reads by other
admins do not consume it. Delivery is serialized in the same database transaction
that marks delivery and removes the encrypted payload/key ID. Responses use
`Cache-Control: no-store`. A connection lost after commit cannot re-deliver the
secret; use rotate or the protected automation credential file. No secret is
stored in operation JSON, audit history, or idempotency receipts.

Required Supervisor configuration additions:

```yaml
credentialKeyringSecretRef: /etc/labweaver/credential-keyring
activeCredentialKeyId: current
directoryClientId: supervisor-directory
directorySecretRef: /etc/labweaver/directory-client-secret
```

The keyring is an existing `auth::KeyRing` text file containing lines
`key-id:base64url-32-byte-key` (no padding), not JSON. Generate random key material
into a Kubernetes Secret, mount the file mode 0600, and retain old keys until all
undelivered operation credentials using them have been delivered or rotated.
The existing `credentialDirectory` remains a mode 0700 directory outside Git;
automation credential files are mode 0600. Apply platform migration 2 before
starting this version. Key loss fails closed, never falls back to plaintext.

## Realm user directory

`GET /api/v1/directory/users?query=<search>` returns an array (at most 50) of
`{issuer, subjectId, username, displayName, email?}`. Search is against the configured
realm, never a caller-provided issuer. Query is 1–200 bytes after trimming. Only
platform admins or current owners of at least one project may search; viewers,
editors, and external consumers cannot. Ownership is checked on every request.

Provision `directoryClientId` as a separate confidential Keycloak service account
with **only** `realm-management/view-users`, not the client-management account.
It uses the configured HTTPS `keycloakAdminBase`, stage CA, and normal hostname
verification. No Keycloak response body or token is exposed on upstream failure.
Add `/api/v1/directory` to the Gateway's enabled Supervisor route prefixes.

Cluster tests require the usual OIDC/DB environment and these additional protected
inputs: `LABWEAVER_TEST_DIRECTORY_CLIENT_ID`,
`LABWEAVER_TEST_DIRECTORY_SECRET_FILE`, `LABWEAVER_TEST_KEYCLOAK_ADMIN_BASE`,
`LABWEAVER_TEST_KEYCLOAK_ADMIN_CLIENT_ID`, and
`LABWEAVER_TEST_KEYCLOAK_ADMIN_SECRET_FILE`. Consumer delivery tests provision and
rotate a real realm client and disable it at the end; secrets are never printed.
