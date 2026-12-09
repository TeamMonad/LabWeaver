-- M10 Workspace service identities. Each Workspace owns one Keycloak service
-- client bound to its project; the Supervisor is the only writer, and the secret
-- leaves over service TLS once. `operation_id` guards the create/rotate/disable
-- lease, and the delivery row makes a replayed operation idempotent.
CREATE TABLE platform.workspace_clients (
 workspace_id uuid PRIMARY KEY,
 project_id uuid NOT NULL REFERENCES platform.projects(id),
 client_id text NOT NULL UNIQUE,
 keycloak_id text,
 enabled boolean NOT NULL DEFAULT false,
 revision bigint NOT NULL DEFAULT 0,
 operation_id uuid NOT NULL UNIQUE,
 action text NOT NULL CHECK(action IN ('create','rotate','disable')),
 state text NOT NULL CHECK(state IN ('pending','ready','failed')),
 lease_until timestamptz,
 created_at timestamptz(3) NOT NULL DEFAULT now()
);
CREATE TABLE platform.workspace_client_deliveries (
 operation_id uuid PRIMARY KEY,
 workspace_id uuid NOT NULL REFERENCES platform.workspace_clients(workspace_id),
 action text NOT NULL CHECK(action IN ('create','rotate','disable')),
 credential_revision bigint NOT NULL,
 enabled boolean NOT NULL,
 delivered_at timestamptz(3) NOT NULL DEFAULT now()
);
GRANT SELECT, INSERT, UPDATE, DELETE ON platform.workspace_clients, platform.workspace_client_deliveries TO lw_platform_runtime;
