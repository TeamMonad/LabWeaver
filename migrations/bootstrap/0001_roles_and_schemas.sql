-- Provisioner only. Passwords are injected separately; no runtime identity owns DDL.
SET createrole_self_grant = '';
REVOKE CREATE ON SCHEMA public FROM PUBLIC;
DO $bootstrap$
DECLARE
    domain text;
    role_name text;
    suffix text;
    expected_login boolean;
BEGIN
    FOREACH domain IN ARRAY ARRAY['platform','resource','sandbox','workspace','experiment','access'] LOOP
        FOREACH suffix IN ARRAY ARRAY['owner','migration','runtime'] LOOP
            role_name := 'lw_' || domain || '_' || suffix;
            expected_login := suffix <> 'owner';
            IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname=role_name) THEN
                EXECUTE format('CREATE ROLE %I NOLOGIN NOSUPERUSER NOINHERIT NOCREATEROLE NOCREATEDB NOREPLICATION NOBYPASSRLS',role_name);
                IF expected_login THEN EXECUTE format('ALTER ROLE %I LOGIN',role_name); END IF;
            ELSIF EXISTS (SELECT 1 FROM pg_roles WHERE rolname=role_name AND (rolsuper OR rolinherit OR rolcreaterole OR rolcreatedb OR rolreplication OR rolbypassrls OR rolcanlogin<>expected_login)) THEN
                RAISE EXCEPTION 'v3 role attributes mismatch: %',role_name;
            END IF;
        END LOOP;
        EXECUTE format('GRANT %I TO %I WITH INHERIT FALSE, SET TRUE', 'lw_'||domain||'_owner', 'lw_'||domain||'_migration');
        EXECUTE format('CREATE SCHEMA IF NOT EXISTS %I AUTHORIZATION %I',domain,'lw_'||domain||'_owner');
        IF NOT EXISTS (SELECT 1 FROM pg_namespace n JOIN pg_roles r ON r.oid=n.nspowner WHERE n.nspname=domain AND r.rolname='lw_'||domain||'_owner') THEN
            RAISE EXCEPTION 'v3 schema owner mismatch: %',domain;
        END IF;
        EXECUTE format('REVOKE ALL ON SCHEMA %I FROM PUBLIC',domain);
        EXECUTE format('GRANT USAGE ON SCHEMA %I TO %I,%I',domain,'lw_'||domain||'_runtime','lw_'||domain||'_migration');
        EXECUTE format('ALTER ROLE %I SET search_path=%I,pg_catalog','lw_'||domain||'_runtime',domain);
        EXECUTE format('ALTER ROLE %I SET search_path=%I,pg_catalog','lw_'||domain||'_migration',domain);
        EXECUTE format('ALTER DEFAULT PRIVILEGES FOR ROLE %I IN SCHEMA %I GRANT SELECT,INSERT,UPDATE,DELETE ON TABLES TO %I','lw_'||domain||'_owner',domain,'lw_'||domain||'_runtime');
        EXECUTE format('CREATE TABLE IF NOT EXISTS %I.schema_migrations(migration_id bigint PRIMARY KEY,filename text NOT NULL,sha256 text NOT NULL,outcome text NOT NULL CHECK(outcome=''applied''),executor_identity text NOT NULL,release_id text NOT NULL,catalog_sha256 text NOT NULL,applied_at timestamptz NOT NULL DEFAULT now())',domain);
        EXECUTE format('ALTER TABLE %I.schema_migrations OWNER TO %I',domain,'lw_'||domain||'_migration');
        EXECUTE format('GRANT SELECT ON %I.schema_migrations TO %I',domain,'lw_'||domain||'_runtime');
        IF EXISTS (
            SELECT 1 FROM pg_auth_members m JOIN pg_roles parent ON parent.oid=m.roleid JOIN pg_roles child ON child.oid=m.member
            WHERE child.rolname IN ('lw_'||domain||'_owner','lw_'||domain||'_migration','lw_'||domain||'_runtime')
              AND NOT (child.rolname='lw_'||domain||'_migration' AND parent.rolname='lw_'||domain||'_owner' AND m.set_option AND NOT m.inherit_option AND NOT m.admin_option)
        ) THEN RAISE EXCEPTION 'v3 role membership mismatch: %',domain; END IF;
        IF domain <> 'access' THEN
        EXECUTE format('CREATE TABLE IF NOT EXISTS %I.operations(operation_id uuid PRIMARY KEY,project_id uuid,actor text NOT NULL,client_id text NOT NULL,object_id uuid NOT NULL,action text NOT NULL,status text NOT NULL CHECK(status IN (''accepted'',''running'',''succeeded'',''failed'',''cancelled'')),result jsonb,sync_pending boolean NOT NULL DEFAULT true,created_at timestamptz(3) NOT NULL DEFAULT now(),updated_at timestamptz(3) NOT NULL DEFAULT now())',domain);
        EXECUTE format('ALTER TABLE %I.operations ADD COLUMN IF NOT EXISTS actor_issuer text NOT NULL DEFAULT ''''',domain);
        EXECUTE format('ALTER TABLE %I.operations OWNER TO %I',domain,'lw_'||domain||'_owner');
        EXECUTE format('GRANT SELECT,INSERT,UPDATE,DELETE ON %I.operations TO %I',domain,'lw_'||domain||'_runtime');
        EXECUTE format('CREATE TABLE IF NOT EXISTS %I.mutation_receipts(scope text NOT NULL,operation text NOT NULL,idempotency_key text NOT NULL,request_sha256 text NOT NULL CHECK(request_sha256 ~ ''^[0-9a-f]{64}$''),response jsonb,object_id uuid,operation_id uuid REFERENCES %I.operations(operation_id) DEFERRABLE INITIALLY DEFERRED,created_at timestamptz NOT NULL DEFAULT now(),object_deleted_at timestamptz,PRIMARY KEY(scope,operation,idempotency_key))',domain,domain);
        EXECUTE format('ALTER TABLE %I.mutation_receipts OWNER TO %I',domain,'lw_'||domain||'_owner');
        EXECUTE format('GRANT SELECT,INSERT,UPDATE,DELETE ON %I.mutation_receipts TO %I',domain,'lw_'||domain||'_runtime');
        EXECUTE format($sql$CREATE OR REPLACE FUNCTION %I.check_mutation_receipt() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog AS $body$
            BEGIN
                IF TG_OP='DELETE' THEN
                    IF OLD.object_deleted_at IS NULL OR OLD.object_deleted_at + interval '7 days' > now() THEN RAISE EXCEPTION 'active mutation receipt or retention not elapsed'; END IF;
                    RETURN OLD;
                END IF;
                IF EXISTS(SELECT 1 FROM %I.mutation_receipts WHERE scope=NEW.scope AND operation=NEW.operation AND idempotency_key=NEW.idempotency_key AND (response IS NULL OR object_id IS NULL OR operation_id IS NULL)) THEN RAISE EXCEPTION 'mutation response and operation must commit atomically'; END IF;
                RETURN NEW;
            END; $body$$sql$,domain,domain);
        EXECUTE format('ALTER FUNCTION %I.check_mutation_receipt() OWNER TO %I',domain,'lw_'||domain||'_owner');
        IF NOT EXISTS(SELECT 1 FROM pg_trigger t JOIN pg_class c ON c.oid=t.tgrelid JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname=domain AND t.tgname='mutation_receipt_complete') THEN
            EXECUTE format('CREATE CONSTRAINT TRIGGER mutation_receipt_complete AFTER INSERT OR UPDATE ON %I.mutation_receipts DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION %I.check_mutation_receipt()',domain,domain);
            EXECUTE format('CREATE TRIGGER mutation_receipt_retention BEFORE DELETE ON %I.mutation_receipts FOR EACH ROW EXECUTE FUNCTION %I.check_mutation_receipt()',domain,domain);
        END IF;
        END IF;
    END LOOP;
    IF NOT EXISTS(SELECT 1 FROM pg_roles WHERE rolname='lw_release_coordinator') THEN
        CREATE ROLE lw_release_coordinator LOGIN NOSUPERUSER NOINHERIT NOCREATEROLE NOCREATEDB NOREPLICATION NOBYPASSRLS;
    END IF;
END; $bootstrap$;
CREATE SCHEMA IF NOT EXISTS platform_meta AUTHORIZATION lw_release_coordinator;
REVOKE ALL ON SCHEMA platform_meta FROM PUBLIC;
ALTER ROLE lw_release_coordinator SET search_path=platform_meta,pg_catalog;
CREATE TABLE IF NOT EXISTS platform_meta.release_attempts(
    attempt_id text PRIMARY KEY,release_id text NOT NULL,catalog_sha256 text NOT NULL,
    git_commit text NOT NULL,build_digest text NOT NULL,job_id text NOT NULL,
    state text NOT NULL CHECK(state IN ('running','succeeded','failed')),current_domain text,
    diagnostic text,report_sha256 text,started_at timestamptz NOT NULL DEFAULT now(),finished_at timestamptz,resolved_at timestamptz
);
ALTER TABLE platform_meta.release_attempts OWNER TO lw_release_coordinator;
