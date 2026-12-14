-- Only a release checked against the managed deployment may request its
-- privileged topology. Old snapshots, including user-supplied templates, do not.
ALTER TABLE experiment.releases ADD COLUMN routing_approved boolean NOT NULL DEFAULT false;
ALTER TABLE experiment.grade_adjustments ADD COLUMN max numeric(38,6)
 CHECK (max IS NULL OR (max>0 AND earned>=0 AND earned<=max));

-- Keep the rejected report for audit, never in the public evaluation row or
-- the grade calculation. A manual award is an adjustment, not a grader verdict.
CREATE TABLE experiment.evidence_reviews (
 attempt_id uuid PRIMARY KEY REFERENCES experiment.evaluation_attempts(id),
 original_result jsonb,
 original_published_at timestamptz(3),
 recorded_at timestamptz(3) NOT NULL DEFAULT now(),
 notified_status text CHECK (notified_status IN ('manual_review','manually_graded'))
);
-- The owner grants full DML by default. A column grant cannot narrow that.
REVOKE UPDATE,DELETE ON experiment.evidence_reviews FROM lw_experiment_runtime;
GRANT SELECT,INSERT ON experiment.evidence_reviews TO lw_experiment_runtime;
GRANT UPDATE(notified_status) ON experiment.evidence_reviews TO lw_experiment_runtime;

-- Explicit markers emitted by the old probe are evidence of an invalid
-- automatic result. A zero mark or failed test alone is NOT such evidence.
INSERT INTO experiment.evidence_reviews(attempt_id,original_result,original_published_at)
SELECT e.id,e.result,e.published_at FROM experiment.evaluation_attempts e
WHERE e.status='valid' AND (e.diagnostic_code='invalid_evidence'
 OR e.result->>'feedback' ~ '^invalidEvidence(:|$)'
 OR EXISTS(SELECT 1 FROM jsonb_array_elements(CASE WHEN jsonb_typeof(e.result->'tests')='array'
      THEN e.result->'tests' ELSE '[]'::jsonb END) t WHERE t->>'feedback' ~ '^invalidEvidence(:|$)'));
UPDATE experiment.evaluation_attempts e
SET status='manual_review', diagnostic_code='invalid_evidence', result=NULL, published_at=NULL
FROM experiment.evidence_reviews v WHERE v.attempt_id=e.id;

-- Keep the same submission ordering as the original view. Invalid evidence
-- leaves the previous valid score in place while the new submission is pending.
CREATE OR REPLACE VIEW experiment.latest_grades AS
SELECT a.id AS assignment_id,s.id AS submission_id,e.id AS attempt_id,
 CASE WHEN adj.id IS NOT NULL THEN jsonb_build_object('earned',trim_scale(adj.earned)::text,
  'max',COALESCE(trim_scale(adj.max)::text,e.result->'score'->>'max')) ELSE e.result->'score' END AS score,
 adj.id AS adjustment_id,
 COALESCE((SELECT jsonb_agg(g.id ORDER BY g.created_at,g.id) FROM experiment.grade_adjustments g JOIN experiment.evaluation_attempts old ON old.id=g.attempt_id JOIN experiment.submissions os ON os.id=old.submission_id WHERE os.assignment_id=a.id AND g.id IS DISTINCT FROM adj.id),'[]'::jsonb) AS superseded_adjustment_ids,
 EXISTS(SELECT 1 FROM experiment.submissions newer LEFT JOIN LATERAL(SELECT status FROM experiment.evaluation_attempts z WHERE z.submission_id=newer.id ORDER BY z.created_at DESC,z.id DESC LIMIT 1) z ON true WHERE newer.assignment_id=a.id AND (s.id IS NULL OR (newer.created_at,newer.id)>(s.created_at,s.id) OR (newer.id=s.id AND COALESCE(z.status,'') NOT IN ('valid','manually_graded')))) AS pending
FROM experiment.assignments a
LEFT JOIN LATERAL(SELECT s.* FROM experiment.submissions s WHERE s.assignment_id=a.id AND EXISTS(SELECT 1 FROM experiment.evaluation_attempts e WHERE e.submission_id=s.id AND e.status IN ('valid','manually_graded')) ORDER BY s.created_at DESC,s.id DESC LIMIT 1) s ON true
LEFT JOIN LATERAL(SELECT e.* FROM experiment.evaluation_attempts e WHERE e.submission_id=s.id AND e.status IN ('valid','manually_graded') ORDER BY e.created_at DESC,e.id DESC LIMIT 1) e ON true
LEFT JOIN LATERAL(SELECT g.* FROM experiment.grade_adjustments g WHERE g.attempt_id=e.id AND (e.status='valid' OR g.max IS NOT NULL) ORDER BY g.created_at DESC,g.id DESC LIMIT 1) adj ON true;
