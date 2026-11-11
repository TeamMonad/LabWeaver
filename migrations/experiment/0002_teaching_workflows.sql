-- Additive teaching-domain behavior; never clear deployed V0 data.
ALTER TABLE experiment.operations ADD COLUMN scope jsonb NOT NULL DEFAULT '{}';
ALTER TABLE experiment.operations ADD COLUMN billing_project_id uuid REFERENCES platform.projects(id);
ALTER TABLE experiment.courses ADD COLUMN revision bigint NOT NULL DEFAULT 1;
ALTER TABLE experiment.course_memberships ADD COLUMN created_at timestamptz(3) NOT NULL DEFAULT now();
ALTER TABLE experiment.grade_adjustments ADD COLUMN actor_issuer text NOT NULL DEFAULT '';
ALTER TABLE experiment.appeals ADD COLUMN actor_issuer text NOT NULL DEFAULT '';
ALTER TABLE experiment.appeals ADD COLUMN resolved_by text;
ALTER TABLE experiment.appeals ADD COLUMN resolved_issuer text;
ALTER TABLE experiment.appeals ADD COLUMN resolved_at timestamptz(3);
ALTER TABLE experiment.groups ADD COLUMN created_at timestamptz(3) NOT NULL DEFAULT now();
CREATE TABLE experiment.group_members(group_id uuid NOT NULL REFERENCES experiment.groups(id),issuer text NOT NULL,subject_id text NOT NULL,PRIMARY KEY(group_id,issuer,subject_id));
ALTER TABLE experiment.assignments ADD COLUMN cluster_id uuid;
ALTER TABLE experiment.assignments ADD COLUMN subject_issuer text;
ALTER TABLE experiment.assignments ADD COLUMN subject_id text;
ALTER TABLE experiment.assignments ADD COLUMN group_id uuid REFERENCES experiment.groups(id);
ALTER TABLE experiment.assignments ADD COLUMN preview boolean NOT NULL DEFAULT false;
ALTER TABLE experiment.assignments ADD COLUMN expires_at timestamptz;
ALTER TABLE experiment.assignments ADD COLUMN status text NOT NULL DEFAULT 'creating';
ALTER TABLE experiment.assignments ADD COLUMN request jsonb NOT NULL DEFAULT '{}';
ALTER TABLE experiment.assignments ADD COLUMN billing_project_id uuid REFERENCES platform.projects(id);
CREATE UNIQUE INDEX assignments_personal ON experiment.assignments(release_id,subject_issuer,subject_id) WHERE NOT preview AND group_id IS NULL;
CREATE UNIQUE INDEX assignments_group ON experiment.assignments(release_id,group_id) WHERE NOT preview AND group_id IS NOT NULL;
ALTER TABLE experiment.submissions ALTER COLUMN artifact_id DROP NOT NULL;
ALTER TABLE experiment.submissions ADD COLUMN status text NOT NULL DEFAULT 'freezing';
ALTER TABLE experiment.submissions ADD COLUMN resource_id uuid;
ALTER TABLE experiment.submissions ADD COLUMN paths jsonb NOT NULL DEFAULT '[]';
ALTER TABLE experiment.evaluation_attempts ALTER COLUMN resource_id DROP NOT NULL;
ALTER TABLE experiment.evaluation_attempts ADD COLUMN diagnostic_code text;
ALTER TABLE experiment.evaluation_attempts ADD COLUMN cancel_requested boolean NOT NULL DEFAULT false;
CREATE TABLE experiment.commands(operation_id uuid PRIMARY KEY REFERENCES experiment.operations(operation_id),kind text NOT NULL,object_id uuid NOT NULL,payload jsonb NOT NULL,lease_token uuid,lease_until timestamptz,completed_at timestamptz,next_attempt_at timestamptz NOT NULL DEFAULT now());
CREATE INDEX experiment_commands_pending ON experiment.commands(next_attempt_at) WHERE completed_at IS NULL;
CREATE INDEX experiment_submissions_order ON experiment.submissions(assignment_id,created_at DESC,id DESC);
CREATE INDEX experiment_attempts_order ON experiment.evaluation_attempts(submission_id,created_at DESC,id DESC);
CREATE INDEX experiment_adjustments_order ON experiment.grade_adjustments(attempt_id,created_at DESC,id DESC);
CREATE INDEX experiment_courses_order ON experiment.courses(created_at DESC,id DESC);
CREATE INDEX experiment_labs_order ON experiment.labs(created_at DESC,id DESC);
-- The latest *valid submission* wins. Regrading an older submission never changes its ordering.
CREATE VIEW experiment.latest_grades AS
SELECT a.id AS assignment_id,s.id AS submission_id,e.id AS attempt_id,
 CASE WHEN adj.id IS NOT NULL THEN jsonb_build_object('earned',adj.earned::text,'max',e.result->'score'->>'max') ELSE e.result->'score' END AS score,
 adj.id AS adjustment_id,
 COALESCE((SELECT jsonb_agg(g.id ORDER BY g.created_at,g.id) FROM experiment.grade_adjustments g JOIN experiment.evaluation_attempts old ON old.id=g.attempt_id JOIN experiment.submissions os ON os.id=old.submission_id WHERE os.assignment_id=a.id AND g.id IS DISTINCT FROM adj.id),'[]'::jsonb) AS superseded_adjustment_ids,
 EXISTS(SELECT 1 FROM experiment.submissions newer LEFT JOIN LATERAL(SELECT status FROM experiment.evaluation_attempts z WHERE z.submission_id=newer.id ORDER BY z.created_at DESC,z.id DESC LIMIT 1) z ON true WHERE newer.assignment_id=a.id AND ((s.id IS NULL) OR (newer.created_at,newer.id)>(s.created_at,s.id) OR (newer.id=s.id AND z.status IS DISTINCT FROM 'valid'))) AS pending
FROM experiment.assignments a
LEFT JOIN LATERAL(SELECT s.* FROM experiment.submissions s WHERE s.assignment_id=a.id AND EXISTS(SELECT 1 FROM experiment.evaluation_attempts e WHERE e.submission_id=s.id AND e.status='valid') ORDER BY s.created_at DESC,s.id DESC LIMIT 1) s ON true
LEFT JOIN LATERAL(SELECT e.* FROM experiment.evaluation_attempts e WHERE e.submission_id=s.id AND e.status='valid' ORDER BY e.created_at DESC,e.id DESC LIMIT 1) e ON true
LEFT JOIN LATERAL(SELECT g.* FROM experiment.grade_adjustments g WHERE g.attempt_id=e.id ORDER BY g.created_at DESC,g.id DESC LIMIT 1) adj ON true;
