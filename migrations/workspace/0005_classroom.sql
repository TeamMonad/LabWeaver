CREATE VIEW workspace.classroom_origins AS
SELECT id AS workspace_id, project_id, cluster_id, template_version_id, origin_operation_id
FROM workspace.workspaces WHERE origin_operation_id IS NOT NULL;
GRANT SELECT ON workspace.classroom_origins TO lw_resource_runtime;

CREATE VIEW workspace.classroom_progress AS
SELECT DISTINCT ON (w.id) w.id AS workspace_id,w.project_id,s.diagnostic->>'diagnosticCode' AS diagnostic_code
FROM workspace.workspaces w
JOIN workspace.operations o ON o.object_id=w.id AND o.project_id=w.project_id
JOIN workspace.operation_steps s USING(operation_id)
WHERE w.origin_operation_id IS NOT NULL AND o.status IN ('accepted','running')
  AND s.status='running' AND s.diagnostic IS NOT NULL
ORDER BY w.id,o.created_at DESC,s.ordinal;
GRANT USAGE ON SCHEMA workspace TO lw_experiment_runtime;
GRANT SELECT ON workspace.classroom_progress TO lw_experiment_runtime;

CREATE VIEW workspace.cancelled_classroom_steps AS
SELECT o.object_id AS workspace_id, s.resource_operation_id
FROM workspace.operations o JOIN workspace.operation_steps s USING(operation_id)
WHERE o.status='cancelled' AND s.resource_operation_id IS NOT NULL;
GRANT SELECT ON workspace.cancelled_classroom_steps TO lw_resource_runtime;
