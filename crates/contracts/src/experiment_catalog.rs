use crate::experiment::{
    Accepted, AdjustGrade, Appeal, Assignment, CopyCourse, Course, CourseMember, CreateAppeal,
    CreateAssignment, CreateCourse, CreateEvaluation, CreateExtension, CreateExperiment, CreateGroup,
    CreateSection, CreateSubmission, Evaluation, EvaluationResult, Experiment, Extension,
    ForceUpgrade, ForceUpgradeResult, Grade, GradeAdjustment, GradeRelease, Group, InviteState,
    Operation, PreviewExperiment, PublishRelease, Regrade, Release, ResetAssignment, ResolveAppeal,
    RosterImport, RosterImportResult, RubricScore, RubricScoreSet, Section, SetCourseMember,
    SetInvite, SetRubricScores, Submission,
};
use schemars::{JsonSchema, schema_for};
use serde_json::{Value, json};
pub struct Route {
    pub id: &'static str,
    pub method: &'static str,
    pub path: &'static str,
    pub body: Option<&'static str>,
    pub response: &'static str,
    pub status: u16,
    pub list: bool,
}
macro_rules! r {
    ($id:literal,$method:literal,$path:literal,$body:expr,$response:literal,$status:literal,$list:literal) => {
        Route {
            id: $id,
            method: $method,
            path: $path,
            body: $body,
            response: $response,
            status: $status,
            list: $list,
        }
    };
}
#[rustfmt::skip]
pub const EXPERIMENT_ROUTES: &[Route] = &[
    r!("experimentListCourses", "get", "/api/v1/courses", None, "ExperimentCoursePage", 200, true),
    r!("experimentCreateCourse", "post", "/api/v1/courses", Some("ExperimentCreateCourse"),
        "ExperimentCourse",
        201,
        false
    ),
    r!("experimentListMembers", "get", "/api/v1/courses/{id}/members", None, "ExperimentMemberPage", 200, true),
    r!("experimentSetMember", "post", "/api/v1/courses/{id}/members", Some("ExperimentSetMember"),
        "ExperimentMember",
        200,
        false
    ),
    r!("experimentRemoveMember", "post", "/api/v1/courses/{id}/members/remove", Some("ExperimentRemoveMember"), "ExperimentMember", 200, false),
    r!("experimentListGroups", "get", "/api/v1/courses/{id}/groups", None, "ExperimentGroupPage", 200, true),
    r!("experimentCreateGroup", "post", "/api/v1/courses/{id}/groups", Some("ExperimentCreateGroup"),
        "ExperimentGroup",
        201,
        false
    ),
    r!("experimentList", "get", "/api/v1/experiments", None, "ExperimentPage", 200, true),
    r!("experimentCreate", "post", "/api/v1/experiments", Some("ExperimentCreate"),
        "Experiment",
        201,
        false
    ),
    r!("experimentGet", "get", "/api/v1/experiments/{id}", None, "Experiment", 200, false),
    r!("experimentListReleases", "get", "/api/v1/experiments/{id}/releases", None, "ExperimentReleasePage", 200, true),
    r!("experimentPublishRelease", "post", "/api/v1/experiments/{id}/releases", Some("ExperimentPublishRelease"),
        "ExperimentRelease",
        201,
        false
    ),
    r!("experimentPreview", "post", "/api/v1/experiments/{id}/preview", Some("ExperimentPreview"),
        "ExperimentAccepted",
        202,
        false
    ),
    r!("experimentListAssignments", "get", "/api/v1/experiments/{id}/assignments", None, "ExperimentAssignmentPage", 200, true),
    r!("experimentCreateAssignment", "post", "/api/v1/experiments/{id}/assignments", Some("ExperimentCreateAssignment"),
        "ExperimentAccepted",
        202,
        false
    ),
    r!("experimentListSubmissions", "get", "/api/v1/experiments/{id}/submissions", None, "ExperimentSubmissionPage", 200, true),
    r!("experimentSubmit", "post", "/api/v1/experiments/{id}/submissions", Some("ExperimentCreateSubmission"),
        "ExperimentAccepted",
        202,
        false
    ),
    r!("experimentGradebook", "get", "/api/v1/experiments/{id}/gradebook", None, "ExperimentGradePage", 200, true),
    r!("experimentExportGradebook", "get", "/api/v1/experiments/{id}/gradebook/export", None, "ExperimentGradePage", 200, true),
    r!("experimentListEvaluations", "get", "/api/v1/evaluations", None, "ExperimentEvaluationPage", 200, true),
    r!("experimentEvaluate", "post", "/api/v1/evaluations", Some("ExperimentCreateEvaluation"),
        "ExperimentAccepted",
        202,
        false
    ),
    r!("experimentGetEvaluation", "get", "/api/v1/evaluations/{id}", None, "ExperimentEvaluation", 200, false),
    r!("experimentCancelEvaluation", "post", "/api/v1/evaluations/{id}/cancel", None, "ExperimentAccepted", 202, false),
    r!("experimentRegrade", "post", "/api/v1/evaluations/{id}/regrade", Some("ExperimentRegrade"),
        "ExperimentAccepted",
        202,
        false
    ),
    r!("experimentAdjustGrade", "post", "/api/v1/experiments/{id}/gradebook/{attemptId}", Some("ExperimentAdjustGrade"),
        "ExperimentAdjustment",
        201,
        false
    ),
    r!("experimentGetSubmission", "get", "/api/v1/submissions/{id}", None, "ExperimentSubmission", 200, false),
    r!("experimentListAppeals", "get", "/api/v1/submissions/{id}/appeals", None, "ExperimentAppealPage", 200, true),
    r!("experimentAppeal", "post", "/api/v1/submissions/{id}/appeals", Some("ExperimentCreateAppeal"),
        "ExperimentAppeal",
        201,
        false
    ),
    r!("experimentResolveAppeal", "post", "/api/v1/appeals/{id}/resolve", Some("ExperimentResolveAppeal"),
        "ExperimentAppeal",
        200,
        false
    ),
    r!("experimentGetOperation", "get", "/api/v1/experiments/operations/{id}", None, "ExperimentOperation", 200, false),
    r!("experimentGetCourse", "get", "/api/v1/courses/{id}", None, "ExperimentCourse", 200, false),
    r!("experimentCopyCourse", "post", "/api/v1/courses/{id}/copy", Some("ExperimentCopyCourse"),
        "ExperimentCourse",
        201,
        false
    ),
    r!("experimentArchiveCourse", "post", "/api/v1/courses/{id}/archive", None, "ExperimentCourse", 200, false),
    r!("experimentImportRoster", "post", "/api/v1/courses/{id}/roster/import", Some("ExperimentRosterImport"),
        "ExperimentRosterImportResult",
        200,
        false
    ),
    r!("experimentGetInvite", "get", "/api/v1/courses/{id}/invite", None, "ExperimentInvite", 200, false),
    r!("experimentSetInvite", "post", "/api/v1/courses/{id}/invite", Some("ExperimentSetInvite"),
        "ExperimentInvite",
        200,
        false
    ),
    r!("experimentListSections", "get", "/api/v1/courses/{id}/sections", None, "ExperimentSectionPage", 200, true),
    r!("experimentCreateSection", "post", "/api/v1/courses/{id}/sections", Some("ExperimentCreateSection"),
        "ExperimentSection",
        201,
        false
    ),
    r!("experimentForceUpgrade", "post", "/api/v1/courses/{id}/force-upgrade", Some("ExperimentForceUpgrade"),
        "ExperimentForceUpgradeResult",
        202,
        false
    ),
    r!("experimentReleaseGrades", "post", "/api/v1/experiments/{id}/grades/release", None, "ExperimentGradeRelease", 200, false),
    r!("experimentSetRubricScores", "post", "/api/v1/experiments/{id}/rubric-scores", Some("ExperimentSetRubricScores"),
        "ExperimentRubricScores",
        200,
        false
    ),
    r!("experimentListExtensions", "get", "/api/v1/experiments/{id}/extensions", None, "ExperimentExtensionPage", 200, true),
    r!("experimentGrantExtension", "post", "/api/v1/experiments/{id}/extensions", Some("ExperimentCreateExtension"),
        "ExperimentExtension",
        201,
        false
    ),
    r!("experimentGetAssignment", "get", "/api/v1/assignments/{id}", None, "ExperimentAssignment", 200, false),
    r!("experimentResetAssignment", "post", "/api/v1/assignments/{id}/reset", Some("ExperimentResetAssignment"),
        "ExperimentAccepted",
        202,
        false
    ),
];
pub fn apply(doc: &mut Value, internal: bool) -> Result<(), serde_json::Error> {
    if internal {
        register::<crate::experiment::TemplateCourses>(doc, "TemplateCourses")?;
        doc["components"]["securitySchemes"]["forwardedCaller"] =
            json!({"type":"apiKey","in":"header","name":"x-labweaver-caller-token"});
        doc["paths"]["/internal/v1/template-courses"] = json!({"get":{
            "operationId":"experimentTemplateCourses","tags":["Experiment"],
            "security":[{"serviceJwt":[],"forwardedCaller":[]}],
            "responses":{
                "200":{"description":"Course template scopes for the verified caller, requested by Workspace or Resource",
                    "content":{"application/json":{"schema":{"$ref":"#/components/schemas/TemplateCourses"}}}},
                "401":{"$ref":"#/components/responses/Problem"},
                "403":{"$ref":"#/components/responses/Problem"}
            }
        }});
        register::<crate::platform::BillingBindings>(doc, "BillingBindings")?;
        doc["paths"]["/internal/v1/billing-bindings"] = json!({"get":{"operationId":"experimentBillingBindings","tags":["Experiment"],"security":[{"serviceJwt":[]}],"responses":{"200":{"description":"Actual course payer bindings; only the Resource service identity may read","content":{"application/json":{"schema":{"$ref":"#/components/schemas/BillingBindings"}}}},"401":{"$ref":"#/components/responses/Problem"},"403":{"$ref":"#/components/responses/Problem"}}}});
        return Ok(());
    }
    macro_rules! reg {
        ($name:literal,$ty:ty) => {
            register::<$ty>(doc, $name)?;
        };
    }
    reg!("ExperimentCourse", Course);
    reg!("ExperimentCreateCourse", CreateCourse);
    reg!("ExperimentSetMember", SetCourseMember);
    reg!("ExperimentRemoveMember", crate::experiment::Subject);
    reg!("ExperimentCreateGroup", CreateGroup);
    reg!("Experiment", Experiment);
    reg!("ExperimentCreate", CreateExperiment);
    reg!("ExperimentRelease", Release);
    reg!("ExperimentPublishRelease", PublishRelease);
    reg!("ExperimentPreview", PreviewExperiment);
    reg!("ExperimentCreateAssignment", CreateAssignment);
    reg!("ExperimentAssignment", Assignment);
    reg!("ExperimentCreateSubmission", CreateSubmission);
    reg!("ExperimentSubmission", Submission);
    reg!("ExperimentCreateEvaluation", CreateEvaluation);
    reg!("ExperimentEvaluation", Evaluation);
    reg!("ExperimentRegrade", Regrade);
    reg!("ExperimentResult", EvaluationResult);
    reg!("ExperimentAdjustGrade", AdjustGrade);
    reg!("ExperimentCreateAppeal", CreateAppeal);
    reg!("ExperimentResolveAppeal", ResolveAppeal);
    reg!("ExperimentGrade", Grade);
    reg!("ExperimentCoursePage", crate::platform::Page<Course>);
    reg!("ExperimentPage", crate::platform::Page<Experiment>);
    reg!("ExperimentReleasePage", crate::platform::Page<Release>);
    reg!(
        "ExperimentAssignmentPage",
        crate::platform::Page<Assignment>
    );
    reg!(
        "ExperimentSubmissionPage",
        crate::platform::Page<Submission>
    );
    reg!(
        "ExperimentEvaluationPage",
        crate::platform::Page<Evaluation>
    );
    reg!("ExperimentGradePage", crate::platform::Page<Grade>);
    reg!("ExperimentMember", CourseMember);
    reg!("ExperimentGroup", Group);
    reg!("ExperimentAdjustment", GradeAdjustment);
    reg!("ExperimentAppeal", Appeal);
    reg!("ExperimentAccepted", Accepted);
    reg!("ExperimentOperation", Operation);
    reg!("ExperimentMemberPage", crate::platform::Page<CourseMember>);
    reg!("ExperimentGroupPage", crate::platform::Page<Group>);
    reg!("ExperimentAppealPage", crate::platform::Page<Appeal>);
    reg!("ExperimentCopyCourse", CopyCourse);
    reg!("ExperimentRosterImport", RosterImport);
    reg!("ExperimentRosterImportResult", RosterImportResult);
    reg!("ExperimentSetInvite", SetInvite);
    reg!("ExperimentInvite", InviteState);
    reg!("ExperimentCreateSection", CreateSection);
    reg!("ExperimentSection", Section);
    reg!("ExperimentSectionPage", crate::platform::Page<Section>);
    reg!("ExperimentGradeRelease", GradeRelease);
    reg!("ExperimentSetRubricScores", SetRubricScores);
    reg!("ExperimentRubricScore", RubricScore);
    reg!("ExperimentRubricScores", RubricScoreSet);
    reg!("ExperimentCreateExtension", CreateExtension);
    reg!("ExperimentExtension", Extension);
    reg!("ExperimentExtensionPage", crate::platform::Page<Extension>);
    reg!("ExperimentResetAssignment", ResetAssignment);
    reg!("ExperimentForceUpgrade", ForceUpgrade);
    reg!("ExperimentForceUpgradeResult", ForceUpgradeResult);
    for r in EXPERIMENT_ROUTES {
        let mut parameters = Vec::new();
        for segment in r.path.split('/') {
            if let Some(name) = segment.strip_prefix('{').and_then(|v| v.strip_suffix('}')) {
                parameters.push(json!({"name":name,"in":"path","required":true,"schema":{"type":"string","format":"uuid"}}));
            }
        }
        if r.list {
            parameters.push(
                json!({"name":"cursor","in":"query","required":false,"schema":{"type":"string"}}),
            );
            parameters.push(json!({"name":"limit","in":"query","required":false,"schema":{"type":"integer","minimum":1,"maximum":200,"default":50}}));
        }
        if r.method != "get" {
            parameters.push(json!({"name":"Idempotency-Key","in":"header","required":true,"schema":{"type":"string","minLength":1,"maxLength":128}}));
        }
        let content = if r.id == "experimentExportGradebook" {
            json!({"text/csv":{"schema":{"type":"string"}}})
        } else {
            json!({"application/json":{"schema":{"$ref":format!("#/components/schemas/{}",r.response)}}})
        };
        let mut op = json!({"operationId":r.id,"tags":["Experiment"],"security":[{"bearerJwt":[]},{"bffSession":[]}],"parameters":parameters,"responses":{r.status.to_string():{"description":"Authoritative teaching-domain response","content":content},"400":{"$ref":"#/components/responses/Problem"},"403":{"$ref":"#/components/responses/Problem"},"404":{"$ref":"#/components/responses/Problem"},"409":{"$ref":"#/components/responses/Problem"},"503":{"$ref":"#/components/responses/Problem"}}});
        if let Some(body) = r.body {
            op["requestBody"] = json!({"required":true,"content":{"application/json":{"schema":{"$ref":format!("#/components/schemas/{body}")}}}});
        }
        if doc["paths"][r.path].is_null() {
            doc["paths"][r.path] = json!({});
        }
        doc["paths"][r.path][r.method] = op;
    }
    Ok(())
}
fn register<T: JsonSchema>(doc: &mut Value, name: &str) -> Result<(), serde_json::Error> {
    let encoded =
        serde_json::to_string(&schema_for!(T))?.replace("#/$defs/", "#/components/schemas/");
    let mut schema: Value = serde_json::from_str(&encoded)?;
    if let Some(obj) = schema.as_object_mut() {
        obj.remove("$schema");
        if let Some(Value::Object(defs)) = obj.remove("$defs") {
            for (name, mut value) in defs {
                normalize(&mut value);
                doc["components"]["schemas"][name] = value;
            }
        }
    }
    normalize(&mut schema);
    doc["components"]["schemas"][name] = schema;
    Ok(())
}
fn normalize(schema: &mut Value) {
    match schema {
        Value::Bool(true) => {
            *schema =
                json!({"type":["array","boolean","integer","null","number","object","string"]});
        }
        Value::Bool(false) => *schema = json!({"allOf":[{"type":"string"},{"type":"number"}]}),
        Value::Object(object) => {
            for (key, value) in object {
                match key.as_str() {
                    "properties" | "patternProperties" | "$defs" | "dependentSchemas" => {
                        if let Value::Object(properties) = value {
                            for property in properties.values_mut() {
                                normalize(property);
                            }
                        }
                    }
                    "allOf" | "anyOf" | "oneOf" | "prefixItems" => {
                        if let Value::Array(items) = value {
                            for item in items {
                                normalize(item);
                            }
                        }
                    }
                    "items" | "not" | "if" | "then" | "else" | "contains" | "propertyNames" => {
                        normalize(value);
                    }
                    "additionalProperties" | "unevaluatedProperties" if value.is_object() => {
                        normalize(value);
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}
