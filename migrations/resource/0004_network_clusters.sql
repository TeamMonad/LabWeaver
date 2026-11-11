ALTER TABLE resource.clusters ADD COLUMN status text NOT NULL DEFAULT 'unknown' CHECK (status IN ('ready','unknown'));
ALTER TABLE resource.clusters ADD COLUMN status_reason text;
ALTER TABLE resource.clusters ADD COLUMN last_observed_at timestamptz(3);
-- Resource is the only writer. Native Kube-OVN objects remain the applied truth;
-- these rows retain stable topology IDs, relationships and durable delete targets.
CREATE TABLE resource.attached_networks (
    id uuid PRIMARY KEY REFERENCES resource.resource_locations(resource_id),
    project_id uuid NOT NULL REFERENCES platform.projects(id),
    cluster_id uuid NOT NULL REFERENCES resource.clusters(id),
    configuration jsonb NOT NULL,
    revision bigint NOT NULL DEFAULT 1,
    created_at timestamptz(3) NOT NULL DEFAULT now()
);
CREATE TABLE resource.network_interfaces (
    resource_id uuid NOT NULL REFERENCES resource.resource_locations(resource_id),
    name text NOT NULL,
    network_id uuid NOT NULL REFERENCES resource.attached_networks(id),
    address inet,
    PRIMARY KEY(resource_id,name),
    UNIQUE(network_id,address)
);
CREATE TABLE resource.network_links (
    id uuid PRIMARY KEY REFERENCES resource.attached_networks(id),
    endpoints jsonb NOT NULL CHECK(jsonb_array_length(endpoints)=2)
);
CREATE INDEX attached_networks_project_cluster ON resource.attached_networks(project_id,cluster_id);
CREATE INDEX network_interfaces_network ON resource.network_interfaces(network_id);
