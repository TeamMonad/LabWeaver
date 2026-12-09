-- Resource reads a course's concurrency cap from experiment.courses. The grant
-- belongs to the experiment domain, not to a resource-domain migration: domains
-- migrate in order (platform, resource, sandbox, workspace, experiment, access),
-- so resource migrations run before 0001_baseline.sql creates the table. Only the
-- one table Resource reads is granted, not every experiment table.
GRANT USAGE ON SCHEMA experiment TO lw_resource_runtime;
GRANT SELECT ON experiment.courses TO lw_resource_runtime;
