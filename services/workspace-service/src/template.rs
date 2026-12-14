//! Template validation, declared-field parameter expansion and native spec fingerprints.
use contracts::workspace::{ResourceFingerprint, ResourceKind, TemplateInput, TemplateResource};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateViolation {
    pub path: String,
    pub message: String,
}
pub(super) fn violation(path: impl Into<String>, message: impl Into<String>) -> TemplateViolation {
    TemplateViolation {
        path: path.into(),
        message: message.into(),
    }
}
/// YAML and JSON import share precisely the public DTO; no second YAML model.
pub fn import_yaml(bytes: &[u8]) -> Result<TemplateInput, Vec<TemplateViolation>> {
    let template: TemplateInput =
        serde_yaml::from_slice(bytes).map_err(|error| vec![violation("/", error.to_string())])?;
    validate(&template)?;
    Ok(template)
}
/// Returns a deterministic topological order. Storage/network precede independent compute.
pub fn validate(template: &TemplateInput) -> Result<Vec<usize>, Vec<TemplateViolation>> {
    validate_graph(template, false)
}
/// Standalone additions use native Resource interface IDs. Only a full
/// immutable template may introduce a logical network dependency.
pub(crate) fn validate_graph(
    template: &TemplateInput,
    native_add: bool,
) -> Result<Vec<usize>, Vec<TemplateViolation>> {
    let mut errors = Vec::new();
    let routing_sample = !native_add && crate::routing_sample::images(template).is_some();
    if template.name.trim().is_empty() {
        errors.push(violation("/name", "must not be empty"));
    }
    if template.version.trim().is_empty() {
        errors.push(violation("/version", "must not be empty"));
    }
    if template
        .shared_directory
        .as_ref()
        .is_some_and(|directory| directory.size_gi_b == 0)
    {
        errors.push(violation("/sharedDirectory/sizeGiB", "must be positive"));
    }
    if template
        .shared_directory
        .as_ref()
        .is_some_and(|directory| directory.backing == contracts::resource::VolumeBacking::Network)
        && template
            .resources
            .iter()
            .any(|resource| resource.kind == ResourceKind::Container)
    {
        errors.push(violation(
            "/sharedDirectory/backing",
            "network backing requires every member to be a virtual machine",
        ));
    }
    let mut names = BTreeMap::new();
    for (index, resource) in template.resources.iter().enumerate() {
        if resource.name.is_empty()
            || resource.name == "project-work"
            || names.insert(resource.name.as_str(), index).is_some()
        {
            errors.push(violation(
                format!("/resources/{index}/name"),
                "logical name is empty, reserved or duplicated",
            ));
        }
        if !resource.spec.is_object() {
            errors.push(violation(
                format!("/resources/{index}/spec"),
                "must be an object",
            ));
        }
        if resource.kind == ResourceKind::Vm && !resource.guest_supports_virtiofs && !routing_sample {
            errors.push(violation(
                format!("/resources/{index}/guestSupportsVirtiofs"),
                "shared directory requires a virtiofs-capable guest",
            ));
        }
    }
    for (index, resource) in template.resources.iter().enumerate() {
        if !native_add || crate::managed_network::names(&resource.spec).next().is_some() {
            crate::managed_network::validate(template, index, &names, &mut errors);
        }
        let mut seen = BTreeSet::new();
        for (dependency, name) in resource.depends_on.iter().enumerate() {
            if !names.contains_key(name.as_str()) || !seen.insert(name) || name == &resource.name {
                errors.push(violation(
                    format!("/resources/{index}/dependsOn/{dependency}"),
                    "missing, duplicate or self dependency",
                ));
            }
        }
    }
    let mut assigned = BTreeSet::new();
    for (name, parameter) in &template.parameters {
        if name.is_empty() || parameter.fields.is_empty() {
            errors.push(violation(
                format!("/parameters/{name}"),
                "parameter name and fields are required",
            ));
        }
        for (index, field) in parameter.fields.iter().enumerate() {
            let path = format!("/parameters/{name}/fields/{index}");
            if field.pointer == "/interfaces" || field.pointer.starts_with("/interfaces/") {
                errors.push(violation(&path, "network interfaces cannot be supplied by parameters"));
            }
            if field.pointer.is_empty()
                || !field.pointer.starts_with('/')
                || !assigned.insert((&field.resource, &field.pointer))
            {
                errors.push(violation(
                    &path,
                    "field pointer must be non-root and uniquely declared",
                ));
            }
            if !names.get(field.resource.as_str()).is_some_and(|index| {
                template.resources[*index]
                    .spec
                    .pointer(&field.pointer)
                    .is_some()
            }) {
                errors.push(violation(
                    path,
                    "field does not exist in declared resource spec",
                ));
            }
        }
    }
    for ((left_resource, left), (right_resource, right)) in
        assigned.iter().zip(assigned.iter().skip(1))
    {
        if left_resource == right_resource
            && right
                .strip_prefix(left.as_str())
                .is_some_and(|suffix| suffix.starts_with('/'))
        {
            errors.push(violation(
                "/parameters",
                "Parameter field targets must not overlap",
            ));
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let mut remaining: BTreeSet<_> = (0..template.resources.len()).collect();
    let mut resolved = BTreeSet::new();
    let mut order = Vec::with_capacity(remaining.len());
    while !remaining.is_empty() {
        let next = remaining
            .iter()
            .copied()
            .filter(|index| {
                template.resources[*index]
                    .depends_on
                    .iter()
                    .all(|name| resolved.contains(name.as_str()))
            })
            .min_by_key(|index| (priority(template.resources[*index].kind), *index));
        let Some(index) = next else {
            return Err(remaining
                .iter()
                .map(|index| violation(format!("/resources/{index}/dependsOn"), "dependency cycle"))
                .collect());
        };
        remaining.remove(&index);
        resolved.insert(template.resources[index].name.as_str());
        order.push(index);
    }
    Ok(order)
}
const fn priority(kind: ResourceKind) -> u8 {
    match kind {
        ResourceKind::Volume | ResourceKind::Network => 0,
        _ => 1,
    }
}
/// Values replace only explicit existing pointers; no interpolation, scripts or implicit paths.
pub fn instantiate(
    template: &TemplateInput,
    values: &BTreeMap<String, Value>,
) -> Result<Vec<TemplateResource>, Vec<TemplateViolation>> {
    let order = validate(template)?;
    let mut errors = Vec::new();
    for key in values
        .keys()
        .filter(|key| !template.parameters.contains_key(*key))
    {
        errors.push(violation(
            format!("/parameters/{key}"),
            "undeclared parameter",
        ));
    }
    let mut resources = order
        .into_iter()
        .map(|index| template.resources[index].clone())
        .collect::<Vec<_>>();
    for (name, parameter) in &template.parameters {
        let Some(value) = values.get(name).or(parameter.default.as_ref()) else {
            errors.push(violation(
                format!("/parameters/{name}"),
                "required parameter is missing",
            ));
            continue;
        };
        for field in &parameter.fields {
            if let Some(target) = resources
                .iter_mut()
                .find(|resource| resource.name == field.resource)
                .and_then(|resource| resource.spec.pointer_mut(&field.pointer))
            {
                *target = value.clone();
            } else {
                errors.push(violation(
                    format!("/parameters/{name}"),
                    "Declared field no longer exists after parameter expansion",
                ));
            }
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(resources)
}
/// Deliberately excludes status and resourceVersion; metadata.generation and spec are authoritative.
pub fn fingerprint(manifest: &Value) -> Result<ResourceFingerprint, TemplateViolation> {
    let generation = manifest
        .pointer("/metadata/generation")
        .and_then(Value::as_i64)
        .ok_or_else(|| {
            violation(
                "/metadata/generation",
                "Resource manifest has no observed generation",
            )
        })?;
    let spec = manifest
        .get("spec")
        .ok_or_else(|| violation("/spec", "Resource manifest has no native spec"))?;
    let bytes = serde_jcs::to_vec(spec).map_err(|error| violation("/spec", error.to_string()))?;
    Ok(ResourceFingerprint {
        generation,
        spec_sha256: format!("{:x}", Sha256::digest(bytes)),
    })
}
