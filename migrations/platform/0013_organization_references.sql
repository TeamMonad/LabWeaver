-- The experiment domain adds a course organization column with a foreign key to
-- platform.organizations. Foreign keys are created under SET LOCAL ROLE of the
-- owning domain, so the referencing owners need REFERENCES on the platform
-- table, mirroring the grants given for platform.projects.
GRANT REFERENCES(id) ON platform.organizations TO lw_resource_owner,lw_sandbox_owner,lw_workspace_owner,lw_experiment_owner,lw_access_owner;
