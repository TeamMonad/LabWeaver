-- M8 accounts, organizations, project placement, SSH keys, feedback and site settings.
-- Accounts mirror realm users by (issuer, subject). Rows created by administrators
-- exist before Keycloak assigns the subject, so subject is NULL while provisioning.
CREATE TABLE platform.accounts (
 id uuid PRIMARY KEY,
 issuer text NOT NULL CHECK(length(issuer) BETWEEN 1 AND 2048),
 subject text CHECK(subject IS NULL OR length(subject) BETWEEN 1 AND 2048),
 username text NOT NULL CHECK(length(username) BETWEEN 1 AND 255),
 display_name text NOT NULL DEFAULT '' CHECK(length(display_name)<=255),
 email text CHECK(email IS NULL OR length(email) BETWEEN 3 AND 320),
 status text NOT NULL CHECK(status IN ('provisioning','active','disabled')),
 teacher boolean NOT NULL DEFAULT false,
 disabled_at timestamptz(3), retain_until timestamptz(3), last_login_at timestamptz(3),
 created_by text NOT NULL, revision bigint NOT NULL DEFAULT 1 CHECK(revision>0),
 created_at timestamptz(3) NOT NULL DEFAULT now(), updated_at timestamptz(3) NOT NULL DEFAULT now(),
 CHECK((status='provisioning') = (subject IS NULL)),
 CHECK((status='disabled') = (disabled_at IS NOT NULL)),
 UNIQUE(issuer,subject)
);
CREATE UNIQUE INDEX accounts_username ON platform.accounts(issuer,lower(username));
CREATE INDEX accounts_keyset ON platform.accounts(created_at DESC,id DESC);
CREATE INDEX accounts_last_login ON platform.accounts(last_login_at) WHERE status='active';
-- Durable Keycloak and offboarding commands; the worker advances `step` idempotently.
CREATE TABLE platform.account_commands (
 id uuid PRIMARY KEY,
 operation_id uuid REFERENCES platform.operations(operation_id) DEFERRABLE INITIALLY DEFERRED,
 account_id uuid NOT NULL REFERENCES platform.accounts(id) ON DELETE CASCADE,
 kind text NOT NULL CHECK(kind IN ('create','provision','reset_password','disable','enable')),
 row_number integer CHECK(row_number IS NULL OR row_number>0),
 step smallint NOT NULL DEFAULT 0 CHECK(step>=0),
 payload jsonb NOT NULL DEFAULT '{}'::jsonb,
 result jsonb,
 credential_ciphertext bytea, credential_key_id text,
 attempts integer NOT NULL DEFAULT 0, next_attempt_at timestamptz NOT NULL DEFAULT now(), last_error text,
 lease_token uuid, lease_until timestamptz, completed_at timestamptz,
 created_at timestamptz NOT NULL DEFAULT now(),
 CHECK((credential_ciphertext IS NULL) = (credential_key_id IS NULL))
);
CREATE INDEX account_commands_pending ON platform.account_commands(next_attempt_at,created_at) WHERE completed_at IS NULL;
CREATE INDEX account_commands_operation ON platform.account_commands(operation_id);
-- Organizations are at most two levels deep: a college and its groups.
CREATE TABLE platform.organizations (
 id uuid PRIMARY KEY,
 parent_id uuid REFERENCES platform.organizations(id),
 name text NOT NULL CHECK(length(btrim(name)) BETWEEN 1 AND 120),
 kind text NOT NULL CHECK(kind IN ('college','group')),
 revision bigint NOT NULL DEFAULT 1 CHECK(revision>0),
 created_at timestamptz(3) NOT NULL DEFAULT now(), updated_at timestamptz(3) NOT NULL DEFAULT now(),
 CHECK(parent_id IS DISTINCT FROM id)
);
CREATE UNIQUE INDEX organizations_name ON platform.organizations(COALESCE(parent_id,'00000000-0000-0000-0000-000000000000'::uuid),lower(name));
CREATE FUNCTION platform.check_organization_depth() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog AS $$
BEGIN
 IF NEW.parent_id IS NOT NULL THEN
  IF EXISTS(SELECT 1 FROM platform.organizations WHERE id=NEW.parent_id AND parent_id IS NOT NULL) THEN
   RAISE EXCEPTION 'organization depth exceeds 2' USING ERRCODE='check_violation';
  END IF;
  IF EXISTS(SELECT 1 FROM platform.organizations WHERE parent_id=NEW.id) THEN
   RAISE EXCEPTION 'an organization with children cannot become a child' USING ERRCODE='check_violation';
  END IF;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER organization_depth BEFORE INSERT OR UPDATE OF parent_id ON platform.organizations FOR EACH ROW EXECUTE FUNCTION platform.check_organization_depth();
CREATE TABLE platform.organization_members (
 org_id uuid NOT NULL REFERENCES platform.organizations(id) ON DELETE CASCADE, issuer text NOT NULL, subject text NOT NULL,
 created_at timestamptz(3) NOT NULL DEFAULT now(), PRIMARY KEY(org_id,issuer,subject)
);
CREATE INDEX organization_members_subject ON platform.organization_members(issuer,subject);
CREATE TABLE platform.organization_admins (
 org_id uuid NOT NULL REFERENCES platform.organizations(id) ON DELETE CASCADE, issuer text NOT NULL, subject text NOT NULL,
 created_at timestamptz(3) NOT NULL DEFAULT now(), PRIMARY KEY(org_id,issuer,subject)
);
CREATE INDEX organization_admins_subject ON platform.organization_admins(issuer,subject);
CREATE TABLE platform.org_assignment_rules (
 id uuid PRIMARY KEY, attribute text NOT NULL CHECK(attribute IN ('department')),
 value text NOT NULL CHECK(length(value) BETWEEN 1 AND 255),
 org_id uuid NOT NULL REFERENCES platform.organizations(id) ON DELETE CASCADE,
 created_at timestamptz(3) NOT NULL DEFAULT now(), UNIQUE(attribute,value)
);
-- Project placement. NULL organization means directly under the platform.
ALTER TABLE platform.projects
 ADD COLUMN organization_id uuid REFERENCES platform.organizations(id),
 ADD COLUMN hidden boolean NOT NULL DEFAULT false,
 ADD COLUMN dns_label text,
 ADD COLUMN retain_until timestamptz(3);
UPDATE platform.projects SET dns_label=left(COALESCE(NULLIF(btrim(regexp_replace(lower(name),'[^a-z0-9]+','-','g'),'-'),''),'p'),40)||'-'||right(replace(id::text,'-',''),12);
ALTER TABLE platform.projects
 ALTER COLUMN dns_label SET NOT NULL,
 ADD CONSTRAINT projects_dns_label_format CHECK(dns_label ~ '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$'),
 ADD CONSTRAINT projects_dns_label_unique UNIQUE(dns_label);
CREATE INDEX projects_organization ON platform.projects(organization_id) WHERE deleted_at IS NULL;
CREATE TABLE platform.ssh_keys (
 id uuid PRIMARY KEY, issuer text NOT NULL, subject text NOT NULL,
 public_key text NOT NULL CHECK(length(public_key) BETWEEN 1 AND 16384),
 fingerprint text NOT NULL, comment text NOT NULL DEFAULT '' CHECK(length(comment)<=255),
 created_at timestamptz(3) NOT NULL DEFAULT now(), UNIQUE(issuer,subject,fingerprint)
);
CREATE TABLE platform.feedback (
 id uuid PRIMARY KEY, reporter_issuer text NOT NULL, reporter_subject text NOT NULL,
 category text NOT NULL CHECK(category IN ('feedback','report','personal_info')),
 page text CHECK(length(page)<=2048), resource_ref text CHECK(length(resource_ref)<=512),
 body text NOT NULL CHECK(length(btrim(body)) BETWEEN 1 AND 10000),
 status text NOT NULL DEFAULT 'open' CHECK(status IN ('open','resolved')),
 resolution text CHECK(length(resolution)<=10000), resolved_by text, resolved_at timestamptz(3),
 created_at timestamptz(3) NOT NULL DEFAULT now(),
 CHECK((status='resolved') = (resolved_at IS NOT NULL))
);
CREATE INDEX feedback_keyset ON platform.feedback(created_at DESC,id DESC);
-- Site settings keys (rows in the existing key/value table).
INSERT INTO platform.site_settings(key,value) VALUES
 ('site_name','"LabWeaver"'::jsonb),
 ('footer_contact','""'::jsonb),
 ('teacher_claim_values','[]'::jsonb),
 ('logo','null'::jsonb)
ON CONFLICT (key) DO NOTHING;
