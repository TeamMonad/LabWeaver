-- M11 teaching: terms and organization ownership, class sections and rosters,
-- grading policy on releases, manual rubric scores, and per-student extensions.
-- Additive only: deployed V0 rows keep working through the column defaults.
ALTER TABLE experiment.courses
 ADD COLUMN term text,
 ADD COLUMN organization_id uuid REFERENCES platform.organizations(id),
 ADD COLUMN archived_at timestamptz(3),
 ADD COLUMN concurrency_cap integer NOT NULL DEFAULT 100 CHECK(concurrency_cap>=0),
 ADD COLUMN invite_code_sha256 text,
 ADD COLUMN invite_enabled boolean NOT NULL DEFAULT false,
 ADD COLUMN group_min integer,
 ADD COLUMN group_max integer,
 ADD COLUMN group_lock_at timestamptz(3),
 ADD CONSTRAINT courses_group_range CHECK(group_min IS NULL OR group_max IS NULL OR (group_min>=1 AND group_min<=group_max));
ALTER TABLE experiment.labs ADD COLUMN grades_released_at timestamptz(3);
ALTER TABLE experiment.releases
 ADD COLUMN rubric jsonb,
 ADD COLUMN grade_visibility text NOT NULL DEFAULT 'after_release' CHECK(grade_visibility IN ('after_release','immediate')),
 ADD COLUMN eval_limit integer NOT NULL DEFAULT 0 CHECK(eval_limit>=0),
 ADD COLUMN grader_template text CHECK(grader_template IN ('io_cases','script_tests','vm_probe','custom'));
-- Where an attempt came from. Only automatic and student attempts consume the
-- release's evalLimit; a teacher regrade or an appeal regrade never does.
ALTER TABLE experiment.evaluation_attempts ADD COLUMN origin text NOT NULL DEFAULT 'automatic' CHECK(origin IN ('automatic','student','staff'));
CREATE TABLE experiment.sections(
 id uuid PRIMARY KEY,
 course_id uuid NOT NULL REFERENCES experiment.courses(id),
 name text NOT NULL CHECK(length(btrim(name)) BETWEEN 1 AND 120),
 created_at timestamptz(3) NOT NULL DEFAULT now(),
 UNIQUE(course_id,name)
);
CREATE TABLE experiment.section_assistants(
 section_id uuid NOT NULL REFERENCES experiment.sections(id) ON DELETE CASCADE,
 issuer text NOT NULL,
 subject_id text NOT NULL,
 PRIMARY KEY(section_id,issuer,subject_id)
);
CREATE TABLE experiment.section_members(
 section_id uuid NOT NULL REFERENCES experiment.sections(id) ON DELETE CASCADE,
 issuer text NOT NULL,
 subject_id text NOT NULL,
 PRIMARY KEY(section_id,issuer,subject_id)
);
-- Mirrors the account directory at import time so the gradebook can print the
-- student number, name and class without reading the platform domain.
CREATE TABLE experiment.roster(
 id uuid PRIMARY KEY,
 course_id uuid NOT NULL REFERENCES experiment.courses(id),
 issuer text NOT NULL,
 subject_id text NOT NULL,
 student_number text NOT NULL CHECK(length(student_number) BETWEEN 1 AND 64),
 name text NOT NULL DEFAULT '',
 section text,
 created_at timestamptz(3) NOT NULL DEFAULT now(),
 updated_at timestamptz(3) NOT NULL DEFAULT now(),
 UNIQUE(course_id,issuer,subject_id)
);
-- Roster rows whose account does not exist yet. Supervisor joins them when the
-- account first signs in.
CREATE TABLE experiment.pending_members(
 id uuid PRIMARY KEY,
 course_id uuid NOT NULL REFERENCES experiment.courses(id),
 student_number text NOT NULL CHECK(length(student_number) BETWEEN 1 AND 64),
 name text NOT NULL DEFAULT '',
 role text NOT NULL CHECK(role IN ('teacher','assistant','student')),
 section text,
 created_at timestamptz(3) NOT NULL DEFAULT now(),
 UNIQUE(course_id,student_number)
);
CREATE TABLE experiment.rubric_scores(
 id uuid PRIMARY KEY,
 attempt_id uuid NOT NULL REFERENCES experiment.evaluation_attempts(id),
 rubric_item_id text NOT NULL CHECK(length(rubric_item_id) BETWEEN 1 AND 128),
 score numeric(38,6) NOT NULL CHECK(score>=0),
 comment text,
 grader text NOT NULL,
 grader_issuer text NOT NULL DEFAULT '',
 at timestamptz(3) NOT NULL DEFAULT now(),
 UNIQUE(attempt_id,rubric_item_id)
);
CREATE TABLE experiment.extensions(
 id uuid PRIMARY KEY,
 release_id uuid NOT NULL REFERENCES experiment.releases(id),
 issuer text NOT NULL DEFAULT '',
 subject_id text,
 group_id uuid REFERENCES experiment.groups(id),
 due_at timestamptz(3) NOT NULL,
 reason text NOT NULL,
 granted_by text NOT NULL,
 granted_by_issuer text NOT NULL DEFAULT '',
 created_at timestamptz(3) NOT NULL DEFAULT now(),
 CHECK((subject_id IS NULL) <> (group_id IS NULL))
);
CREATE UNIQUE INDEX extensions_individual ON experiment.extensions(release_id,issuer,subject_id) WHERE subject_id IS NOT NULL;
CREATE UNIQUE INDEX extensions_group ON experiment.extensions(release_id,group_id) WHERE group_id IS NOT NULL;
CREATE INDEX experiment_sections_order ON experiment.sections(course_id,created_at DESC,id DESC);
CREATE INDEX experiment_extensions_order ON experiment.extensions(release_id,created_at DESC,id DESC);
CREATE INDEX experiment_roster_order ON experiment.roster(course_id,student_number,id);
CREATE INDEX experiment_pending_order ON experiment.pending_members(course_id,student_number,id);
GRANT USAGE ON SCHEMA experiment TO lw_experiment_runtime;
GRANT SELECT,INSERT,UPDATE,DELETE ON experiment.sections,experiment.section_assistants,experiment.section_members,experiment.roster,experiment.pending_members,experiment.rubric_scores,experiment.extensions TO lw_experiment_runtime;
