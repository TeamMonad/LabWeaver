-- A prior import appended class assignments without dropping the previous one.
-- Keep only links confirmed by the last roster entry and the current role.
DELETE FROM experiment.section_assistants sa USING experiment.sections s
 WHERE s.id=sa.section_id AND NOT EXISTS (
   SELECT 1 FROM experiment.roster ro JOIN experiment.course_memberships m USING(course_id,issuer,subject_id)
   WHERE ro.course_id=s.course_id AND ro.section=s.name AND m.role='assistant'
     AND ro.issuer=sa.issuer AND ro.subject_id=sa.subject_id);
DELETE FROM experiment.section_members sm USING experiment.sections s
 WHERE s.id=sm.section_id AND NOT EXISTS (
   SELECT 1 FROM experiment.roster ro JOIN experiment.course_memberships m USING(course_id,issuer,subject_id)
   WHERE ro.course_id=s.course_id AND ro.section=s.name AND m.role='student'
     AND ro.issuer=sm.issuer AND ro.subject_id=sm.subject_id);
DELETE FROM experiment.group_members gm USING experiment.groups g
 WHERE gm.group_id=g.id AND NOT EXISTS (
   SELECT 1 FROM experiment.course_memberships m WHERE m.course_id=g.course_id
     AND m.issuer=gm.issuer AND m.subject_id=gm.subject_id AND m.role='student');
CREATE INDEX section_assistants_identity ON experiment.section_assistants(issuer,subject_id,section_id);
CREATE INDEX section_members_identity ON experiment.section_members(issuer,subject_id,section_id);
CREATE INDEX assignments_course_project ON experiment.assignments(project_id,release_id) WHERE NOT preview;

-- The teacher controls the course; assistants cover only current students in
-- their sections. Mixed teams require coverage of every member, never any one.
CREATE FUNCTION experiment.covers_student(course uuid, staff_iss text, staff_sub text, student_iss text, student_sub text)
RETURNS boolean LANGUAGE sql STABLE AS $$
 SELECT EXISTS (
   SELECT 1 FROM experiment.sections s
   JOIN experiment.section_assistants sa ON sa.section_id=s.id
   JOIN experiment.section_members sm ON sm.section_id=s.id
   JOIN experiment.course_memberships student ON student.course_id=s.course_id
     AND student.issuer=sm.issuer AND student.subject_id=sm.subject_id AND student.role='student'
   WHERE s.course_id=course AND sa.issuer=staff_iss AND sa.subject_id=staff_sub
     AND sm.issuer=student_iss AND sm.subject_id=student_sub)
$$;
CREATE FUNCTION experiment.teaches(course uuid, staff_iss text, staff_sub text, student_iss text, student_sub text, team uuid, preview boolean)
RETURNS boolean LANGUAGE sql STABLE AS $$
 SELECT EXISTS (
   SELECT 1 FROM experiment.course_memberships m
   WHERE m.course_id=course AND m.issuer=staff_iss AND m.subject_id=staff_sub
   AND (m.role='teacher' OR (m.role='assistant' AND NOT preview AND
     CASE WHEN team IS NULL THEN experiment.covers_student(course,staff_iss,staff_sub,student_iss,student_sub)
          ELSE (SELECT count(*)>0 AND bool_and(experiment.covers_student(course,staff_iss,staff_sub,gm.issuer,gm.subject_id))
                FROM experiment.groups g JOIN experiment.group_members gm ON gm.group_id=g.id
                WHERE g.id=team AND g.course_id=course) END)))
$$;
CREATE FUNCTION experiment.owns_submission(course uuid, viewer_iss text, viewer_sub text, student_iss text, student_sub text, team uuid)
RETURNS boolean LANGUAGE sql STABLE AS $$
 SELECT EXISTS (SELECT 1 FROM experiment.course_memberships m
   WHERE m.course_id=course AND m.issuer=viewer_iss AND m.subject_id=viewer_sub AND m.role='student'
   AND ((team IS NULL AND m.issuer=student_iss AND m.subject_id=student_sub)
     OR EXISTS (SELECT 1 FROM experiment.group_members gm JOIN experiment.groups g ON g.id=gm.group_id
                WHERE g.course_id=course AND gm.group_id=team AND gm.issuer=m.issuer AND gm.subject_id=m.subject_id)))
$$;
CREATE FUNCTION experiment.member_sections(course uuid, iss text, sub text)
RETURNS uuid[] LANGUAGE sql STABLE AS $$
 SELECT ARRAY(SELECT s.id FROM experiment.sections s WHERE s.course_id=course
   AND (EXISTS (SELECT 1 FROM experiment.section_assistants sa WHERE sa.section_id=s.id AND sa.issuer=iss AND sa.subject_id=sub)
     OR EXISTS (SELECT 1 FROM experiment.section_members sm WHERE sm.section_id=s.id AND sm.issuer=iss AND sm.subject_id=sub)) ORDER BY s.id)
$$;
REVOKE ALL ON FUNCTION experiment.covers_student(uuid,text,text,text,text), experiment.teaches(uuid,text,text,text,text,uuid,boolean),
 experiment.owns_submission(uuid,text,text,text,text,uuid), experiment.member_sections(uuid,text,text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION experiment.covers_student(uuid,text,text,text,text), experiment.teaches(uuid,text,text,text,text,uuid,boolean),
 experiment.owns_submission(uuid,text,text,text,text,uuid), experiment.member_sections(uuid,text,text) TO lw_experiment_runtime;

-- Avoid granting execution of Experiment functions to another domain. All
-- access facts below are ordinary invoker-readable view rows, with base table
-- privileges checked as the view owner. No submissions or grades are exposed.
CREATE VIEW experiment.course_project_access AS
WITH targets AS (
 SELECT DISTINCT a.project_id,l.course_id,a.subject_issuer,a.subject_id,a.group_id
 FROM experiment.assignments a JOIN experiment.releases r ON r.id=a.release_id
 JOIN experiment.labs l ON l.id=r.lab_id JOIN experiment.courses c ON c.id=l.course_id
 WHERE NOT a.preview AND c.archived_at IS NULL AND a.billing_project_id=c.billing_project_id
   AND a.project_id<>c.billing_project_id
), participants AS (
 SELECT t.project_id,t.course_id,COALESCE(gm.issuer,t.subject_issuer) AS issuer,
        COALESCE(gm.subject_id,t.subject_id) AS subject_id
 FROM targets t LEFT JOIN experiment.groups g ON g.id=t.group_id AND g.course_id=t.course_id
 LEFT JOIN experiment.group_members gm ON gm.group_id=g.id
), students AS (
 SELECT DISTINCT p.project_id,p.course_id,m.issuer,m.subject_id,m.role
 FROM participants p JOIN experiment.course_memberships m USING(course_id,issuer,subject_id)
 WHERE m.role='student'
), covered AS (
 SELECT DISTINCT st.project_id,st.course_id,st.issuer,st.subject_id,sa.issuer AS staff_issuer,sa.subject_id AS staff_subject
 FROM students st JOIN experiment.section_members sm USING(issuer,subject_id)
 JOIN experiment.sections s ON s.id=sm.section_id AND s.course_id=st.course_id
 JOIN experiment.section_assistants sa ON sa.section_id=s.id
), projects AS (
 SELECT project_id,course_id,count(*) AS size FROM students GROUP BY project_id,course_id
)
SELECT project_id,course_id,issuer,subject_id,role FROM students
UNION ALL SELECT p.project_id,p.course_id,m.issuer,m.subject_id,m.role FROM projects p
 JOIN experiment.course_memberships m ON m.course_id=p.course_id AND m.role='teacher'
UNION ALL SELECT p.project_id,p.course_id,m.issuer,m.subject_id,m.role FROM projects p
 JOIN covered c USING(project_id,course_id)
 JOIN experiment.course_memberships m ON m.course_id=p.course_id AND m.role='assistant'
   AND m.issuer=c.staff_issuer AND m.subject_id=c.staff_subject
 GROUP BY p.project_id,p.course_id,m.issuer,m.subject_id,m.role,p.size HAVING count(*)=p.size;
REVOKE ALL ON experiment.course_project_access FROM PUBLIC;
GRANT SELECT ON experiment.course_project_access TO lw_platform_runtime;

-- Keep the physical Supervisor membership feed in sync. Authorization itself
-- always consults the live projection, including before a retry succeeds.
CREATE TABLE experiment.project_sync(project_id uuid PRIMARY KEY, generation bigint NOT NULL DEFAULT 1,
 queued_at timestamptz NOT NULL DEFAULT clock_timestamp());
INSERT INTO experiment.project_sync(project_id)
 SELECT DISTINCT a.project_id FROM experiment.assignments a JOIN experiment.releases r ON r.id=a.release_id
 JOIN experiment.labs l ON l.id=r.lab_id WHERE l.course_id IS NOT NULL AND NOT a.preview;
GRANT SELECT,INSERT,UPDATE,DELETE ON experiment.project_sync TO lw_experiment_runtime;
