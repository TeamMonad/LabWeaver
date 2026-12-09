-- Resource reads the course idle window from the shared site settings. The schema
-- grant already exists in 0004_deleted_projects.sql; this adds only the table
-- privilege, not SELECT on every platform table.
GRANT SELECT ON platform.site_settings TO lw_resource_runtime;
