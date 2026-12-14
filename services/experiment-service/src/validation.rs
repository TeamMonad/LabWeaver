use crate::Error;
use contracts::experiment::{AdjustGrade, CreateCourse, EvaluationResult, PublishRelease};
use rust_decimal::Decimal;
pub fn text(value: &str, max: usize) -> Result<(), Error> {
    if value.trim().is_empty() || value.len() > max || value.contains('\0') {
        return Err(Error::invalid("Text is empty or exceeds its limit"));
    }
    Ok(())
}
pub fn path(value: &str) -> Result<(), Error> {
    if value.is_empty()
        || value.len() > 4096
        || value.starts_with('/')
        || value
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == "..")
        || value.chars().any(char::is_control)
    {
        return Err(Error::invalid("Expected a relative path without traversal"));
    }
    Ok(())
}
pub fn paths(values: &[String]) -> Result<(), Error> {
    if values.is_empty() || values.len() > 64 {
        return Err(Error::invalid("Select 1 to 64 task inputs"));
    }
    let mut seen = std::collections::BTreeSet::new();
    for p in values {
        path(p)?;
        if p.len() > 96 {
            return Err(Error::invalid("Task input paths must not exceed 96 bytes"));
        }
        if !seen.insert(p) {
            return Err(Error::invalid("Duplicate selected path"));
        }
    }
    Ok(())
}
pub(crate) fn course(b: &CreateCourse) -> Result<(), Error> {
    text(&b.name, 200)?;
    if b.name.chars().count() > 120 || b.name.chars().any(char::is_control) {
        return Err(Error::invalid("Invalid course project name"));
    }
    if b.concurrency_cap.is_some_and(|value| !(0..=1000).contains(&value)) {
        return Err(Error::invalid("concurrencyCap must be 0..1000"));
    }
    if b.group_min.is_some_and(|n| n < 1)
        || b.group_max.is_some_and(|n| n < b.group_min.unwrap_or(1))
    {
        return Err(Error::invalid("Group sizes must satisfy 1 <= groupMin <= groupMax"));
    }
    Ok(())
}
pub(crate) fn selected(paths: &[String], expected: &[String]) -> Result<(), Error> {
    self::paths(paths)?;
    if paths.len() != expected.len() || !expected.iter().all(|path| paths.contains(path)) {
        return Err(Error::invalid("Submit exactly the files requested by the release"));
    }
    Ok(())
}
pub fn release(r: &PublishRelease) -> Result<(), Error> {
    text(&r.title, 200)?;
    text(&r.instructions, 1024 * 1024)?;
    if r.opens_at >= r.due_at || r.late_until.is_some_and(|t| t <= r.due_at) {
        return Err(Error::invalid(
            "Release window must have opensAt < dueAt < lateUntil",
        ));
    }
    if r.grader.resources.gpu.is_some() {
        return Err(Error::invalid("Evaluation tasks do not support GPU resources"));
    }
    let [source] = r.grader.input_paths.as_slice() else {
        return Err(Error::invalid("Select exactly the source file required by the grader"));
    };
    if contracts::experiment::grader_builtin(
        r.grader_template,
        &r.grader.argv,
        source,
        &r.grader.result_path,
        r.materials.len(),
    ).is_none() {
        return Err(Error::invalid("Unapproved grader template, command, source or materials"));
    }
    let Some((image, digest)) = r.grader.image.rsplit_once("@sha256:") else {
        return Err(Error::invalid(
            "Grader image must be pinned by SHA256 digest",
        ));
    };
    if image.is_empty()
        || digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(Error::invalid("Invalid grader image digest"));
    }
    if !(1..=86400).contains(&r.grader.timeout_seconds) {
        return Err(Error::invalid("Invalid grader timeout"));
    }
    path(&r.grader.result_path)?;
    if r.grader.result_path.len() > 96 || r.grader.result_path.starts_with(".lw-") {
        return Err(Error::invalid("Invalid evaluation result path"));
    }
    for value in [&r.grader.resources.cpu, &r.grader.resources.memory] {
        text(value, 64)?;
    }
    if let Some(pi) = &r.pi_model_settings {
        if let Some(url) = &pi.base_url {
            let url = reqwest::Url::parse(url).map_err(|_| Error::invalid("Invalid pi baseUrl"))?;
            if !["https", "http"].contains(&url.scheme())
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return Err(Error::invalid(
                    "pi baseUrl must not contain credentials, query or fragment",
                ));
            }
        }
        for val in [&pi.provider, &pi.model].into_iter().flatten() {
            text(val, 200)?;
        }
    }
    if r.eval_limit < 0 || r.eval_limit > 1000 {
        return Err(Error::invalid("evalLimit must be 0..1000"));
    }
    if r.rubric.len() > 100 {
        return Err(Error::invalid("At most 100 rubric items"));
    }
    let mut rubric_ids = std::collections::BTreeSet::new();
    for item in &r.rubric {
        text(&item.id, 128)?;
        text(&item.label, 200)?;
        if !rubric_ids.insert(item.id.as_str()) {
            return Err(Error::invalid("Duplicate rubric item id"));
        }
        decimal(&item.max)?;
    }
    Ok(())
}
pub fn decimal(value: &str) -> Result<Decimal, Error> {
    let (integer, fraction) = value
        .split_once('.')
        .map_or((value, None), |(i, f)| (i, Some(f)));
    if value.len() > 39
        || integer.is_empty()
        || !integer.bytes().all(|b| b.is_ascii_digit())
        || (integer.len() > 1 && integer.starts_with('0'))
        || fraction
            .is_some_and(|f| f.is_empty() || f.len() > 6 || !f.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(Error::invalid(
            "Score must be a nonnegative canonical decimal string",
        ));
    }
    Decimal::from_str_exact(value).map_err(|_| Error::invalid("Invalid decimal score"))
}
pub(crate) fn adjustment(request: &AdjustGrade, prior_max: Option<&str>) -> Result<String, Error> {
    text(&request.reason, 4000)?;
    let max = match (prior_max, request.max.as_deref()) {
        (None, Some(value)) | (Some(value), None) => decimal(value)?,
        (None, None) => return Err(Error::invalid("First manual review requires a maximum score")),
        (Some(_), Some(_)) => return Err(Error::invalid("Only the first manual review sets the maximum")),
    };
    if max <= Decimal::ZERO || decimal(&request.earned)? > max {
        return Err(Error::invalid("Score must be between zero and a positive maximum"));
    }
    Ok(max.normalize().to_string())
}
#[cfg(test)]
mod review_tests {
    use super::{AdjustGrade, adjustment};

    #[test]
    fn first_manual_grade_requires_a_positive_exact_scale_and_later_edits_cannot_replace_it() {
        let mut request = AdjustGrade { earned: "0".into(), max: None, reason: "Checked by staff".into() };
        assert!(adjustment(&request, None).is_err());
        for invalid in ["0", "-1", "NaN", "1.0000001", "99999999999999999999999999999.5"] {
            request.max = Some(invalid.into());
            assert!(adjustment(&request, None).is_err());
        }
        request.max = Some("1.000001".into());
        assert!(adjustment(&request, None).is_ok());
        assert!(adjustment(&request, Some("1")).is_err());
        request.max = None;
        request.earned = "1.000002".into();
        assert!(adjustment(&request, Some("1.000001")).is_err());
        request.earned = "1.000001".into();
        assert!(adjustment(&request, Some("1.000001")).is_ok());
    }
}
pub fn result(r: &EvaluationResult) -> Result<(), Error> {
    if r.version != "1" {
        return Err(Error::invalid("Unsupported evaluation result version"));
    }
    let earned = decimal(&r.score.earned)?;
    let max = decimal(&r.score.max)?;
    if earned < Decimal::ZERO || max < Decimal::ZERO || earned > max {
        return Err(Error::invalid("Score must satisfy 0 <= earned <= max"));
    }
    if r.tests.len() > 10000 || r.artifacts.len() > 1000 || r.feedback.len() > 1024 * 1024 {
        return Err(Error::invalid("Evaluation result exceeds limits"));
    }
    let mut names = std::collections::BTreeSet::new();
    for t in &r.tests {
        text(&t.name, 512)?;
        if !names.insert(&t.name) || t.feedback.as_ref().is_some_and(|f| f.len() > 65536) {
            return Err(Error::invalid("Invalid or duplicate test result"));
        }
    }
    for a in &r.artifacts {
        path(&a.path)?;
        text(&a.media_type, 200)?;
    }
    Ok(())
}
pub fn late(r: &PublishRelease, now: contracts::UtcTimestamp) -> Result<bool, Error> {
    if now < r.opens_at {
        return Err(Error::conflict("Experiment is not open"));
    }
    if now >= r.due_at {
        if r.late_until.is_none_or(|end| now >= end) {
            return Err(Error::conflict("Submission window is closed"));
        }
        return Ok(true);
    }
    Ok(false)
}
