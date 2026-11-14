-- Administrator overrides of per-project limits; absent rows use deployment defaults.
CREATE TABLE resource.project_limits (
    project_id uuid PRIMARY KEY REFERENCES platform.projects(id),
    cpu text NOT NULL,
    memory text NOT NULL,
    storage_gib integer NOT NULL CHECK (storage_gib >= 0),
    gpu integer NOT NULL CHECK (gpu >= 0),
    vm_count integer NOT NULL CHECK (vm_count >= 0),
    privileged_containers boolean NOT NULL DEFAULT false,
    revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
    updated_at timestamptz(3) NOT NULL DEFAULT now()
);
-- Revision last applied to the project's Namespace, ResourceQuota and PSA labels.
ALTER TABLE resource.project_limits
    ADD COLUMN provisioned_revision bigint NOT NULL DEFAULT 0;
