-- Supervisor validates consumer defaultClusterId against registered clusters
-- through this narrow view; it never reads cluster credentials or endpoints.
CREATE VIEW resource.cluster_catalog AS SELECT id,name,status FROM resource.clusters;
GRANT SELECT ON resource.cluster_catalog TO lw_platform_runtime;
