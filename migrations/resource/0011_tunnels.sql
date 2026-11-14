-- One-use, 30 second, actor-bound SSH tunnel tickets. Only the SHA256 is stored.
CREATE TABLE resource.tunnels (
    id uuid PRIMARY KEY,
    resource_id uuid NOT NULL REFERENCES resource.resource_locations(resource_id),
    port integer NOT NULL CHECK (port BETWEEN 1 AND 65535),
    actor jsonb NOT NULL,
    ticket_sha256 text NOT NULL CHECK (ticket_sha256 ~ '^[0-9a-f]{64}$'),
    expires_at timestamptz(3) NOT NULL,
    consumed_at timestamptz(3),
    created_at timestamptz(3) NOT NULL DEFAULT now()
);
CREATE INDEX tunnels_resource ON resource.tunnels(resource_id);
