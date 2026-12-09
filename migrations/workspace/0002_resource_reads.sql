-- Resource sizes classroom reservation holds from the template a reservation
-- points at. The workspace domain migrates after resource, so these grants run
-- once template_versions exists; Resource only ever reads.
GRANT USAGE ON SCHEMA workspace TO lw_resource_runtime;
GRANT SELECT ON workspace.template_versions TO lw_resource_runtime;
