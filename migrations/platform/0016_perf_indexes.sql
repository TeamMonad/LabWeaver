-- Hot-path lookup indexes for platform authorization, user operation feeds, and client worker queue.
CREATE INDEX IF NOT EXISTS memberships_subject_idx
    ON platform.memberships(issuer, subject_id);
CREATE INDEX IF NOT EXISTS user_operations_project_keyset_idx
    ON platform.user_operations(project_id, created_at DESC, source_operation_id DESC);
CREATE INDEX IF NOT EXISTS user_operations_actor_keyset_idx
    ON platform.user_operations(actor_issuer, actor, created_at DESC, source_operation_id DESC);
CREATE INDEX IF NOT EXISTS client_commands_pending_idx
    ON platform.client_commands(created_at, operation_id)
    WHERE completed_at IS NULL;
