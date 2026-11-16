-- Project deletion is refused only while the project still owns something live.
-- Deleted resource locations stay as tombstones (their executions, events and
-- billing rows reference them) but no longer block it; failed resources still
-- do because their native objects need an explicit delete. Expired/failed
-- artifacts have no object left. Settled usage, charges and credit entries are
-- immutable history kept valid by the Supervisor's soft-deleted project row;
-- unsettled usage and a non-zero credit balance remain blocking.
CREATE OR REPLACE VIEW resource.project_references AS
SELECT project_id,resource_id AS object_id,kind FROM resource.resource_locations WHERE lifecycle<>'deleted'
UNION ALL SELECT project_id,id,'artifact' FROM resource.artifacts WHERE state IN ('staging','ready')
UNION ALL SELECT billing_project_id,resource_id,'billing_resource' FROM resource.resource_locations WHERE lifecycle<>'deleted'
UNION ALL SELECT project_id,project_id,'credit_account' FROM resource.credit_accounts WHERE balance<>0
UNION ALL SELECT project_id,id,'usage_interval' FROM resource.usage_intervals WHERE NOT settled
UNION ALL SELECT billing_project_id,id,'billing_usage_interval' FROM resource.usage_intervals WHERE NOT settled;
