-- Audited administrator operations on cluster-wide objects (node group, GPU mode).
CREATE TABLE resource.admin_operations (
    id uuid PRIMARY KEY,
    kind text NOT NULL,
    target text NOT NULL,
    actor jsonb NOT NULL,
    body jsonb NOT NULL,
    status text NOT NULL CHECK (status IN ('succeeded','failed')),
    failure jsonb,
    created_at timestamptz(3) NOT NULL DEFAULT now()
);
CREATE INDEX admin_operations_target ON resource.admin_operations(kind, target, created_at);
