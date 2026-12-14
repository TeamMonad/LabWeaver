-- The public access feed deliberately hides these organization links. Keep
-- quota accounting separate from the membership/organization access rules.
CREATE VIEW platform.course_quota_projects AS
SELECT p.id AS project_id,p.organization_id,p.billing_project_id AS payer_id
FROM platform.projects p JOIN platform.projects b ON b.id=p.billing_project_id
WHERE p.hidden AND p.deleted_at IS NULL AND p.organization_id=b.organization_id
  AND b.hidden AND b.deleted_at IS NULL AND b.id=b.billing_project_id
  AND EXISTS (SELECT FROM platform.operations o WHERE o.object_id=b.id
              AND o.action='createCoursePayerProject' AND o.status='succeeded')
  AND (p.id=b.id OR EXISTS (SELECT FROM platform.operations o WHERE o.object_id=p.id
              AND o.action='createCourseStudentProject' AND o.status='succeeded'));
GRANT SELECT ON platform.course_quota_projects TO lw_resource_runtime;
