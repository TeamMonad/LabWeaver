ALTER TABLE sandbox.profiles ADD COLUMN id uuid NOT NULL DEFAULT ((lpad(to_hex(floor(extract(epoch FROM clock_timestamp())*1000)::bigint),12,'0') || '7' || substr(replace(gen_random_uuid()::text,'-',''),14,3) || '8' || substr(replace(gen_random_uuid()::text,'-',''),18,15))::uuid) UNIQUE;
-- Scenario facts only. Resource IDs are REST bindings, never cross-schema reads.
ALTER TABLE sandbox.sessions
    ADD COLUMN issuer text NOT NULL DEFAULT '',
    ADD COLUMN client_id text NOT NULL DEFAULT '',
    ADD COLUMN binding_consumer text NOT NULL DEFAULT '',
    ADD COLUMN binding_tenant text NOT NULL DEFAULT '',
    ADD COLUMN resource_id uuid,
    ADD COLUMN idle_timeout_seconds integer NOT NULL DEFAULT 1800 CHECK (idle_timeout_seconds > 0),
    ADD COLUMN idle_expires_at timestamptz(3),
    ADD COLUMN deleted_at timestamptz(3),
    ADD COLUMN failure jsonb,
    ADD COLUMN actor jsonb NOT NULL DEFAULT '{}',
    ADD COLUMN cancel_reason text CHECK (cancel_reason IN ('session_deleted','max_lifetime')),
    ADD COLUMN operation_id uuid REFERENCES sandbox.operations(operation_id),
    ADD COLUMN claim_until timestamptz,
    ADD COLUMN claim_id uuid;
UPDATE sandbox.sessions SET idle_expires_at=last_activity_at + idle_timeout_seconds * interval '1 second';
ALTER TABLE sandbox.sessions ALTER COLUMN idle_expires_at SET NOT NULL;
ALTER TABLE sandbox.external_bindings ADD COLUMN consumer_key text NOT NULL DEFAULT '', ADD COLUMN tenant_id text NOT NULL DEFAULT '', ADD COLUMN subject_id text NOT NULL DEFAULT '';
UPDATE sandbox.external_bindings b SET consumer_key=b.scope,tenant_id=COALESCE(s.tenant_id,''),subject_id=s.subject_id FROM sandbox.sessions s WHERE s.id=b.current_sandbox_id;
UPDATE sandbox.external_bindings SET consumer_key=scope WHERE consumer_key='';
ALTER TABLE sandbox.external_bindings DROP CONSTRAINT external_bindings_pkey;
ALTER TABLE sandbox.external_bindings ADD PRIMARY KEY (consumer_key,tenant_id,subject_id,external_session_id);
ALTER TABLE sandbox.external_bindings DROP COLUMN scope;
CREATE TABLE sandbox.concurrency_locks(lock_key text PRIMARY KEY);
CREATE INDEX sessions_subject_active ON sandbox.sessions(binding_consumer,binding_tenant,subject_id) WHERE status <> 'deleted';
CREATE INDEX sessions_work ON sandbox.sessions(status,claim_until) WHERE status IN ('creating','ready','deleting');
CREATE INDEX sessions_pagination ON sandbox.sessions(created_at DESC,id DESC);
CREATE TABLE sandbox.execution_bindings(
    execution_id uuid PRIMARY KEY,
    sandbox_id uuid NOT NULL REFERENCES sandbox.sessions(id),
    request jsonb NOT NULL,
    actor jsonb NOT NULL,
    status text NOT NULL CHECK(status IN ('queued','dispatching','dispatched','failed','cancelled')),
    result jsonb,
    operation_id uuid NOT NULL REFERENCES sandbox.operations(operation_id) DEFERRABLE INITIALLY DEFERRED,
    created_at timestamptz(3) NOT NULL DEFAULT now()
);
CREATE INDEX executions_pending ON sandbox.execution_bindings(sandbox_id,created_at,execution_id) WHERE status='queued';
CREATE FUNCTION sandbox.immutable_profile_version() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog AS $$
BEGIN RAISE EXCEPTION 'profile versions are immutable'; END; $$;
CREATE TRIGGER profile_version_immutable BEFORE UPDATE OR DELETE ON sandbox.profile_versions FOR EACH ROW EXECUTE FUNCTION sandbox.immutable_profile_version();
ALTER TABLE sandbox.operations ADD COLUMN intent jsonb NOT NULL DEFAULT '{}';
ALTER TABLE sandbox.sessions DROP CONSTRAINT sessions_operation_id_fkey;
ALTER TABLE sandbox.sessions ADD CONSTRAINT sessions_operation_id_fkey FOREIGN KEY(operation_id) REFERENCES sandbox.operations(operation_id) DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE sandbox.operations ADD COLUMN scope jsonb;
