-- Project members delete published artifacts (DELETE /api/v1/artifacts/{artifactId}).
-- A deleted row stays as history for its operation and receipt; it is absent from
-- reads and from resource.project_references (which counts only staging/ready), and
-- keeps object_version until the S3 object is gone so the worker can retry removal.
ALTER TABLE resource.artifacts DROP CONSTRAINT artifacts_state_check,
    ADD CONSTRAINT artifacts_state_check CHECK(state IN ('staging','ready','expired','failed','deleted'));
