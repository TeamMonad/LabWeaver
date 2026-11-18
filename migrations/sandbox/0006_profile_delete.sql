-- Profile deletion is a soft delete: profile_versions are immutable (profile_version_immutable)
-- and session snapshots keep naming the profile. A deleted name is never reused or re-seeded.
ALTER TABLE sandbox.profiles ADD COLUMN deleted_at timestamptz(3);
-- Resource refuses to delete an egress policy that a live profile's current revision names.
CREATE VIEW sandbox.egress_policy_references AS
SELECT p.name AS profile_name, v.snapshot->>'egressPolicy' AS egress_policy
FROM sandbox.profiles p
JOIN sandbox.profile_versions v ON v.name=p.name AND v.revision=p.current_revision
WHERE p.deleted_at IS NULL;
GRANT USAGE ON SCHEMA sandbox TO lw_resource_runtime;
GRANT SELECT ON sandbox.egress_policy_references TO lw_resource_runtime;
