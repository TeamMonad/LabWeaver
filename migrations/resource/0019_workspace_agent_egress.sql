-- Native pi reaches the platform model endpoint through a declared egress rule.
-- Public keeps its internet-wide rule; the extra platformModelEndpoint entry is
-- compiled to the endpoint's /32 by the Resource worker from settings.modelEndpoints.
INSERT INTO resource.egress_policies(name,mode,tcp_ports,rules,description) VALUES
    ('workspace-agent','public','{80,443}',
     '[{"platformModelEndpoint":"qengine","ports":[8080]}]',
     'Public internet plus the platform model endpoint for Workspace agents');
