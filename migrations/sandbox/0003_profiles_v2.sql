-- Profile v2: a Resource-validated catalog image plus runtime options (sudo, dockerMode,
-- gpu, nodeGroup, egressPolicy) replace pinned imageDigest/runtimeClass/egressExtra.
-- Old rows are V0 verification data. Sessions snapshot their profile, so plan M7.1 resets
-- them first; refuse to strand any session on the old snapshot shape.
DO $$ BEGIN
    IF EXISTS (SELECT 1 FROM sandbox.sessions) THEN
        RAISE EXCEPTION 'sandbox profiles v2 requires sandbox.sessions to be reset first (plan M7.1)';
    END IF;
END $$;
-- TRUNCATE bypasses the row-level immutability trigger; builtins are re-seeded at startup.
TRUNCATE sandbox.profile_versions, sandbox.profiles;
ALTER TABLE sandbox.profiles ALTER COLUMN id DROP DEFAULT;
ALTER TABLE sandbox.profile_versions ADD CONSTRAINT profile_snapshot_v2
    CHECK (snapshot ? 'imageId' AND snapshot ? 'egressPolicy' AND NOT snapshot ? 'imageDigest' AND NOT snapshot ? 'runtimeClass');
