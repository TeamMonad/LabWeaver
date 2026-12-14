-- An approval belongs to one organization course, never to a reused payer.
CREATE VIEW experiment.course_quota_courses AS
SELECT c.id AS course_id,c.billing_project_id AS payer_id,c.organization_id,c.concurrency_cap
FROM experiment.courses c WHERE c.organization_id IS NOT NULL AND c.archived_at IS NULL
  AND NOT EXISTS (SELECT FROM experiment.courses other WHERE other.id<>c.id
                  AND other.billing_project_id=c.billing_project_id);
CREATE VIEW experiment.course_quota_projects AS
SELECT DISTINCT ca.project_id,ca.course_id FROM experiment.course_project_access ca
WHERE ca.role='student';
-- One row per enrolled student with only the set of individual projects.
-- Resource compares this with live hidden bindings; no names or subjects cross.
CREATE VIEW experiment.course_individual_projects AS
SELECT m.course_id,ARRAY(SELECT DISTINCT a.project_id FROM experiment.assignments a
  JOIN experiment.releases r ON r.id=a.release_id JOIN experiment.labs l ON l.id=r.lab_id
  WHERE l.course_id=m.course_id AND NOT a.preview AND a.group_id IS NULL
    AND a.subject_issuer=m.issuer AND a.subject_id=m.subject_id) AS projects
FROM experiment.course_memberships m WHERE m.role='student';
GRANT SELECT ON experiment.course_quota_courses,experiment.course_quota_projects,
  experiment.course_individual_projects TO lw_resource_runtime;
