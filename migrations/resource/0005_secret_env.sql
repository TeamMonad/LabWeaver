-- Write-only container secretEnv. One AEAD payload per resource (associated data =
-- resource ID); names and HMACs live in the spec/intent, never the clear values.
CREATE TABLE resource.secret_env (
    resource_id uuid PRIMARY KEY REFERENCES resource.resource_locations(resource_id),
    key_id text NOT NULL,
    payload bytea NOT NULL,
    created_at timestamptz(3) NOT NULL DEFAULT now()
);
