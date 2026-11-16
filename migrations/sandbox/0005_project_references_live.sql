-- Project deletion is refused only while a session may still hold a live Resource.
-- Deleted sessions are tombstones (bindings, artifacts, usage reports reference
-- them); the Supervisor soft-deletes the project row so their FKs stay valid.
-- Failed sessions still block: creation may have recorded a Resource, and the
-- explicit DELETE /api/v1/sandboxes/{id} is what releases it. Billable usage is
-- metered in Resource (resource.usage_intervals), not here, so the billing
-- branch follows the same liveness rule.
CREATE OR REPLACE VIEW sandbox.project_references AS
SELECT project_id,id AS object_id,'sandbox'::text AS kind FROM sandbox.sessions WHERE status<>'deleted'
UNION ALL SELECT billing_project_id,id,'billing_sandbox' FROM sandbox.sessions WHERE status<>'deleted';
