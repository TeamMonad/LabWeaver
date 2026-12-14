-- Hot-path lookup & partial worker indexes for resource operations, locations, artifacts, billing, and tailnet.
UPDATE resource.operations
SET sync_pending = false
WHERE action = 'billing.charge' AND sync_pending;

CREATE INDEX IF NOT EXISTS resource_operations_sync_pending_idx
    ON resource.operations(created_at, operation_id)
    WHERE sync_pending AND action <> 'billing.charge';
CREATE INDEX IF NOT EXISTS resource_operations_object_idx
    ON resource.operations(object_id);
CREATE INDEX IF NOT EXISTS resource_operations_failed_pub_idx
    ON resource.operations(action, status)
    WHERE action IN ('artifactPublish', 'fileWrite') AND status IN ('failed', 'cancelled');
CREATE INDEX IF NOT EXISTS resource_locations_cluster_lifecycle_idx
    ON resource.resource_locations(cluster_id, lifecycle);
CREATE INDEX IF NOT EXISTS resource_locations_project_idx
    ON resource.resource_locations(project_id);
CREATE INDEX IF NOT EXISTS resource_locations_billing_project_idx
    ON resource.resource_locations(billing_project_id);
CREATE INDEX IF NOT EXISTS resource_locations_owner_idx
    ON resource.resource_locations(owner_id);
CREATE INDEX IF NOT EXISTS resource_executions_resource_keyset_idx
    ON resource.executions(resource_id, created_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS resource_artifacts_state_expires_idx
    ON resource.artifacts(state, expires_at);
CREATE INDEX IF NOT EXISTS resource_artifacts_source_keyset_idx
    ON resource.artifacts(source_resource_id, created_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS resource_tailnet_nodes_ip_idx
    ON resource.tailnet_nodes(ip);
CREATE INDEX IF NOT EXISTS resource_usage_intervals_billing_project_idx
    ON resource.usage_intervals(billing_project_id);
CREATE INDEX IF NOT EXISTS resource_charges_billing_project_idx
    ON resource.charges(billing_project_id);
CREATE INDEX IF NOT EXISTS resource_terminals_resource_idx
    ON resource.terminals(resource_id);
CREATE INDEX IF NOT EXISTS resource_events_resource_idx
    ON resource.resource_events(resource_id);
