ALTER TABLE workspace.template_versions ADD COLUMN template_id uuid;
UPDATE workspace.template_versions SET template_id=id WHERE template_id IS NULL;
ALTER TABLE workspace.template_versions ALTER COLUMN template_id SET NOT NULL;
ALTER TABLE workspace.template_versions ADD COLUMN visibility text CHECK(visibility IN ('platform','project','course'));
ALTER TABLE workspace.template_versions ADD COLUMN owner_id uuid;
ALTER TABLE workspace.workspaces ADD COLUMN ssh_endpoints jsonb NOT NULL DEFAULT '[]';
ALTER TABLE workspace.workspaces ADD COLUMN shared_directory_backing text CHECK(shared_directory_backing IN ('local','network'));
ALTER TABLE workspace.workspaces ADD COLUMN origin_service_client text;
ALTER TABLE workspace.workspaces ADD COLUMN origin_operation_id uuid;
ALTER TABLE workspace.operations ADD COLUMN billing_project_id uuid;
ALTER TABLE workspace.operations ADD COLUMN scope jsonb NOT NULL DEFAULT '{}';
ALTER TABLE workspace.operations ADD COLUMN lease_token uuid;
ALTER TABLE workspace.operations ADD COLUMN lease_until timestamptz;
CREATE TABLE workspace.operation_steps (
 operation_id uuid NOT NULL REFERENCES workspace.operations(operation_id),
 ordinal integer NOT NULL, logical_name text NOT NULL, action text NOT NULL,
 resource_id uuid, resource_operation_id uuid, request jsonb NOT NULL,
 status text NOT NULL CHECK(status IN ('pending','running','succeeded','failed')),
 diagnostic jsonb, before_fingerprint jsonb,
 PRIMARY KEY(operation_id,ordinal), UNIQUE(operation_id,logical_name)
);
CREATE INDEX operation_steps_pending ON workspace.operation_steps(operation_id,ordinal) WHERE status <> 'succeeded';
CREATE TABLE workspace.project_volumes (
 project_id uuid NOT NULL, cluster_id uuid NOT NULL, resource_id uuid,
 creation_operation_id uuid NOT NULL REFERENCES workspace.operations(operation_id),
 PRIMARY KEY(project_id,cluster_id)
);
CREATE TABLE workspace.agent_bindings (
 workspace_id uuid PRIMARY KEY REFERENCES workspace.workspaces(id),
 resource_id uuid, private_volume_id uuid, client_id text, credential_revision bigint,
 credential_delivered boolean NOT NULL DEFAULT false
);
CREATE INDEX workspace_keyset ON workspace.workspaces(created_at DESC,id DESC);
CREATE INDEX template_keyset ON workspace.template_versions(created_at DESC,id DESC);
CREATE INDEX pi_sessions_keyset ON workspace.pi_sessions(workspace_id,created_at DESC,id DESC);
ALTER TABLE workspace.resource_bindings DROP CONSTRAINT IF EXISTS resource_bindings_resource_id_key;
CREATE INDEX resource_bindings_resource_id ON workspace.resource_bindings(resource_id);
CREATE OR REPLACE VIEW workspace.project_references AS SELECT project_id,id AS object_id,'workspace'::text AS kind FROM workspace.workspaces WHERE status <> 'deleted';
ALTER TABLE workspace.pi_sessions ADD COLUMN resource_id uuid;
ALTER TABLE workspace.pi_sessions ADD COLUMN started_by jsonb NOT NULL DEFAULT '{}';
ALTER TABLE workspace.pi_sessions ADD COLUMN operation_id uuid REFERENCES workspace.operations(operation_id) DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE workspace.agent_bindings ADD COLUMN creation_operation_id uuid REFERENCES workspace.operations(operation_id);
