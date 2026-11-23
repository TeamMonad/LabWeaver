-- Supervisor access feed (GET /internal/v1/access-snapshot?since=<revision>), pulled
-- every 15 s by the stage worker and before offboarding. Each changed object
-- arrives as its complete current state; a `full` snapshot replaces everything.
-- Consumers: offboarding (sole owners) and, from M10, SSH key distribution.
CREATE TABLE resource.access_cursor (
  id boolean PRIMARY KEY DEFAULT true CHECK (id),
  revision bigint NOT NULL CHECK (revision >= 0),
  synced_at timestamptz(3) NOT NULL DEFAULT now()
);
INSERT INTO resource.access_cursor(id, revision) VALUES (true, 0);
CREATE TABLE resource.access_projects (
  project_id uuid PRIMARY KEY,
  organization_id uuid
);
CREATE TABLE resource.access_members (
  project_id uuid NOT NULL REFERENCES resource.access_projects(project_id) ON DELETE CASCADE,
  issuer text NOT NULL,
  subject_id text NOT NULL,
  role text NOT NULL CHECK (role IN ('owner','editor','viewer')),
  PRIMARY KEY (project_id, issuer, subject_id)
);
CREATE INDEX access_members_subject ON resource.access_members(issuer, subject_id);
CREATE TABLE resource.access_organizations (
  organization_id uuid PRIMARY KEY,
  parent_id uuid
);
CREATE TABLE resource.access_organization_admins (
  organization_id uuid NOT NULL REFERENCES resource.access_organizations(organization_id) ON DELETE CASCADE,
  issuer text NOT NULL,
  subject_id text NOT NULL,
  PRIMARY KEY (organization_id, issuer, subject_id)
);
CREATE TABLE resource.access_subjects (
  issuer text NOT NULL,
  subject_id text NOT NULL,
  account_status text CHECK (account_status IN ('provisioning','active','disabled')),
  PRIMARY KEY (issuer, subject_id)
);
CREATE TABLE resource.access_ssh_keys (
  id uuid PRIMARY KEY,
  issuer text NOT NULL,
  subject_id text NOT NULL,
  public_key text NOT NULL,
  fingerprint text NOT NULL,
  FOREIGN KEY (issuer, subject_id) REFERENCES resource.access_subjects(issuer, subject_id) ON DELETE CASCADE
);
CREATE INDEX access_ssh_keys_subject ON resource.access_ssh_keys(issuer, subject_id);

-- Supervisor-requested deletion of everything a project owns before the project
-- itself is deleted (retention of a disabled sole owner's project). The worker
-- requests deletes until no resource row and no staging/ready artifact is left.
CREATE TABLE resource.project_purges (
  project_id uuid PRIMARY KEY,
  operation_id uuid NOT NULL UNIQUE,
  actor jsonb NOT NULL,
  status text NOT NULL CHECK (status IN ('running','succeeded')),
  requested_at timestamptz(3) NOT NULL DEFAULT now(),
  completed_at timestamptz(3),
  CHECK ((status = 'succeeded') = (completed_at IS NOT NULL))
);
CREATE INDEX project_purges_running ON resource.project_purges(requested_at) WHERE status = 'running';
