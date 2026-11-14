-- Named, administrator-owned egress policies compiled into each container's
-- CiliumNetworkPolicy. A PATCH bumps revision; the worker recompiles every live
-- resource whose recorded egress_policy_revision is older.
CREATE TABLE resource.egress_policies (
    name text PRIMARY KEY CHECK (name ~ '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$'),
    revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
    mode text NOT NULL CHECK (mode IN ('public','allowlist','none')),
    tcp_ports int[] NOT NULL DEFAULT '{80,443}',
    rules jsonb NOT NULL DEFAULT '[]',
    description text NOT NULL DEFAULT '',
    updated_at timestamptz(3) NOT NULL DEFAULT now()
);
INSERT INTO resource.egress_policies(name,mode,tcp_ports,description) VALUES
    ('public-web','public','{80,443}','Public internet over HTTP and HTTPS'),
    ('offline','none','{}','No internet access');
-- No foreign key: deleted resources keep their historical policy name.
ALTER TABLE resource.resource_locations
    ADD COLUMN egress_policy text,
    ADD COLUMN egress_policy_revision bigint;
CREATE INDEX resource_locations_egress_policy ON resource.resource_locations(egress_policy)
    WHERE egress_policy IS NOT NULL AND lifecycle <> 'deleted';
