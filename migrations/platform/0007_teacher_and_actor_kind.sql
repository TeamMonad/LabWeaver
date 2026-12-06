-- Administrators grant or revoke the realm role `teacher` after an account exists;
-- the durable account command applies the account's current flag in Keycloak.
ALTER TABLE platform.account_commands DROP CONSTRAINT account_commands_kind_check,
    ADD CONSTRAINT account_commands_kind_check CHECK(kind IN ('create','provision','reset_password','disable','enable','set_teacher'));

-- Authority an actor used, derived when an act is recorded: a service client or an
-- identity without a person account is `service`; a project member acts as `user`;
-- an administrator of the project's organization (or its parent college) without a
-- membership acts as `org_admin`; a platform administrator otherwise acts as
-- `platform_admin`; everything else (personal data) is `user`.
CREATE FUNCTION platform.actor_kind(actor_issuer text, actor_subject text, actor_client text, actor_project uuid)
RETURNS text LANGUAGE sql STABLE SET search_path=pg_catalog AS $$
SELECT CASE
  WHEN EXISTS(SELECT 1 FROM platform.service_clients c WHERE c.client_id=actor_client)
    OR NOT EXISTS(SELECT 1 FROM platform.accounts a WHERE a.issuer=actor_issuer AND a.subject=actor_subject) THEN 'service'
  WHEN actor_project IS NOT NULL AND EXISTS(SELECT 1 FROM platform.memberships m WHERE m.project_id=actor_project AND m.issuer=actor_issuer AND m.subject_id=actor_subject) THEN 'user'
  WHEN actor_project IS NOT NULL AND EXISTS(SELECT 1 FROM platform.projects p JOIN platform.organizations o ON o.id=p.organization_id JOIN platform.organization_admins oa ON oa.org_id IN (o.id,o.parent_id) WHERE p.id=actor_project AND oa.issuer=actor_issuer AND oa.subject=actor_subject) THEN 'org_admin'
  WHEN EXISTS(SELECT 1 FROM platform.accounts a WHERE a.issuer=actor_issuer AND a.subject=actor_subject AND a.platform_admin) THEN 'platform_admin'
  ELSE 'user'
END
$$;
REVOKE ALL ON FUNCTION platform.actor_kind(text,text,text,uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION platform.actor_kind(text,text,text,uuid) TO lw_platform_runtime;

ALTER TABLE platform.user_operations ADD COLUMN actor_kind text NOT NULL DEFAULT 'user'
    CHECK(actor_kind IN ('user','org_admin','platform_admin','service'));
-- Projected operations of every service get their authority on insert.
CREATE FUNCTION platform.assign_operation_actor_kind() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog AS $$
BEGIN
 NEW.actor_kind := platform.actor_kind(NEW.actor_issuer, NEW.actor, NEW.client_id, NEW.project_id);
 RETURN NEW;
END
$$;
CREATE TRIGGER user_operations_actor_kind BEFORE INSERT ON platform.user_operations FOR EACH ROW EXECUTE FUNCTION platform.assign_operation_actor_kind();
-- Existing rows are classified with the current memberships and accounts.
UPDATE platform.user_operations SET actor_kind=platform.actor_kind(actor_issuer, actor, client_id, project_id);
CREATE INDEX audit_events_actor_kind ON platform.audit_events(actor_kind, at DESC);
