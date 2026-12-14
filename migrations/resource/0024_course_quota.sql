-- No backfill: the default reservation and temporary quota grants are not
-- administrator authorization to provision other projects.
CREATE TABLE resource.course_limit_approvals (
    course_id uuid PRIMARY KEY,
    payer_id uuid NOT NULL UNIQUE REFERENCES resource.project_limits(project_id),
    approved_revision bigint NOT NULL,
    cpu text NOT NULL, memory text NOT NULL,
    storage_gib integer NOT NULL CHECK(storage_gib>=0),
    vm_count integer NOT NULL CHECK(vm_count>=0),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE resource.course_execution_reservations (
    id uuid PRIMARY KEY,
    project_id uuid NOT NULL REFERENCES platform.projects(id),
    course_id uuid NOT NULL,
    pool_id uuid NOT NULL,
    payer_id uuid NOT NULL,
    cpu text NOT NULL, memory text NOT NULL,
    storage_gib integer NOT NULL CHECK(storage_gib>=0),
    vm_count integer NOT NULL CHECK(vm_count>=0),
    gpu integer NOT NULL CHECK(gpu>=0),
    reserved_at timestamptz NOT NULL DEFAULT now(),
    apply_token uuid DEFAULT gen_random_uuid(),
    released_at timestamptz
);
CREATE UNIQUE INDEX course_execution_project ON resource.course_execution_reservations(project_id) WHERE released_at IS NULL;
CREATE INDEX course_execution_pool ON resource.course_execution_reservations(pool_id) WHERE released_at IS NULL;
