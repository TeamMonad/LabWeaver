CREATE TABLE platform.projects (
 id uuid PRIMARY KEY, name text NOT NULL CHECK(length(btrim(name)) BETWEEN 1 AND 120), description text CHECK(length(description)<=2000),
 billing_project_id uuid NOT NULL REFERENCES platform.projects(id) DEFERRABLE INITIALLY DEFERRED,
 technical boolean NOT NULL DEFAULT false, revision bigint NOT NULL DEFAULT 1 CHECK(revision>0),
 created_at timestamptz(3) NOT NULL DEFAULT now(), updated_at timestamptz(3) NOT NULL DEFAULT now()
);
CREATE INDEX projects_keyset ON platform.projects(created_at DESC,id DESC);
CREATE TABLE platform.memberships (
 id uuid PRIMARY KEY,project_id uuid NOT NULL REFERENCES platform.projects(id),issuer text NOT NULL,subject_id text NOT NULL,
 role text NOT NULL CHECK(role IN ('owner','editor','viewer')),created_at timestamptz(3) NOT NULL DEFAULT now(),
 UNIQUE(project_id,issuer,subject_id)
);
CREATE INDEX memberships_keyset ON platform.memberships(project_id,created_at DESC,id DESC);
CREATE TABLE platform.service_clients (
 consumer_id uuid PRIMARY KEY,client_id text NOT NULL UNIQUE,keycloak_id text UNIQUE,
 allowed_tenants text[] NOT NULL,allowed_profiles text[] NOT NULL,max_active_sandboxes integer NOT NULL DEFAULT 20 CHECK(max_active_sandboxes>0),
 default_cluster_id uuid NOT NULL,billing_project_id uuid NOT NULL REFERENCES platform.projects(id),
 can_delegate_subject boolean NOT NULL,enabled boolean NOT NULL DEFAULT false,
 provisioning_state text NOT NULL CHECK(provisioning_state IN ('pending','ready','failed','rotating','disabling')),
 revision bigint NOT NULL DEFAULT 1,created_at timestamptz(3) NOT NULL DEFAULT now()
);
CREATE TABLE platform.client_commands (
 operation_id uuid PRIMARY KEY REFERENCES platform.operations(operation_id) DEFERRABLE INITIALLY DEFERRED,
 consumer_id uuid NOT NULL REFERENCES platform.service_clients(consumer_id),kind text NOT NULL CHECK(kind IN ('create','update','rotate','disable')),
 settings jsonb NOT NULL,lease_token uuid,lease_until timestamptz,completed_at timestamptz,created_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE platform.external_subjects (
 id uuid PRIMARY KEY,consumer_id uuid NOT NULL REFERENCES platform.service_clients(consumer_id),tenant_id text NOT NULL,subject_id text NOT NULL,
 project_id uuid NOT NULL UNIQUE REFERENCES platform.projects(id),created_at timestamptz(3) NOT NULL DEFAULT now(),
 UNIQUE(consumer_id,tenant_id,subject_id)
);
CREATE TABLE platform.site_settings (key text PRIMARY KEY,value jsonb NOT NULL,revision bigint NOT NULL DEFAULT 1,updated_at timestamptz(3) NOT NULL DEFAULT now());
CREATE TABLE platform.user_operations (
 source_service text NOT NULL,source_operation_id uuid NOT NULL,project_id uuid,actor text NOT NULL,client_id text NOT NULL,
 object_id uuid NOT NULL,action text NOT NULL,status text NOT NULL CHECK(status IN ('accepted','running','succeeded','failed','cancelled')),
 created_at timestamptz(3) NOT NULL,PRIMARY KEY(source_service,source_operation_id)
);
ALTER TABLE platform.user_operations ADD COLUMN actor_issuer text NOT NULL;
CREATE UNIQUE INDEX user_operations_global_id ON platform.user_operations(source_operation_id);
CREATE INDEX user_operations_keyset ON platform.user_operations(created_at DESC,source_operation_id DESC);
-- Other owners can reference project identity but never mutate platform facts.
GRANT USAGE ON SCHEMA platform TO lw_resource_owner,lw_sandbox_owner,lw_workspace_owner,lw_experiment_owner,lw_access_owner;
GRANT REFERENCES(id) ON platform.projects TO lw_resource_owner,lw_sandbox_owner,lw_workspace_owner,lw_experiment_owner,lw_access_owner;
