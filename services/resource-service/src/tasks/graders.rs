use super::{ApiState, Error, ImageKind, InputArtifact, OwnerService, TaskSpec, input_artifact, input_rows};
use crate::{api::MutationJson, identity::{Access, Actor}, profile, settings::BuiltinImage};
use artifact_store::ImmutableObjectStore;
use axum::{Extension, extract::State};
use contracts::experiment::{GraderCheck, GraderTemplate, grader_builtin};
use http::StatusCode;
use serde::Deserialize;
use sqlx::{PgPool, Row, postgres::PgRow};
use std::{collections::BTreeSet, sync::Arc};

const MAX_CASES_BYTES: u64 = 2 * 1024 * 1024;

fn approved(
    images: &[BuiltinImage],
    image: &str,
    template: GraderTemplate,
    argv: &[String],
    source: &str,
    result: &str,
    materials: usize,
) -> Result<&'static str, Error> {
    let name = grader_builtin(template, argv, source, result, materials)
        .ok_or_else(|| Error::invalid("Unapproved grader template, command, source or materials"))?;
    if !crate::images::digest_image(image)
        || !images.iter().any(|i| {
            i.kind == ImageKind::Container && i.name == name && i.reference == image
        })
    {
        return Err(Error::unprocessable(
            "invalid_argument",
            "Grader digest is not approved in this deployment; publish a release with an approved image",
        ).with_field("grader.image", "Expected the complete deployed builtin digest"));
    }
    Ok(name)
}

pub(super) fn approved_task(
    images: &[BuiltinImage],
    template: GraderTemplate,
    spec: &TaskSpec,
) -> Result<&'static str, Error> {
    let evaluation = spec.evaluation.as_ref().ok_or_else(Error::forbidden)?;
    let [source] = spec.input_artifacts.as_slice() else {
        return Err(Error::invalid("Expected one frozen submission file"));
    };
    if !spec.env.is_empty() || source.size == 0 || spec.output_paths.as_slice() != std::slice::from_ref(&evaluation.result_path) {
        return Err(Error::invalid("Invalid grader environment, input or output"));
    }
    approved(images, &spec.image, template, &spec.argv, &source.path, &evaluation.result_path, evaluation.materials.len())
}

pub(super) async fn ready(pool: &PgPool, name: &str, image: &str) -> Result<(), Error> {
    let ready: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM resource.images WHERE source->'builtin'->>'name'=$1
           AND project_id IS NULL AND kind='container' AND status='ready' AND digest=$2)",
    ).bind(name).bind(image).fetch_one(pool).await?;
    if !ready {
        return Err(Error::conflict("Approved grader image is not ready or has been disabled"));
    }
    Ok(())
}

pub(super) fn private_cases(row: &PgRow) -> Result<InputArtifact, Error> {
    let file = input_artifact(row, row.try_get("name")?)?;
    if file.path != "cases.json" || !(1..=MAX_CASES_BYTES).contains(&file.size)
        || row.try_get::<Option<&str>, _>("submission")?.is_some()
    {
        return Err(Error::invalid("Expected a private, nonempty cases.json of at most 2 MiB"));
    }
    Ok(file)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cases {
    tests: Vec<Case>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Case {
    name: String,
    weight: serde_json::Value,
    argv: Option<Vec<String>>,
    stdin: Option<String>,
    expected_stdout: String,
    timeout_seconds: Option<u32>,
}
fn weight(value: &serde_json::Value) -> bool {
    let number;
    let text = match value {
        serde_json::Value::String(s) => s.as_str(),
        serde_json::Value::Number(n) => {
            number = n.to_string();
            &number
        }
        _ => return false,
    };
    let (whole, fraction) = text.split_once('.').map_or((text, None), |(a,b)| (a, Some(b)));
    !whole.is_empty() && whole.len() <= 18 && whole.bytes().all(|c| c.is_ascii_digit())
        && fraction.is_none_or(|f| (1..=6).contains(&f.len()) && f.bytes().all(|c| c.is_ascii_digit()))
        && text.bytes().any(|c| matches!(c, b'1'..=b'9'))
}
fn cases(bytes: &[u8], python: bool, timeout: u32) -> Result<(), Error> {
    let invalid = || Error::invalid("Invalid private cases.json: check test names, inputs, weights, expected output and timeouts");
    let cases: Cases = contracts::parse_strict_json(bytes).map_err(|_| invalid())?;
    if !(1..=10000).contains(&cases.tests.len()) {
        return Err(invalid());
    }
    let mut names = BTreeSet::new();
    let safe_arg = |s: &str| s.len() < 128 * 1024 && !s.contains('\0');
    for case in &cases.tests {
        let input = match (&case.argv, &case.stdin) {
            (Some(args), None) if python => {
                matches!(args.as_slice(), [program, file, ..] if program == "python3" && file == "solution.py")
                    && args.len() <= 128 && args.iter().all(|s| safe_arg(s))
            }
            (None, Some(stdin)) if !python => safe_arg(stdin),
            _ => false,
        };
        let seconds = case.timeout_seconds.unwrap_or(if python { 30 } else { 2 });
        if !input || !weight(&case.weight) || !(1..=timeout).contains(&seconds)
            || case.name.trim().is_empty() || case.name.len() > 512 || case.name.contains('\0')
            || !names.insert(&case.name) || case.expected_stdout.contains('\0')
        {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(crate) async fn validate(
    State(s): State<Arc<ApiState>>,
    Extension(actor): Extension<Actor>,
    MutationJson { typed: check, .. }: MutationJson<GraderCheck>,
) -> Result<StatusCode, Error> {
    // This route deliberately does not use service-only authentication. The
    // publisher must be able to write the *lab* project, not the student project.
    s.identity.owner_allowed(&actor, OwnerService::Experiment)?;
    if actor.caller.is_none() || actor.continuation.is_some() {
        return Err(Error::forbidden());
    }
    s.identity.authorize(&actor, check.project_id, Access::Mutate).await?;
    let grader = &check.grader;
    let [source] = grader.input_paths.as_slice() else {
        return Err(Error::invalid("Expected one grader source file"));
    };
    let name = approved(&s.platform.builtin_images, &grader.image, check.grader_template,
        &grader.argv, source, &grader.result_path, check.materials.len())?;
    ready(&s.store.pool, name, &grader.image).await?;
    if check.grader_template == GraderTemplate::VmProbe {
        return Err(Error::unprocessable("invalid_evidence", "A trusted managed VM deployment is required"));
    }
    if grader.resources.gpu.is_some()
        || !profile::valid_quantity(&grader.resources.cpu, false)
        || !profile::valid_quantity(&grader.resources.memory, true)
        || profile::cpu_millis(&grader.resources.cpu).is_none()
        || profile::memory_bytes(&grader.resources.memory).is_none()
        || !(1..=86400).contains(&grader.timeout_seconds)
    {
        return Err(Error::invalid("Expected valid Task CPU, memory and timeout without GPU"));
    }
    if check.grader_template == GraderTemplate::IoCases {
        let compile_or_default = if source == "solution.py" {
            if check.materials.is_empty() { 30 } else { 1 }
        } else { 20 };
        if grader.timeout_seconds < compile_or_default {
            return Err(Error::invalid("Grader timeout is shorter than a required execution timeout"));
        }
    }
    if !check.materials.is_empty() {
        let rows = input_rows(&s.store.pool, check.project_id, &check.materials).await?;
        let row = &rows[0];
        let input = private_cases(row)?;
        if row.try_get::<time::OffsetDateTime, _>("expires_at")? <= check.valid_through.get() {
            return Err(Error::invalid("Private cases must remain available through the submission deadline"));
        }
        let reference = contracts::ArtifactRef {
            artifact_id: input.artifact_id.to_string().parse().map_err(|_| Error::not_found())?,
            store_binding: s.worker.artifacts.binding().into(),
            object_version: row.try_get("object_version")?,
            size_bytes: input.size,
            media_type: row.try_get("media_type")?,
        };
        let file = s.worker.artifacts.read_verified_file(row.try_get("object_key")?, &reference)
            .await.map_err(crate::object_store)?;
        if file.sha256() != input.sha256 {
            return Err(Error::conflict("Private cases failed integrity verification"));
        }
        cases(&tokio::fs::read(file.path()).await?, source == "solution.py", grader.timeout_seconds)?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::cases;

    #[test]
    fn private_cases_cannot_substitute_a_program_or_a_nonpositive_weight() {
        let mut file = serde_json::json!({"tests":[{"name":"add","weight":"12.345678",
            "argv":["python3","solution.py","2","3"],"expectedStdout":"5"}]});
        assert!(cases(file.to_string().as_bytes(), true, 60).is_ok());
        assert!(cases(file.to_string().as_bytes(), false, 60).is_err());
        file["tests"][0]["argv"] = serde_json::json!(["sh","-c","echo 5"]);
        assert!(cases(file.to_string().as_bytes(), true, 60).is_err());
        file["tests"][0].as_object_mut().unwrap().remove("argv");
        file["tests"][0]["stdin"] = serde_json::json!("2 3\n");
        assert!(cases(file.to_string().as_bytes(), false, 60).is_ok());
        for weight in ["0", "-1", "NaN", "0.0000001"] {
            file["tests"][0]["weight"] = serde_json::json!(weight);
            assert!(cases(file.to_string().as_bytes(), false, 60).is_err());
        }
    }
}
