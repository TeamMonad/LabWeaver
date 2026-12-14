-- Hot-path functional, join, and partial worker indexes for experiment teaching workflows.
CREATE INDEX IF NOT EXISTS experiment_pending_members_student_lower_idx
    ON experiment.pending_members(lower(student_number));
CREATE INDEX IF NOT EXISTS experiment_course_memberships_subject_idx
    ON experiment.course_memberships(issuer, subject_id);
CREATE INDEX IF NOT EXISTS experiment_group_members_subject_idx
    ON experiment.group_members(issuer, subject_id);
CREATE INDEX IF NOT EXISTS experiment_labs_course_idx
    ON experiment.labs(course_id);
CREATE INDEX IF NOT EXISTS experiment_labs_project_idx
    ON experiment.labs(project_id);
CREATE INDEX IF NOT EXISTS experiment_groups_course_idx
    ON experiment.groups(course_id);
CREATE INDEX IF NOT EXISTS experiment_assignments_preview_expires_idx
    ON experiment.assignments(expires_at)
    WHERE preview;
CREATE INDEX IF NOT EXISTS experiment_assignments_workspace_idx
    ON experiment.assignments(workspace_id)
    WHERE workspace_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS experiment_appeals_submission_idx
    ON experiment.appeals(submission_id);
CREATE INDEX IF NOT EXISTS experiment_operations_sync_pending_idx
    ON experiment.operations(created_at, operation_id)
    WHERE sync_pending;
CREATE INDEX IF NOT EXISTS experiment_operations_object_idx
    ON experiment.operations(object_id);
