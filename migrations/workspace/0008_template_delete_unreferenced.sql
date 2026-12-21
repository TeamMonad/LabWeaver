-- Allow deleting unreferenced workspace template versions while keeping
-- published versions immutable on UPDATE and preserving family integrity.
-- Foreign keys on workspace.workspaces and workspace.upgrade_previews still
-- reject deleting any version referenced inside the workspace schema.
CREATE OR REPLACE FUNCTION workspace.check_template_family() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        RAISE EXCEPTION 'Template versions are immutable';
    END IF;
    IF TG_OP = 'DELETE' THEN
        IF OLD.id = OLD.template_id AND EXISTS (
            SELECT 1 FROM workspace.template_versions child
            WHERE child.template_id = OLD.id AND child.id <> OLD.id
        ) THEN
            RAISE EXCEPTION 'Delete child template versions before deleting the family root' USING ERRCODE='23503';
        END IF;
        RETURN OLD;
    END IF;
    IF NEW.id <> NEW.template_id AND NOT EXISTS (
        SELECT 1 FROM workspace.template_versions f WHERE f.id = NEW.template_id
        AND f.id = f.template_id AND f.name = NEW.name AND f.visibility = NEW.visibility
        AND f.owner_id IS NOT DISTINCT FROM NEW.owner_id
    ) THEN
        RAISE EXCEPTION 'Template version must match its original family' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;
