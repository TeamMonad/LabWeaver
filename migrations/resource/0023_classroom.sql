ALTER TABLE resource.resource_locations ADD COLUMN course_id uuid;
CREATE INDEX course_environments ON resource.resource_locations(course_id,owner_id) WHERE course_id IS NOT NULL;
-- Preserve every original field and timestamp. A legacy request has no
-- authenticated operation to resume. Only a fresh authorized request may run.
ALTER TABLE resource.start_queue RENAME TO legacy_start_queue;
ALTER TABLE resource.legacy_start_queue RENAME CONSTRAINT start_queue_pkey TO legacy_start_queue_pkey;
ALTER INDEX resource.start_queue_order RENAME TO legacy_start_queue_order;
ALTER TABLE resource.legacy_start_queue
  ADD COLUMN disposition text NOT NULL DEFAULT 'quarantined_reauthorization_required'
    CHECK (disposition='quarantined_reauthorization_required'),
  ADD COLUMN quarantined_at timestamptz NOT NULL DEFAULT now();
REVOKE INSERT,UPDATE,DELETE ON resource.legacy_start_queue FROM lw_resource_runtime;

CREATE TABLE resource.start_queue (
  resource_id uuid PRIMARY KEY REFERENCES resource.resource_locations(resource_id),
  operation_id uuid NOT NULL UNIQUE REFERENCES resource.operations(operation_id),
  reason text NOT NULL,
  actor jsonb NOT NULL,
  enqueued_at timestamptz(3) NOT NULL DEFAULT now(),
  ticket bigint GENERATED ALWAYS AS IDENTITY,
  admitted_at timestamptz
);
CREATE INDEX start_queue_order ON resource.start_queue(ticket) WHERE admitted_at IS NULL;

-- A claim counts until the same transaction commits a ready location, or the
-- operation terminates without starting. This also covers purge cancellation.
CREATE FUNCTION resource.finish_classroom_start() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog AS $$
BEGIN
  DELETE FROM resource.start_queue WHERE operation_id=NEW.operation_id;
  IF FOUND AND NEW.status='succeeded' THEN
    INSERT INTO resource.activity(resource_id,last_interactive_at) VALUES(NEW.object_id,now())
    ON CONFLICT(resource_id) DO UPDATE SET last_interactive_at=now();
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER finish_classroom_start AFTER UPDATE OF status ON resource.operations
FOR EACH ROW WHEN (NEW.action IN ('start','create') AND NEW.status IN ('failed','cancelled','succeeded'))
EXECUTE FUNCTION resource.finish_classroom_start();

CREATE VIEW resource.classroom_machines AS
SELECT l.owner_id AS workspace_id,l.project_id,l.resource_id,l.lifecycle,
       CASE WHEN q.admitted_at IS NULL THEN q.operation_id END AS waiting_operation_id
FROM resource.resource_locations l LEFT JOIN resource.start_queue q USING(resource_id)
WHERE l.course_id IS NOT NULL AND l.lifecycle<>'deleted';
GRANT USAGE ON SCHEMA resource TO lw_workspace_runtime;
GRANT SELECT ON resource.classroom_machines TO lw_workspace_runtime;
