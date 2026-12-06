-- M8 consent, notifications, email outbox, announcements, audit and the access revision.
CREATE TABLE platform.policy_documents (
 kind text NOT NULL CHECK(kind IN ('terms','privacy')),
 version integer NOT NULL CHECK(version>0),
 body text NOT NULL CHECK(length(btrim(body)) BETWEEN 1 AND 200000),
 published_at timestamptz(3) NOT NULL DEFAULT now(), published_by text NOT NULL,
 PRIMARY KEY(kind,version)
);
CREATE TABLE platform.policy_acceptances (
 issuer text NOT NULL, subject text NOT NULL, kind text NOT NULL, version integer NOT NULL,
 accepted_at timestamptz(3) NOT NULL DEFAULT now(),
 PRIMARY KEY(issuer,subject,kind,version),
 FOREIGN KEY(kind,version) REFERENCES platform.policy_documents(kind,version)
);
CREATE TABLE platform.notifications (
 id uuid PRIMARY KEY, issuer text NOT NULL, subject text NOT NULL,
 kind text NOT NULL CHECK(kind ~ '^[a-z][a-z0-9_.]{0,63}$'),
 title text NOT NULL CHECK(length(btrim(title)) BETWEEN 1 AND 200),
 body text NOT NULL CHECK(length(body)<=10000),
 link text CHECK(link IS NULL OR (length(link)<=2048 AND link LIKE '/%')),
 dedupe_key text NOT NULL UNIQUE CHECK(length(dedupe_key) BETWEEN 1 AND 512),
 created_at timestamptz(3) NOT NULL DEFAULT now(), read_at timestamptz(3)
);
CREATE INDEX notifications_recipient ON platform.notifications(issuer,subject,created_at DESC,id DESC);
CREATE INDEX notifications_unread ON platform.notifications(issuer,subject) WHERE read_at IS NULL;
-- Rows exist only when SMTP is configured; the worker retries with exponential backoff.
CREATE TABLE platform.email_outbox (
 notification_id uuid PRIMARY KEY REFERENCES platform.notifications(id) ON DELETE CASCADE,
 status text NOT NULL DEFAULT 'pending' CHECK(status IN ('pending','sent','failed')),
 attempts integer NOT NULL DEFAULT 0 CHECK(attempts BETWEEN 0 AND 10),
 next_attempt_at timestamptz NOT NULL DEFAULT now(), last_error text,
 lease_token uuid, lease_until timestamptz
);
CREATE INDEX email_outbox_pending ON platform.email_outbox(next_attempt_at) WHERE status='pending';
CREATE TABLE platform.announcements (
 id uuid PRIMARY KEY,
 title text NOT NULL CHECK(length(btrim(title)) BETWEEN 1 AND 200),
 body text NOT NULL CHECK(length(btrim(body)) BETWEEN 1 AND 10000),
 starts_at timestamptz(3) NOT NULL, ends_at timestamptz(3) NOT NULL,
 disruptive boolean NOT NULL DEFAULT false,
 emergency_reason text CHECK(emergency_reason IS NULL OR length(btrim(emergency_reason)) BETWEEN 1 AND 2000),
 created_by text NOT NULL, created_at timestamptz(3) NOT NULL DEFAULT now(), withdrawn_at timestamptz(3),
 CHECK(ends_at>starts_at)
);
CREATE INDEX announcements_window ON platform.announcements(ends_at,starts_at);
-- Monthly partitions; the Supervisor worker creates future months and drops
-- months older than 365 days through the two owner-defined functions below.
CREATE TABLE platform.audit_events (
 id uuid NOT NULL, at timestamptz(3) NOT NULL,
 actor_issuer text NOT NULL, actor_subject text NOT NULL,
 actor_kind text NOT NULL CHECK(actor_kind IN ('user','org_admin','platform_admin','service')),
 client_id text, client_ip inet,
 kind text NOT NULL CHECK(kind ~ '^[a-z][a-z0-9_.]{0,63}$'),
 project_id uuid, object text CHECK(length(object)<=512), detail jsonb NOT NULL DEFAULT '{}'::jsonb,
 PRIMARY KEY(id,at)
) PARTITION BY RANGE(at);
CREATE INDEX audit_events_keyset ON platform.audit_events(at DESC,id DESC);
CREATE INDEX audit_events_project ON platform.audit_events(project_id,at DESC) WHERE project_id IS NOT NULL;
CREATE FUNCTION platform.ensure_audit_partitions(months_ahead integer) RETURNS integer
 LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog AS $$
DECLARE
 -- The previous month too: late gateway retries and the first event pull may predate this month.
 month date := (date_trunc('month', now() AT TIME ZONE 'UTC') - interval '1 month')::date;
 created integer := 0;
 name text;
BEGIN
 IF months_ahead NOT BETWEEN 0 AND 24 THEN RAISE EXCEPTION 'months_ahead out of range'; END IF;
 FOR i IN 0..months_ahead+1 LOOP
  name := format('audit_events_y%sm%s', to_char(month,'YYYY'), to_char(month,'MM'));
  IF to_regclass('platform.'||name) IS NULL THEN
   EXECUTE format('CREATE TABLE platform.%I PARTITION OF platform.audit_events FOR VALUES FROM (%L) TO (%L)',
    name, (month::timestamp AT TIME ZONE 'UTC'), ((month + interval '1 month')::timestamp AT TIME ZONE 'UTC'));
   created := created + 1;
  END IF;
  month := (month + interval '1 month')::date;
 END LOOP;
 RETURN created;
END $$;
CREATE FUNCTION platform.drop_audit_partitions(retain_days integer) RETURNS integer
 LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog AS $$
DECLARE
 part record;
 dropped integer := 0;
BEGIN
 IF retain_days < 365 THEN RAISE EXCEPTION 'audit retention below 365 days'; END IF;
 FOR part IN
  SELECT c.relname, (regexp_match(c.relname,'^audit_events_y(\d{4})m(\d{2})$')) AS ym
  FROM pg_inherits i JOIN pg_class c ON c.oid=i.inhrelid JOIN pg_class p ON p.oid=i.inhparent
  JOIN pg_namespace n ON n.oid=p.relnamespace WHERE n.nspname='platform' AND p.relname='audit_events'
 LOOP
  IF part.ym IS NOT NULL
     AND (make_date(part.ym[1]::int, part.ym[2]::int, 1) + interval '1 month') <= (now() - make_interval(days => retain_days)) THEN
   EXECUTE format('DROP TABLE platform.%I', part.relname);
   dropped := dropped + 1;
  END IF;
 END LOOP;
 RETURN dropped;
END $$;
REVOKE ALL ON FUNCTION platform.ensure_audit_partitions(integer), platform.drop_audit_partitions(integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION platform.ensure_audit_partitions(integer), platform.drop_audit_partitions(integer) TO lw_platform_runtime;
SELECT platform.ensure_audit_partitions(2);
CREATE INDEX user_operations_retention ON platform.user_operations(created_at);
-- Background cursors (for example the Keycloak event time cursor).
CREATE TABLE platform.worker_cursors (name text PRIMARY KEY, value bigint NOT NULL, updated_at timestamptz NOT NULL DEFAULT now());
-- Global access revision. Every change to memberships, project placement,
-- organization structure/admins, SSH keys or account status increments it in
-- the same transaction (row lock serializes writers, so revisions commit in order).
CREATE TABLE platform.access_state (id boolean PRIMARY KEY DEFAULT true CHECK(id), revision bigint NOT NULL CHECK(revision>=0));
INSERT INTO platform.access_state(id,revision) VALUES(true,0);
CREATE TABLE platform.access_changes (
 revision bigint PRIMARY KEY,
 scope text NOT NULL CHECK(scope IN ('project','organization','subject')),
 project_id uuid, org_id uuid, issuer text, subject text,
 created_at timestamptz NOT NULL DEFAULT now(),
 CHECK((scope='project') = (project_id IS NOT NULL)),
 CHECK((scope='organization') = (org_id IS NOT NULL)),
 CHECK((scope='subject') = (issuer IS NOT NULL AND subject IS NOT NULL))
);
CREATE FUNCTION platform.record_access_change() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog AS $$
DECLARE
 row_value jsonb := to_jsonb(COALESCE(NEW, OLD));
 next bigint;
BEGIN
 UPDATE platform.access_state SET revision=revision+1 WHERE id RETURNING revision INTO next;
 IF TG_TABLE_NAME='memberships' THEN
  INSERT INTO platform.access_changes(revision,scope,project_id) VALUES(next,'project',(row_value->>'project_id')::uuid);
 ELSIF TG_TABLE_NAME='projects' THEN
  INSERT INTO platform.access_changes(revision,scope,project_id) VALUES(next,'project',(row_value->>'id')::uuid);
 ELSIF TG_TABLE_NAME='organization_admins' THEN
  INSERT INTO platform.access_changes(revision,scope,org_id) VALUES(next,'organization',(row_value->>'org_id')::uuid);
 ELSIF TG_TABLE_NAME='organizations' THEN
  INSERT INTO platform.access_changes(revision,scope,org_id) VALUES(next,'organization',(row_value->>'id')::uuid);
 ELSIF TG_TABLE_NAME='ssh_keys' THEN
  INSERT INTO platform.access_changes(revision,scope,issuer,subject) VALUES(next,'subject',row_value->>'issuer',row_value->>'subject');
 ELSIF TG_TABLE_NAME='accounts' THEN
  IF row_value->>'subject' IS NOT NULL THEN
   INSERT INTO platform.access_changes(revision,scope,issuer,subject) VALUES(next,'subject',row_value->>'issuer',row_value->>'subject');
  END IF;
 END IF;
 RETURN NULL;
END $$;
CREATE TRIGGER memberships_access AFTER INSERT OR UPDATE OR DELETE ON platform.memberships FOR EACH ROW EXECUTE FUNCTION platform.record_access_change();
CREATE TRIGGER projects_access AFTER INSERT OR DELETE OR UPDATE OF organization_id,deleted_at ON platform.projects FOR EACH ROW EXECUTE FUNCTION platform.record_access_change();
CREATE TRIGGER organization_admins_access AFTER INSERT OR UPDATE OR DELETE ON platform.organization_admins FOR EACH ROW EXECUTE FUNCTION platform.record_access_change();
CREATE TRIGGER organizations_access AFTER INSERT OR DELETE OR UPDATE OF parent_id ON platform.organizations FOR EACH ROW EXECUTE FUNCTION platform.record_access_change();
CREATE TRIGGER ssh_keys_access AFTER INSERT OR UPDATE OR DELETE ON platform.ssh_keys FOR EACH ROW EXECUTE FUNCTION platform.record_access_change();
CREATE TRIGGER accounts_access AFTER INSERT OR DELETE OR UPDATE OF status,subject ON platform.accounts FOR EACH ROW EXECUTE FUNCTION platform.record_access_change();
