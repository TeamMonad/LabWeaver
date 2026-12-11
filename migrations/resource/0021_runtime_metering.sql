-- Only measurable usage can become a charge. A recorded telemetry gap is
-- immutable evidence, not a debt that can ever be cleared by settlement.
CREATE INDEX usage_pending_settlement ON resource.usage_intervals(ends_at,id)
    WHERE NOT settled AND measurement_status='known';
CREATE INDEX usage_history ON resource.usage_intervals(project_id,created_at DESC,id DESC);
CREATE INDEX payer_entries_history ON resource.credit_entries(project_id,created_at DESC,id DESC);
CREATE INDEX admin_entries_history ON resource.credit_entries(created_at DESC,id DESC);
CREATE INDEX billing_open_components ON resource.billing_observations(resource_id)
    WHERE allocation <> '[]'::jsonb;

CREATE OR REPLACE VIEW resource.project_references AS
SELECT project_id,resource_id AS object_id,kind FROM resource.resource_locations WHERE lifecycle<>'deleted'
UNION ALL SELECT project_id,id,'artifact' FROM resource.artifacts WHERE state IN ('staging','ready')
UNION ALL SELECT billing_project_id,resource_id,'billing_resource' FROM resource.resource_locations WHERE lifecycle<>'deleted'
UNION ALL SELECT project_id,project_id,'credit_account' FROM resource.credit_accounts WHERE balance<>0
UNION ALL SELECT project_id,id,'usage_interval' FROM resource.usage_intervals WHERE NOT settled AND measurement_status='known'
UNION ALL SELECT billing_project_id,id,'billing_usage_interval' FROM resource.usage_intervals WHERE NOT settled AND measurement_status='known';
