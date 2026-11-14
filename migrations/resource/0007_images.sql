-- Image catalog (M3.7). project_id NULL = global image. Builtin images are seeded by
-- the worker from deployment settings, one row per builtin name.
CREATE TABLE resource.images (
    id uuid PRIMARY KEY,
    name text NOT NULL CHECK (length(name) BETWEEN 1 AND 128),
    kind text NOT NULL CHECK (kind IN ('container','vm_disk')),
    source jsonb NOT NULL,
    project_id uuid REFERENCES platform.projects(id),
    digest text,
    data_source jsonb,
    status text NOT NULL CHECK (status IN ('importing','verifying','ready','failed','disabled')),
    capabilities jsonb,
    size_bytes bigint CHECK (size_bytes IS NULL OR size_bytes >= 0),
    failure jsonb,
    created_by jsonb NOT NULL,
    created_at timestamptz(3) NOT NULL DEFAULT now(),
    revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0)
);
CREATE UNIQUE INDEX images_builtin_name ON resource.images ((source->'builtin'->>'name'))
    WHERE source ? 'builtin';
CREATE INDEX images_visible ON resource.images(project_id, status);
-- Worker-owned import progress (staged object versions, Job/Pod/DataVolume names);
-- presigned URLs are never stored here.
ALTER TABLE resource.images
    ADD COLUMN import_state jsonb NOT NULL DEFAULT '{}'::jsonb,
    ADD COLUMN updated_at timestamptz(3) NOT NULL DEFAULT now();
