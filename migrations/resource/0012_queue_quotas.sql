-- Kueue nominal quota per node group (M5.2). The stage leader converges one
-- ResourceFlavor lw-<stage>-<group> per row and ClusterQueue lw-<stage>-tasks.
-- ephemeral_storage is covered because project LimitRanges default every
-- container's ephemeral-storage request and Kueue blocks undeclared resources.
CREATE TABLE resource.queue_quotas (
  node_group text PRIMARY KEY CHECK (node_group ~ '^[a-z0-9]([a-z0-9-]{0,30}[a-z0-9])?$'),
  cpu text NOT NULL,
  memory text NOT NULL,
  ephemeral_storage text NOT NULL,
  gpu integer NOT NULL DEFAULT 0 CHECK (gpu BETWEEN 0 AND 64),
  gpu_shared integer NOT NULL DEFAULT 0 CHECK (gpu_shared BETWEEN 0 AND 1024),
  revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
  provisioned_revision bigint NOT NULL DEFAULT 0,
  updated_at timestamptz(3) NOT NULL DEFAULT now()
);
INSERT INTO resource.queue_quotas(node_group,cpu,memory,ephemeral_storage,gpu,gpu_shared) VALUES ('general','16','64Gi','100Gi',0,0);
