-- Hot-path lookup & partial worker indexes for workspace operations, listings, and continuations.
CREATE INDEX IF NOT EXISTS workspace_operations_active_idx
    ON workspace.operations(updated_at, created_at, operation_id)
    WHERE status IN ('accepted', 'running');
CREATE INDEX IF NOT EXISTS workspace_operations_sync_pending_idx
    ON workspace.operations(created_at, operation_id)
    WHERE sync_pending;
CREATE INDEX IF NOT EXISTS workspace_operations_object_idx
    ON workspace.operations(object_id);
CREATE INDEX IF NOT EXISTS workspace_workspaces_project_keyset_idx
    ON workspace.workspaces(project_id, created_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS workspace_workspaces_origin_op_idx
    ON workspace.workspaces(origin_operation_id)
    WHERE origin_operation_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS workspace_operation_steps_resource_op_idx
    ON workspace.operation_steps(resource_operation_id)
    WHERE resource_operation_id IS NOT NULL;
