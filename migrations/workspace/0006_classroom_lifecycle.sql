-- Keep tombstones observable even after the project volume is reclaimed.
-- Experiment must also match the origin operation to its own assignment.
CREATE VIEW workspace.classroom_lifecycle AS
SELECT id AS workspace_id,project_id,origin_operation_id,status
FROM workspace.workspaces
WHERE origin_service_client='labweaver-experiment' AND origin_operation_id IS NOT NULL;
REVOKE ALL ON workspace.classroom_lifecycle FROM PUBLIC;
GRANT SELECT ON workspace.classroom_lifecycle TO lw_experiment_runtime;
