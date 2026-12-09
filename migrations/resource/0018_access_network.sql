-- M10 experiment access network (Kube-OVN per-project /27 + Headscale tailnet).
-- A project gets one /27 out of the stage access block (the block's first /27 is
-- the routing subnet created by bootstrap); resources owned by workspace or
-- experiment take one address from it. Tailnet nodes are the user devices seen by
-- Headscale, and tailnet flows are the NEW conntrack entries from the tailnet
-- prefix into the stage block, retained for 365 days in monthly partitions.
CREATE TABLE resource.access_subnets (
  project_id uuid PRIMARY KEY REFERENCES platform.projects(id) ON DELETE CASCADE,
  cidr cidr NOT NULL UNIQUE,
  allocated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE resource.access_addresses (
  resource_id uuid PRIMARY KEY REFERENCES resource.resource_locations(resource_id) ON DELETE CASCADE,
  project_id uuid NOT NULL REFERENCES platform.projects(id) ON DELETE CASCADE,
  ip inet NOT NULL UNIQUE,
  dns_name text NOT NULL,
  allocated_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX access_addresses_project ON resource.access_addresses (project_id);

CREATE TABLE resource.tailnet_nodes (
  node_id text PRIMARY KEY,
  ip inet NOT NULL,
  issuer text NOT NULL,
  subject text NOT NULL,
  hostname text NOT NULL,
  first_seen timestamptz NOT NULL DEFAULT now(),
  last_seen timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX tailnet_nodes_subject ON resource.tailnet_nodes (issuer, subject);

-- The tailnet loop resolves project DNS labels and subject usernames from the
-- Supervisor access snapshot without duplicating its own copy of the data.
ALTER TABLE resource.access_projects ADD COLUMN dns_label text;
ALTER TABLE resource.access_subjects ADD COLUMN username text;

CREATE TABLE resource.tailnet_flows (
  id uuid NOT NULL DEFAULT gen_random_uuid(),
  at timestamptz NOT NULL,
  src_ip inet NOT NULL,
  node_id text,
  subject text,
  dst_ip inet NOT NULL,
  dst_port integer NOT NULL,
  proto text NOT NULL,
  resource_id uuid,
  project_id uuid,
  PRIMARY KEY (id, at)
) PARTITION BY RANGE (at);
CREATE INDEX tailnet_flows_src ON resource.tailnet_flows (src_ip, at DESC);
CREATE INDEX tailnet_flows_resource ON resource.tailnet_flows (resource_id, at DESC) WHERE resource_id IS NOT NULL;

-- Monthly partitions; the worker creates future months and drops months older
-- than 365 days through the two owner-defined functions below.
CREATE FUNCTION resource.ensure_tailnet_flow_partitions(months_ahead integer) RETURNS integer
 LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog AS $$
DECLARE
 -- Late access-audit batches may arrive after the month boundary.
 month date := (date_trunc('month', now() AT TIME ZONE 'UTC') - interval '1 month')::date;
 created integer := 0;
 name text;
BEGIN
 IF months_ahead NOT BETWEEN 0 AND 24 THEN RAISE EXCEPTION 'months_ahead out of range'; END IF;
 FOR i IN 0..months_ahead+1 LOOP
  name := format('tailnet_flows_y%sm%s', to_char(month,'YYYY'), to_char(month,'MM'));
  IF to_regclass('resource.'||name) IS NULL THEN
   EXECUTE format('CREATE TABLE resource.%I PARTITION OF resource.tailnet_flows FOR VALUES FROM (%L) TO (%L)',
    name, (month::timestamp AT TIME ZONE 'UTC'), ((month + interval '1 month')::timestamp AT TIME ZONE 'UTC'));
   created := created + 1;
  END IF;
  month := (month + interval '1 month')::date;
 END LOOP;
 RETURN created;
END $$;
CREATE FUNCTION resource.drop_tailnet_flow_partitions(retain_days integer) RETURNS integer
 LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog AS $$
DECLARE
 part record;
 dropped integer := 0;
BEGIN
 IF retain_days < 365 THEN RAISE EXCEPTION 'tailnet flow retention below 365 days'; END IF;
 FOR part IN
  SELECT c.relname, (regexp_match(c.relname,'^tailnet_flows_y(\d{4})m(\d{2})$')) AS ym
  FROM pg_inherits i JOIN pg_class c ON c.oid=i.inhrelid JOIN pg_class p ON p.oid=i.inhparent
  JOIN pg_namespace n ON n.oid=p.relnamespace WHERE n.nspname='resource' AND p.relname='tailnet_flows'
 LOOP
  IF part.ym IS NOT NULL
     AND (make_date(part.ym[1]::int, part.ym[2]::int, 1) + interval '1 month') <= (now() - make_interval(days => retain_days)) THEN
   EXECUTE format('DROP TABLE resource.%I', part.relname);
   dropped := dropped + 1;
  END IF;
 END LOOP;
 RETURN dropped;
END $$;
REVOKE ALL ON FUNCTION resource.ensure_tailnet_flow_partitions(integer), resource.drop_tailnet_flow_partitions(integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION resource.ensure_tailnet_flow_partitions(integer), resource.drop_tailnet_flow_partitions(integer) TO lw_resource_runtime;
SELECT resource.ensure_tailnet_flow_partitions(2);
