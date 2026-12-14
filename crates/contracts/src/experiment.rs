use crate::UtcTimestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;
/// Scope of the verified caller's template management rights.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TemplateCourses {
    pub readable: Vec<Uuid>,
    pub writable: Vec<Uuid>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CourseRole {
    Teacher,
    Assistant,
    Student,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AssignmentMode {
    Individual,
    Group,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Subject {
    pub issuer: String,
    pub subject_id: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateCourse {
    pub name: String,
    /// A pre-existing billing project. Ignored when `organizationId` is set: the
    /// payer project is then created for the course inside that organization.
    pub billing_project_id: Option<Uuid>,
    pub organization_id: Option<Uuid>,
    pub term: Option<String>,
    pub concurrency_cap: Option<i32>,
    pub group_min: Option<i32>,
    pub group_max: Option<i32>,
    pub group_lock_at: Option<UtcTimestamp>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Course {
    pub id: Uuid,
    pub name: String,
    pub billing_project_id: Uuid,
    pub organization_id: Option<Uuid>,
    pub term: Option<String>,
    pub archived_at: Option<UtcTimestamp>,
    pub concurrency_cap: i32,
    pub invite_enabled: bool,
    /// The caller's own membership on course reads, not an administrator's effective authority.
    #[serde(default)]
    pub viewer_role: Option<CourseRole>,
    pub group_min: Option<i32>,
    pub group_max: Option<i32>,
    pub group_lock_at: Option<UtcTimestamp>,
    pub created_at: UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetCourseMember {
    pub issuer: String,
    pub subject_id: String,
    pub role: CourseRole,
    /// A student may join the course themselves with an enabled invite code.
    pub invite_code: Option<String>,
    /// Replace section assignments. An omitted list preserves them only if the role is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_ids: Option<Vec<Uuid>>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateGroup {
    pub name: String,
    pub project_id: Uuid,
    pub members: Vec<Subject>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateExperiment {
    pub course_id: Option<Uuid>,
    pub project_id: Uuid,
    pub title: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Experiment {
    pub id: Uuid,
    pub course_id: Option<Uuid>,
    pub project_id: Uuid,
    pub title: String,
    pub created_at: UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PiModelSettings {
    pub provider: Option<String>,
    pub base_url: Option<String>,
    pub model: Option<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskResources {
    pub cpu: String,
    pub memory: String,
    pub gpu: Option<String>,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GradeVisibility {
    #[default]
    AfterRelease,
    Immediate,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GraderTemplate {
    IoCases,
    ScriptTests,
    VmProbe,
    #[default]
    Custom,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RubricItem {
    pub id: String,
    pub label: String,
    pub max: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Grader {
    pub image: String,
    pub argv: Vec<String>,
    pub resources: TaskResources,
    pub timeout_seconds: u32,
    pub input_paths: Vec<String>,
    pub result_path: String,
}
/// Experiment sends only grading fields and the authenticated lab project to
/// Resource. Never forward the release instructions, roster or agent settings.
pub const VALIDATE_GRADER: &str = "/internal/v1/graders/validate";
#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GraderCheck {
    pub project_id: Uuid,
    pub template_version_id: Uuid,
    pub grader_template: GraderTemplate,
    pub grader: Grader,
    pub materials: Vec<Uuid>,
    pub valid_through: UtcTimestamp,
}

/// A trusted command runs as the grader, not as the submitting student.
/// Each approved entry has a single input, no optional shell or extra args.
pub fn grader_builtin(
    template: GraderTemplate,
    command: &[String],
    source: &str,
    result: &str,
    material_count: usize,
) -> Option<&'static str> {
    match template {
        GraderTemplate::IoCases if material_count <= 1 => {
            let matches = match source {
                "solution.py" => command == ["python3", "/opt/lw-grader.py"],
                "main.c" | "main.cpp" => command == ["python3", "/opt/lw-grader.py", source],
                _ => false,
            };
            matches.then_some("grader-reference")
        }
        GraderTemplate::ScriptTests
            if command == ["python3", "/opt/lw-xv6-grader.py"]
                && source == "student.c"
                && result == "result.json"
                && material_count == 0 =>
        {
            Some("grader-xv6")
        }
        GraderTemplate::VmProbe
            if command == ["python3", "/opt/lw-probe.py"]
                && source == "report.txt"
                && result == "result.json"
                && material_count == 0 =>
        {
            Some("grader-templates")
        }
        _ => None,
    }
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublishRelease {
    pub title: String,
    pub instructions: String,
    pub materials: Vec<Uuid>,
    pub template_version_id: Uuid,
    pub assignment_mode: AssignmentMode,
    pub opens_at: UtcTimestamp,
    pub due_at: UtcTimestamp,
    pub late_until: Option<UtcTimestamp>,
    pub pi_enabled: bool,
    pub pi_model_settings: Option<PiModelSettings>,
    pub grader: Grader,
    /// Manual grading items. The automatic score and the rubric sum are added.
    #[serde(default)]
    pub rubric: Vec<RubricItem>,
    /// `after_release` hides a student's score until the teacher publishes grades.
    #[serde(default)]
    pub grade_visibility: GradeVisibility,
    /// 0 means unlimited. Only automatic and student-triggered attempts count.
    #[serde(default)]
    pub eval_limit: i32,
    #[serde(default)]
    pub grader_template: GraderTemplate,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Release {
    pub id: Uuid,
    pub experiment_id: Uuid,
    pub version: i64,
    pub snapshot: PublishRelease,
    pub created_at: UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateAssignment {
    pub release_id: Uuid,
    /// Omitted inside a course: Experiment then asks Supervisor for the student's
    /// hidden project on first use.
    pub project_id: Option<Uuid>,
    pub cluster_id: Uuid,
    pub subject: Option<Subject>,
    pub group_id: Option<Uuid>,
    #[serde(default)]
    pub parameters: BTreeMap<String, serde_json::Value>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreviewExperiment {
    pub release_id: Uuid,
    pub cluster_id: Uuid,
    #[serde(default)]
    pub parameters: BTreeMap<String, serde_json::Value>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Assignment {
    pub id: Uuid,
    pub release_id: Uuid,
    pub project_id: Uuid,
    pub cluster_id: Uuid,
    pub workspace_id: Option<Uuid>,
    pub preview: bool,
    /// True when the caller may currently rebuild this assignment on its original release.
    #[serde(default)]
    pub can_restore: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostic_code: Option<String>,
    pub status: String,
    pub created_at: UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateSubmission {
    pub assignment_id: Uuid,
    pub resource_id: Uuid,
    pub paths: Vec<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FrozenFile {
    pub artifact_id: Uuid,
    pub path: String,
    pub size: u64,
    pub sha256: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Submission {
    pub id: Uuid,
    pub assignment_id: Uuid,
    pub release_id: Uuid,
    pub artifact_id: Option<Uuid>,
    pub manifest: Vec<FrozenFile>,
    pub late: bool,
    pub status: String,
    pub created_at: UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateEvaluation {
    pub submission_id: Uuid,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Regrade {
    pub target_release_id: Option<Uuid>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Accepted,
    WrongAnswer,
    Partial,
    RuntimeError,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TestStatus {
    Passed,
    Failed,
    Skipped,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Score {
    #[schemars(extend("pattern" = "^(0|[1-9][0-9]*)(\\.[0-9]{1,6})?$"))]
    pub earned: String,
    #[schemars(extend("pattern" = "^(0|[1-9][0-9]*)(\\.[0-9]{1,6})?$"))]
    pub max: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TestResult {
    pub name: String,
    pub status: TestStatus,
    pub feedback: Option<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResultArtifact {
    pub path: String,
    pub media_type: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvaluationResult {
    #[schemars(extend("const" = "1"))]
    pub version: String,
    pub verdict: Verdict,
    pub score: Score,
    pub tests: Vec<TestResult>,
    pub artifacts: Vec<ResultArtifact>,
    pub feedback: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Evaluation {
    pub id: Uuid,
    pub experiment_id: Uuid,
    pub submission_id: Uuid,
    pub source_release_id: Uuid,
    pub target_release_id: Uuid,
    pub resource_id: Option<Uuid>,
    pub status: String,
    pub diagnostic_code: Option<String>,
    pub result: Option<EvaluationResult>,
    pub created_at: UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdjustGrade {
    pub earned: String,
    /// Required only on the first manual review of an ungraded attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<String>,
    pub reason: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateAppeal {
    pub request: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResolveAppeal {
    pub response: String,
    pub regrade: bool,
    pub target_release_id: Option<Uuid>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Grade {
    pub assignment_id: Uuid,
    pub submission_id: Option<Uuid>,
    pub attempt_id: Option<Uuid>,
    pub score: Option<Score>,
    pub adjustment_id: Option<Uuid>,
    pub superseded_adjustment_ids: Vec<Uuid>,
    pub pending: bool,
    /// Whether the score is visible to the student under the release policy.
    pub released: bool,
    /// Sum of manual rubric scores on the graded attempt, when any.
    pub manual: Option<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CourseMember {
    pub id: Uuid,
    pub course_id: Uuid,
    pub issuer: String,
    pub subject_id: String,
    pub role: CourseRole,
    pub created_at: UtcTimestamp,
    #[serde(default)]
    pub section_ids: Vec<Uuid>,
    pub student_number: Option<String>,
    pub display_name: Option<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    pub id: Uuid,
    pub course_id: Uuid,
    pub name: String,
    pub project_id: Uuid,
    pub members: Vec<Subject>,
    pub created_at: UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GradeAdjustment {
    pub id: Uuid,
    pub attempt_id: Uuid,
    pub earned: String,
    pub max: String,
    pub reason: String,
    pub actor: String,
    pub actor_issuer: String,
    /// No trusted score exists before the first manual review.
    pub previous_grade: Option<Score>,
    pub created_at: UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Appeal {
    pub id: Uuid,
    pub submission_id: Uuid,
    pub actor: String,
    pub actor_issuer: String,
    pub status: String,
    pub request: String,
    pub response: Option<String>,
    pub regrade_attempt_id: Option<Uuid>,
    pub resolved_by: Option<String>,
    pub resolved_issuer: Option<String>,
    pub resolved_at: Option<UtcTimestamp>,
    pub created_at: UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Accepted {
    pub operation_id: Uuid,
    pub status: String,
    pub status_url: String,
    pub object_id: Uuid,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Operation {
    pub operation_id: Uuid,
    pub project_id: Option<Uuid>,
    pub billing_project_id: Option<Uuid>,
    pub scope: serde_json::Value,
    pub actor: String,
    pub actor_issuer: String,
    pub client_id: String,
    pub object_id: Uuid,
    pub action: String,
    pub status: crate::platform::OperationStatus,
    pub result: Option<serde_json::Value>,
    pub intent: Option<serde_json::Value>,
    pub created_at: UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CopyCourse {
    pub name: Option<String>,
    pub term: Option<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RosterImport {
    /// `studentNumber,name,section,role` rows. A header row is optional.
    pub csv: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RosterImportResult {
    pub imported: u32,
    pub pending: u32,
    pub sections: u32,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetInvite {
    pub enabled: bool,
    #[serde(default)]
    pub reset: bool,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InviteState {
    pub enabled: bool,
    pub has_code: bool,
    /// Present only in the response that generated a new code; only its SHA-256
    /// is stored, so it can never be read back.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateSection {
    pub name: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Section {
    pub id: Uuid,
    pub course_id: Uuid,
    pub name: String,
    pub created_at: UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GradeRelease {
    pub experiment_id: Uuid,
    pub released_at: UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RubricScoreInput {
    pub rubric_item_id: String,
    pub score: String,
    pub comment: Option<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetRubricScores {
    pub attempt_id: Uuid,
    pub items: Vec<RubricScoreInput>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RubricScore {
    pub id: Uuid,
    pub attempt_id: Uuid,
    pub rubric_item_id: String,
    pub score: String,
    pub comment: Option<String>,
    pub grader: String,
    pub grader_issuer: String,
    pub at: UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RubricScoreSet {
    pub attempt_id: Uuid,
    pub items: Vec<RubricScore>,
    /// Sum of the manual items as a canonical decimal string.
    pub manual: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateExtension {
    /// Defaults to the experiment's newest release.
    pub release_id: Option<Uuid>,
    pub issuer: Option<String>,
    pub subject_id: Option<String>,
    pub group_id: Option<Uuid>,
    pub due_at: UtcTimestamp,
    pub reason: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Extension {
    pub id: Uuid,
    pub release_id: Uuid,
    pub issuer: String,
    pub subject_id: Option<String>,
    pub group_id: Option<Uuid>,
    pub due_at: UtcTimestamp,
    pub reason: String,
    pub granted_by: String,
    pub granted_by_issuer: String,
    pub created_at: UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResetAssignment {
    /// Explicitly confirm rebuilding the assignment environment.
    pub confirm: bool,
    /// If specified, must be the assignment's existing release.
    pub release_id: Option<Uuid>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ForceUpgrade {
    pub release_id: Uuid,
    /// Must be at least 24 hours from now so students can be warned.
    pub execute_at: UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ForceUpgradeResult {
    pub course_id: Uuid,
    pub release_id: Uuid,
    pub execute_at: UtcTimestamp,
    pub assignments: u32,
}
