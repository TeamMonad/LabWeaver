-- Replace 0003's table-wide read before exposing any classroom metadata.
REVOKE SELECT ON experiment.courses FROM lw_resource_runtime;
GRANT SELECT (id, archived_at, concurrency_cap) ON experiment.courses TO lw_resource_runtime;

-- workspace_id is not available until the Workspace POST returns. The origin
-- operation is durable before that POST, including reset and scheduled upgrade.
CREATE VIEW experiment.classroom_origins AS
SELECT c.operation_id, a.project_id, a.cluster_id, a.billing_project_id, l.course_id,
       (c.payload #>> '{workspaceRequest,templateVersionId}')::uuid AS template_version_id
FROM experiment.commands c
JOIN experiment.assignments a ON a.id=c.object_id
JOIN experiment.releases r ON r.id=a.release_id
JOIN experiment.labs l ON l.id=r.lab_id
WHERE c.kind IN ('workspace','reset') AND NOT a.preview AND l.course_id IS NOT NULL;
GRANT SELECT ON experiment.classroom_origins TO lw_resource_runtime;

CREATE VIEW experiment.classroom_staff AS
SELECT course_id,issuer,subject_id FROM experiment.course_memberships WHERE role IN ('teacher','assistant');
CREATE VIEW experiment.classroom_students AS
SELECT a.workspace_id,a.project_id,coalesce(g.issuer,a.subject_issuer) AS issuer,
       coalesce(g.subject_id,a.subject_id) AS subject_id
FROM experiment.assignments a LEFT JOIN experiment.group_members g ON g.group_id=a.group_id
WHERE NOT a.preview AND a.workspace_id IS NOT NULL AND (g.subject_id IS NOT NULL OR a.subject_id IS NOT NULL);
GRANT SELECT ON experiment.classroom_staff, experiment.classroom_students TO lw_resource_runtime;
