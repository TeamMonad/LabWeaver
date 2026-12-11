-- A lab's last publish time is not permission to read future attempts.
ALTER TABLE experiment.evaluation_attempts ADD COLUMN published_at timestamptz(3);

-- A queued attempt may predate the release but finish afterwards. Only carry
-- forward results whose successful completion and last manual edit are proven
-- to have occurred before the teacher released grades.
UPDATE experiment.evaluation_attempts e SET published_at=l.grades_released_at
FROM experiment.releases r JOIN experiment.labs l ON l.id=r.lab_id
WHERE e.source_release_id=r.id AND e.status='valid' AND r.grade_visibility='after_release'
  AND l.grades_released_at IS NOT NULL AND e.created_at < l.grades_released_at
  AND EXISTS (SELECT 1 FROM experiment.operations o
              WHERE o.object_id=e.id AND o.action IN ('experimentEvaluate','experimentRegrade')
                AND o.status='succeeded' AND o.updated_at < l.grades_released_at)
  AND NOT EXISTS (SELECT 1 FROM experiment.grade_adjustments g
                  WHERE g.attempt_id=e.id AND g.created_at >= l.grades_released_at)
  AND NOT EXISTS (SELECT 1 FROM experiment.rubric_scores s
                  WHERE s.attempt_id=e.id AND s.at >= l.grades_released_at);
