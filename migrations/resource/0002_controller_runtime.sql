-- Durable Resource controller intent, not a second desired-spec reconciler.
ALTER TABLE resource.resource_locations ADD COLUMN spec jsonb NOT NULL DEFAULT '{}', ADD COLUMN plan jsonb, ADD COLUMN refs jsonb NOT NULL DEFAULT '[]', ADD COLUMN revision bigint NOT NULL DEFAULT 1 CHECK(revision>0), ADD COLUMN lifecycle text NOT NULL DEFAULT 'creating' CHECK(lifecycle IN ('creating','ready','stopped','deleting','deleted','failed')), ADD COLUMN diagnostic_code text, ADD COLUMN actor jsonb NOT NULL DEFAULT '{}', ADD COLUMN max_expires_at timestamptz;
ALTER TABLE resource.operations ADD COLUMN request jsonb NOT NULL DEFAULT '{}', ADD COLUMN progress jsonb NOT NULL DEFAULT '{}', ADD COLUMN diagnostic_code text, ADD COLUMN detail text, ADD COLUMN claim_owner text, ADD COLUMN claim_until timestamptz, ADD COLUMN cancel_requested boolean NOT NULL DEFAULT false;
CREATE INDEX resource_pending_operations ON resource.operations(created_at,operation_id) WHERE status IN ('accepted','running');
ALTER TABLE resource.executions ADD COLUMN actor jsonb NOT NULL DEFAULT '{}', ADD COLUMN target jsonb, ADD COLUMN started_at timestamptz, ADD COLUMN finished_at timestamptz, ADD COLUMN diagnostic_code text;
CREATE INDEX execution_queue ON resource.executions(resource_id,created_at,id) WHERE status='queued';
ALTER TABLE resource.terminals ADD COLUMN runtime jsonb, ADD COLUMN last_input_at timestamptz, ADD COLUMN idle_timeout_seconds integer NOT NULL DEFAULT 1800;
ALTER TABLE resource.artifacts ADD COLUMN object_version text, ADD COLUMN state text NOT NULL DEFAULT 'ready' CHECK(state IN ('staging','ready','expired','failed')), ADD COLUMN operation_id uuid REFERENCES resource.operations(operation_id);
CREATE INDEX resource_list_page ON resource.resource_locations(created_at DESC,resource_id DESC);
CREATE INDEX artifacts_page ON resource.artifacts(project_id,created_at DESC,id DESC);
CREATE TABLE resource.activity(resource_id uuid PRIMARY KEY REFERENCES resource.resource_locations(resource_id),last_activity_at timestamptz NOT NULL DEFAULT now(),sequence bigint NOT NULL DEFAULT 1);
CREATE TABLE resource.resource_events(resource_id uuid NOT NULL REFERENCES resource.resource_locations(resource_id),event_id uuid PRIMARY KEY,action text NOT NULL,actor jsonb NOT NULL,created_at timestamptz NOT NULL DEFAULT now());
INSERT INTO resource.billing_settings(version,billing_enabled,effective_from) VALUES(1,false,now()) ON CONFLICT DO NOTHING;
