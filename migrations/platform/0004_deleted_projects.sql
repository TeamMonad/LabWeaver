-- Resource reclaims a soft-deleted project's Kubernetes Namespace. It reads only
-- which projects are deleted, never other project columns.
CREATE VIEW platform.deleted_projects AS SELECT id,deleted_at FROM platform.projects WHERE deleted_at IS NOT NULL;
GRANT USAGE ON SCHEMA platform TO lw_resource_runtime;
GRANT SELECT ON platform.deleted_projects TO lw_resource_runtime;
