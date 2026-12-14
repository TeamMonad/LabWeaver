//! Consumer-visible template validation and preview fingerprint behavior.
use contracts::workspace::*;
use serde_json::json;
use std::collections::BTreeMap;
use workspace_service::template;
fn template() -> TemplateInput {
    TemplateInput {
        name: "multi-resource".into(),
        version: "1".into(),
        visibility: TemplateVisibility::Platform,
        owner_id: None,
        parameters: BTreeMap::new(),
        shared_directory: None,
        resources: vec![
            TemplateResource {
                name: "worker".into(),
                kind: ResourceKind::Container,
                spec: json!({"env":{"PORT":"8080"}}),
                depends_on: vec!["disk".into()],
                delete_policy: DeletePolicy::Delete,
                guest_supports_virtiofs: false,
            },
            TemplateResource {
                name: "disk".into(),
                kind: ResourceKind::Volume,
                spec: json!({"diskGiB":5}),
                depends_on: vec![],
                delete_policy: DeletePolicy::Retain,
                guest_supports_virtiofs: false,
            },
        ],
    }
}
#[test]
fn published_scope_round_trips_once_at_the_top_level() -> Result<(), Box<dyn std::error::Error>> {
    let owner = uuid::Uuid::now_v7();
    let mut input = template();
    input.visibility = TemplateVisibility::Course;
    input.owner_id = Some(owner);
    let result = TemplateVersion {
        id: uuid::Uuid::now_v7(),
        template: input,
        created_at: "2026-01-01T00:00:00Z".into(),
    };
    let bytes = serde_json::to_vec(&result)?;
    let wire: serde_json::Value = contracts::parse_strict_json(&bytes)?;
    assert_eq!(wire["ownerId"], json!(owner));
    assert_eq!(wire["visibility"], "course");
    let decoded: TemplateVersion = serde_json::from_value(wire)?;
    let yaml = serde_yaml::to_string(&decoded.template)?;
    let imported = template::import_yaml(yaml.as_bytes()).map_err(|errors| format!("{errors:?}"))?;
    assert_eq!(imported.owner_id, Some(owner));
    assert_eq!(imported.visibility, TemplateVisibility::Course);
    Ok(())
}
#[test]
fn storage_precedes_dependent_compute() -> Result<(), Box<dyn std::error::Error>> {
    let input = template();
    let order = template::validate(&input).map_err(|errors| format!("{errors:?}"))?;
    assert_eq!(order, vec![1, 0]);
    Ok(())
}
#[test]
fn missing_duplicate_and_cyclic_dependencies_have_paths() {
    let mut input = template();
    input.resources[0].depends_on = vec!["missing".into()];
    let errors = template::validate(&input).err().unwrap_or_default();
    assert!(
        errors
            .iter()
            .any(|error| error.path == "/resources/0/dependsOn/0")
    );
    input.resources[0].depends_on = vec!["disk".into()];
    input.resources[1].depends_on = vec!["worker".into()];
    let errors = template::validate(&input).err().unwrap_or_default();
    assert!(
        errors
            .iter()
            .any(|error| error.path == "/resources/0/dependsOn")
    );
    input.resources[1].name = "worker".into();
    let errors = template::validate(&input).err().unwrap_or_default();
    assert!(errors.iter().any(|error| error.path == "/resources/1/name"));
}
#[test]
fn only_declared_existing_fields_are_substituted() -> Result<(), Box<dyn std::error::Error>> {
    let mut input = template();
    input.parameters.insert(
        "port".into(),
        Parameter {
            default: None,
            fields: vec![ParameterField {
                resource: "worker".into(),
                pointer: "/env/PORT".into(),
            }],
        },
    );
    let values = BTreeMap::from([("port".into(), json!("9090"))]);
    let resources =
        template::instantiate(&input, &values).map_err(|errors| format!("{errors:?}"))?;
    assert_eq!(resources[1].spec["env"]["PORT"], json!("9090"));
    assert!(
        template::instantiate(
            &input,
            &BTreeMap::from([("shell".into(), json!("$(rm -rf /)"))])
        )
        .is_err()
    );
    input
        .parameters
        .get_mut("port")
        .ok_or("missing parameter")?
        .fields[0]
        .pointer = "/does/not/exist".into();
    assert!(template::validate(&input).is_err());
    Ok(())
}
#[test]
fn shared_vm_rejects_guest_without_virtiofs() {
    let mut input = template();
    input.shared_directory = Some(SharedDirectory {
        size_gi_b: 5,
        backing: Default::default(),
    });
    input.resources[0].kind = ResourceKind::Vm;
    let errors = template::validate(&input).err().unwrap_or_default();
    assert!(
        errors
            .iter()
            .any(|error| error.path == "/resources/0/guestSupportsVirtiofs")
    );
}
#[test]
fn network_backing_requires_vm_only_members() {
    let mut input = template();
    input.shared_directory = Some(SharedDirectory {
        size_gi_b: 5,
        backing: contracts::resource::VolumeBacking::Network,
    });
    let errors = template::validate(&input).err().unwrap_or_default();
    assert!(
        errors
            .iter()
            .any(|error| error.path == "/sharedDirectory/backing")
    );
    input.resources[0].kind = ResourceKind::Vm;
    input.resources[0].guest_supports_virtiofs = true;
    input.resources[1].guest_supports_virtiofs = true;
    assert!(template::validate(&input).is_ok());
}
#[test]
fn named_interfaces_require_a_distinct_direct_subnet_dependency() -> Result<(), Box<dyn std::error::Error>> {
    let mut input = template();
    input.resources[1].kind = ResourceKind::Network;
    input.resources[1].spec = json!({"subnet":{"cidr":"192.168.40.0/24"}});
    input.resources[0].spec = json!({"interfaces":[{"name":"lan-a","networkName":"disk"}]});
    let planned = template::instantiate(&input, &BTreeMap::new()).map_err(|e| format!("{e:?}"))?;
    assert_eq!(planned[0].kind, ResourceKind::Network);
    assert_eq!(planned[1].spec["interfaces"][0]["networkName"], "disk");
    let bad = |input: &TemplateInput, path: &str| {
        let errors = template::validate(input).expect_err("invalid network graph was accepted");
        assert!(errors.iter().any(|e| e.path == path), "{errors:?}");
    };
    for (interfaces, path) in [
        (json!([{"name":"lan-a","networkName":"other"}]), "0/networkName"),
        (json!([{"name":"lan-a","networkName":"disk","networkId":null}]), "0/networkId"),
        (json!([{"name":"lan-a","networkId":uuid::Uuid::now_v7()}]), "0/networkId"),
        (json!([{"name":"lan-a","networkName":"disk"},{"name":"lan-a","networkName":"disk"}]), "1/name"),
        (json!([{"name":"lan-a","networkName":"disk"},{"name":"lan-b","networkName":"disk"}]), "1/networkName"),
    ] {
        let mut invalid = input.clone();
        invalid.resources[0].spec["interfaces"] = interfaces;
        bad(&invalid, &format!("/resources/0/spec/interfaces/{path}"));
    }
    let path = "/resources/0/spec/interfaces/0/networkName";
    let mut invalid = input.clone();
    invalid.resources[0].depends_on.clear();
    bad(&invalid, path);
    invalid = input.clone();
    invalid.resources[1].kind = ResourceKind::Volume;
    bad(&invalid, path);
    invalid = input.clone();
    invalid.resources[1].spec = json!({"link":{"endpoints":[
        {"resourceId":uuid::Uuid::now_v7(),"interfaceName":"p1"},
        {"resourceId":uuid::Uuid::now_v7(),"interfaceName":"p2"}]}});
    bad(&invalid, path);
    invalid = input.clone();
    invalid.resources[1].depends_on.push("worker".into());
    bad(&invalid, "/resources/0/dependsOn");
    let id = uuid::Uuid::now_v7().to_string();
    invalid = input.clone();
    invalid.resources[1].name = id.clone();
    invalid.resources[0].depends_on = vec![id.clone()];
    invalid.resources[0].spec["interfaces"][0]["networkName"] = json!(id);
    bad(&invalid, path);
    for pointer in ["/interfaces", "/interfaces/0", "/interfaces/0/networkName"] {
        input.parameters.insert("nic".into(), Parameter {
            default: Some(json!({"networkId":uuid::Uuid::now_v7()})),
            fields: vec![ParameterField { resource: "worker".into(), pointer: pointer.into() }],
        });
        bad(&input, "/parameters/nic/fields/0");
    }
    Ok(())
}
#[test]
fn yaml_uses_identical_dto_and_rejects_unknown_fields() -> Result<(), Box<dyn std::error::Error>> {
    let input = template();
    let yaml = serde_yaml::to_string(&input)?;
    let decoded = template::import_yaml(yaml.as_bytes()).map_err(|errors| format!("{errors:?}"))?;
    assert_eq!(serde_json::to_value(decoded)?, serde_json::to_value(input)?);
    assert!(
        template::import_yaml(format!("{yaml}\nunknownScript: echo unsafe\n").as_bytes()).is_err()
    );
    Ok(())
}
#[test]
fn status_only_does_not_invalidate_preview_but_generation_or_spec_does()
-> Result<(), Box<dyn std::error::Error>> {
    let original = json!({"metadata":{"generation":3,"resourceVersion":"10"},"spec":{"replicas":1},"status":{"readyReplicas":0}});
    let before = template::fingerprint(&original).map_err(|error| error.message)?;
    let mut updated = original.clone();
    updated["metadata"]["resourceVersion"] = json!("11");
    updated["status"]["readyReplicas"] = json!(1);
    assert_eq!(
        before,
        template::fingerprint(&updated).map_err(|error| error.message)?
    );
    updated["spec"]["replicas"] = json!(2);
    assert_ne!(
        before,
        template::fingerprint(&updated).map_err(|error| error.message)?
    );
    updated = original;
    updated["metadata"]["generation"] = json!(4);
    assert_ne!(
        before,
        template::fingerprint(&updated).map_err(|error| error.message)?
    );
    Ok(())
}
