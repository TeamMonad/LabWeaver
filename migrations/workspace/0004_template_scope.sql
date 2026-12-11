-- Before scoped publication only platform administrators could publish. Never
-- promote an owner-bearing row to platform visibility.
UPDATE workspace.template_versions SET visibility='platform'
WHERE visibility IS NULL AND owner_id IS NULL;
ALTER TABLE workspace.template_versions
    ALTER COLUMN visibility SET DEFAULT 'platform',
    ALTER COLUMN visibility SET NOT NULL,
    ADD CONSTRAINT template_owner_scope CHECK ((visibility='platform') = (owner_id IS NULL)),
    DROP CONSTRAINT template_versions_name_version_key;

-- Older seeds could publish each version as its own root. Keep every version
-- UUID addressable, using the oldest root for the single family in this scope.
WITH roots AS (
    SELECT id, first_value(id) OVER (
        PARTITION BY visibility,owner_id,name
        ORDER BY (id=template_id) DESC,created_at,id
    ) AS root FROM workspace.template_versions
)
UPDATE workspace.template_versions AS v SET template_id=roots.root
FROM roots WHERE v.id=roots.id AND v.template_id<>roots.root;

CREATE UNIQUE INDEX template_platform_family ON workspace.template_versions(name)
    WHERE id=template_id AND visibility='platform';
CREATE UNIQUE INDEX template_owned_family ON workspace.template_versions(visibility,owner_id,name)
    WHERE id=template_id AND owner_id IS NOT NULL;
ALTER TABLE workspace.template_versions ADD UNIQUE(template_id,version);

CREATE FUNCTION workspace.check_template_family() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog AS $$
BEGIN
    IF TG_OP <> 'INSERT' THEN
        RAISE EXCEPTION 'Template versions are immutable';
    END IF;
    IF NEW.id<>NEW.template_id AND NOT EXISTS (
        SELECT 1 FROM workspace.template_versions f WHERE f.id=NEW.template_id
        AND f.id=f.template_id AND f.name=NEW.name AND f.visibility=NEW.visibility
        AND f.owner_id IS NOT DISTINCT FROM NEW.owner_id
    ) THEN
        RAISE EXCEPTION 'Template version must match its original family' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER template_family BEFORE INSERT OR UPDATE OR DELETE ON workspace.template_versions
FOR EACH ROW EXECUTE FUNCTION workspace.check_template_family();

-- Personal workspaces may use pi. Legacy assignment continuations have no
-- trustworthy release flag, so do not grant new launches by default.
ALTER TABLE workspace.workspaces ADD COLUMN pi_enabled boolean NOT NULL DEFAULT true;
UPDATE workspace.workspaces SET pi_enabled=false WHERE origin_operation_id IS NOT NULL;
