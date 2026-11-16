-- Explicit project deletion keeps the row: resource tombstones, usage, charges
-- and credit entries reference platform.projects(id) as immutable history.
-- deleted_at makes the project absent to every Supervisor path (404, unlisted,
-- no access, disabled billing binding); memberships are removed at deletion.
-- Project names were never unique, so a deleted project's name is reusable
-- immediately; the row keeps its last name only as history.
ALTER TABLE platform.projects ADD COLUMN deleted_at timestamptz(3);
DROP INDEX platform.projects_keyset;
CREATE INDEX projects_keyset ON platform.projects(created_at DESC,id DESC) WHERE deleted_at IS NULL;
