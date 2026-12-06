-- M9 resource governance: pools, quota/Credits/reservation requests with temporary
-- grants, classroom reservations, the course start queue, and the activity columns
-- idle auto-stop reads. Platform pool and organization pool account by allocated
-- ceiling; a course pool accounts by what is running and queues starts beyond its cap.
CREATE TABLE resource.pools (
  id uuid PRIMARY KEY,
  kind text NOT NULL CHECK (kind IN ('platform','organization','course')),
  owner_id uuid,
  parent_pool_id uuid REFERENCES resource.pools(id),
  cpu text NOT NULL,
  memory text NOT NULL,
  storage_gib bigint NOT NULL CHECK (storage_gib >= 0),
  gpu text NOT NULL,
  vm_count integer NOT NULL CHECK (vm_count >= 0),
  credits_account_project_id uuid REFERENCES platform.projects(id),
  overcommitted boolean NOT NULL DEFAULT false,
  revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
  created_at timestamptz(3) NOT NULL DEFAULT now(),
  updated_at timestamptz(3) NOT NULL DEFAULT now(),
  CHECK ((kind = 'platform') = (parent_pool_id IS NULL))
);
-- One platform root pool and one pool per organization or course.
CREATE UNIQUE INDEX pools_platform_root ON resource.pools (kind) WHERE kind = 'platform';
CREATE UNIQUE INDEX pools_owner ON resource.pools (kind, owner_id) WHERE owner_id IS NOT NULL;
CREATE INDEX pools_parent ON resource.pools (parent_pool_id);

CREATE TABLE resource.requests (
  id uuid PRIMARY KEY,
  kind text NOT NULL CHECK (kind IN ('quota','credits','reservation')),
  target text NOT NULL CHECK (target IN ('project','course','organization')),
  target_id uuid NOT NULL,
  requested jsonb NOT NULL,
  duration interval,
  reason text NOT NULL CHECK (length(btrim(reason)) > 0),
  status text NOT NULL CHECK (status IN ('pending','approved','rejected','cancelled')),
  routed_to_pool uuid REFERENCES resource.pools(id),
  requested_by text NOT NULL,
  decided_by text,
  decided_at timestamptz(3),
  decision_note text,
  created_at timestamptz(3) NOT NULL DEFAULT now(),
  CHECK ((status = 'pending') = (decided_at IS NULL))
);
CREATE INDEX requests_pending ON resource.requests (status, created_at) WHERE status = 'pending';
CREATE INDEX requests_target ON resource.requests (target, target_id, created_at DESC);

-- A granted request raises a ceiling until it expires; the worker reverts the ceiling
-- and never stops a running resource.
CREATE TABLE resource.temporary_grants (
  id uuid PRIMARY KEY,
  request_id uuid NOT NULL REFERENCES resource.requests(id),
  target text NOT NULL CHECK (target IN ('project','course','organization')),
  target_id uuid NOT NULL,
  delta jsonb NOT NULL,
  expires_at timestamptz(3) NOT NULL,
  reverted_at timestamptz(3),
  created_at timestamptz(3) NOT NULL DEFAULT now(),
  CHECK (expires_at > created_at)
);
CREATE INDEX temporary_grants_due ON resource.temporary_grants (expires_at) WHERE reverted_at IS NULL;
CREATE INDEX temporary_grants_target ON resource.temporary_grants (target, target_id);

CREATE TABLE resource.reservations (
  id uuid PRIMARY KEY,
  course_id uuid NOT NULL,
  request_id uuid REFERENCES resource.requests(id),
  weekday_mask integer NOT NULL CHECK (weekday_mask BETWEEN 1 AND 127),
  start_time time NOT NULL,
  end_time time NOT NULL,
  timezone text NOT NULL DEFAULT 'Asia/Shanghai',
  template_version_id uuid NOT NULL,
  count integer NOT NULL CHECK (count BETWEEN 1 AND 1000),
  node_group text NOT NULL,
  status text NOT NULL CHECK (status IN ('pending','approved','rejected','cancelled','active','completed')),
  revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
  created_at timestamptz(3) NOT NULL DEFAULT now(),
  CHECK (end_time > start_time)
);
CREATE INDEX reservations_course ON resource.reservations (course_id, status);

-- Starts refused by a full course pool wait here; the worker starts them FIFO when
-- capacity is released.
CREATE TABLE resource.start_queue (
  resource_id uuid PRIMARY KEY REFERENCES resource.resource_locations(resource_id),
  reason text NOT NULL,
  actor jsonb NOT NULL,
  enqueued_at timestamptz(3) NOT NULL DEFAULT now()
);
CREATE INDEX start_queue_order ON resource.start_queue (enqueued_at, resource_id);

-- Idle auto-stop needs the last interactive use and the last experiment-network flow
-- separately from the existing generic activity stamp.
ALTER TABLE resource.activity
  ADD COLUMN last_interactive_at timestamptz(3),
  ADD COLUMN last_flow_at timestamptz(3);

-- Image scan results (M10.4): shown, never blocking.
ALTER TABLE resource.images ADD COLUMN scan jsonb;

-- Balance alert threshold per project and the notifications already sent for it, so
-- "below threshold" and "reached zero" each notify once.
CREATE TABLE resource.balance_alerts (
  project_id uuid PRIMARY KEY REFERENCES platform.projects(id),
  threshold numeric(38,6) NOT NULL CHECK (threshold > 0),
  below_notified_at timestamptz(3),
  zero_notified_at timestamptz(3),
  updated_at timestamptz(3) NOT NULL DEFAULT now()
);
