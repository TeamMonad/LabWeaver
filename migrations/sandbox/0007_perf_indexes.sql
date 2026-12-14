-- Hot-path lookup & partial worker indexes for sandbox sessions and operations.
CREATE INDEX IF NOT EXISTS sandbox_sessions_project_idx
    ON sandbox.sessions(project_id);
CREATE INDEX IF NOT EXISTS sandbox_sessions_billing_project_idx
    ON sandbox.sessions(billing_project_id);
CREATE INDEX IF NOT EXISTS sandbox_sessions_active_created_idx
    ON sandbox.sessions(created_at DESC)
    WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS sandbox_operations_sync_pending_idx
    ON sandbox.operations(created_at, operation_id)
    WHERE sync_pending;
CREATE INDEX IF NOT EXISTS sandbox_operations_object_idx
    ON sandbox.operations(object_id);
