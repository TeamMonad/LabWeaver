use super::{*, lifecycle::{condition, ready}};
fn guest_access_problem(vmi: &Value) -> Option<(&'static str, &'static str)> {
    if vmi["status"]["phase"] != "Running"
        || !vmi["spec"]["accessCredentials"].as_array()?.iter().any(|credential| {
            credential["sshPublicKey"]["propagationMethod"]["qemuGuestAgent"].is_object()
        })
    {
        return None;
    }
    let confirmed = |kind: &str| {
        vmi["status"]["conditions"].as_array().is_some_and(|conditions| {
            conditions.iter().any(|c| c["type"] == kind && c["status"] == "True")
        })
    };
    if !confirmed("AgentConnected") {
        Some(("GuestAgentUnavailable", "Guest agent is not connected; SSH key updates are not confirmed"))
    } else if !confirmed("AccessCredentialsSynchronized") {
        Some(("GuestKeysPending", "Guest agent has not confirmed SSH key synchronization"))
    } else {
        None
    }
}

#[must_use]
pub fn vmi_observation(vmi: &DynamicObject) -> ResourceObservation {
    let status = &vmi.data["status"];
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let ips: BTreeSet<String> = status["interfaces"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|i| {
            i["ipAddresses"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(std::iter::once(&i["ipAddress"]))
                .filter_map(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    let blocked = condition(&vmi.data, "PodScheduled", "False")
        .or_else(|| condition(&vmi.data, "Synchronized", "False"))
        .or_else(|| condition(&vmi.data, "Paused", "True"))
        .or_else(|| condition(&vmi.data, "Ready", "False"));
    let (reason, message) = if status["phase"] == "Failed" {
        // The Failed phase alone cannot distinguish a guest panic from a
        // launcher or hypervisor failure.
        (
            text(&status["reason"]).or_else(|| Some("InstanceFailed".into())),
            condition_message(status)
                .or_else(|| blocked.and_then(condition_message))
                .or_else(|| Some("The virtual machine instance failed".into())),
        )
    } else if let Some(c) = blocked {
        (
            text(&c["reason"]).or_else(|| text(&c["type"])),
            condition_message(c),
        )
    } else if let Some((reason, message)) = guest_access_problem(&vmi.data) {
        (Some(reason.into()), Some(message.into()))
    } else {
        (text(&status["reason"]), condition_message(status))
    };
    ResourceObservation {
        phase: text(&status["phase"]),
        reason,
        message,
        node_name: text(&status["nodeName"]),
        ip_addresses: ips.into_iter().collect(),
    }
}
#[must_use]
pub fn disk_observation(disk: &DynamicObject) -> Option<ResourceObservation> {
    let status = &disk.data["status"];
    let phase = status["phase"].as_str().unwrap_or("Pending");
    if phase == "Succeeded" {
        return None;
    }
    let quota = status["conditions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| {
            c["status"] == "False"
                && c["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("exceeded quota"))
        });
    Some(quota.map_or_else(
        || {
            ResourceObservation {
                phase: Some("Provisioning".into()),
                reason: Some(phase.into()),
                message: status["progress"]
                    .as_str()
                    .map(|p| format!("System disk {phase} {p}")),
                node_name: None,
                ip_addresses: Vec::new(),
            }
        },
        |c| ResourceObservation {
            phase: Some("Pending".into()),
            reason: Some("quota_exceeded".into()),
            message: c["message"].as_str().map(str::to_owned),
            node_name: None,
            ip_addresses: Vec::new(),
        },
    ))
}
#[must_use]
pub fn quota_observation(object: &Value) -> Option<ResourceObservation> {
    let blocked = object["status"]["conditions"]
        .as_array()?
        .iter()
        .find(|c| {
            c["type"] == "Synchronized"
                && c["status"] == "False"
                && c["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("exceeded quota"))
        })?;
    Some(ResourceObservation {
        phase: Some("Pending".into()),
        reason: Some("quota_exceeded".into()),
        message: blocked["message"].as_str().map(str::to_owned),
        node_name: None,
        ip_addresses: Vec::new(),
    })
}
fn condition_message(condition: &Value) -> Option<String> {
    let text = condition["message"].as_str().filter(|s| !s.is_empty())?;
    Some(crate::catalog::truncate(
        &crate::diagnostics::redact_urls(text),
        crate::diagnostics::MAX_DETAIL,
    ))
}

#[must_use]
pub fn failure_observation(vm: &Value) -> Option<ResourceObservation> {
    let failure = condition(vm, "Failure", "True");
    if vm["status"]["printableStatus"] == "CrashLoopBackOff" {
        let count = vm["status"]["startFailure"]["consecutiveFailCount"].as_u64();
        return Some(ResourceObservation {
            phase: Some("Failed".into()),
            reason: Some("CrashLoopBackOff".into()),
            message: failure.and_then(condition_message).or_else(|| count.map(|n| {
                format!("KubeVirt is backing off after {n} consecutive instance startup failures")
            })),
            ..ResourceObservation::default()
        });
    }
    let failure = failure?;
    let message = failure["message"].as_str();
    let reason = if message.is_some_and(|m| m.contains("exceeded quota")) {
        Some("quota_exceeded".to_owned())
    } else {
        failure["reason"].as_str().map(str::to_owned)
    };
    Some(ResourceObservation {
        phase: Some("Pending".into()),
        reason,
        message: condition_message(failure),
        node_name: None,
        ip_addresses: Vec::new(),
    })
}
pub const PROJECTED_KINDS: [&str; 3] = ["VirtualMachine", "VirtualMachineInstance", "DataVolume"];
#[must_use]
pub fn vm_status(vm: &DynamicObject, vmi: Option<&DynamicObject>) -> &'static str {
    if ready(vm, vmi) {
        return "ready";
    }
    let phase = vmi.and_then(|v| v.data["status"]["phase"].as_str());
    match vm.data["status"]["printableStatus"].as_str() {
        Some("DataVolumeError" | "ErrorPvcNotFound" | "ErrorDataVolumeNotFound" | "ErrImagePull" | "ImagePullBackOff") => "failed",
        _ if vm.data["spec"]["runStrategy"] == "Halted" => {
            if vmi.is_none() { "stopped" } else { "creating" }
        }
        Some("Stopped") if matches!(phase, None | Some("Succeeded")) => "stopped",
        Some("CrashLoopBackOff") if matches!(phase, None | Some("Failed")) => "failed",
        Some("Unknown") => "unknown",
        // RerunOnFailure can replace a failed VMI without another user
        // operation. Surface the failure in observation, not a terminal write.
        _ => "creating",
    }
}
fn conditions(vm: &Value, vmi: Option<&DynamicObject>) -> Value {
    // Instance conditions must not survive a stop, disconnect or replacement.
    let guest = |c: &Value| matches!(
        c["type"].as_str(),
        Some("AgentConnected" | "AccessCredentialsSynchronized")
    );
    let instance = |c: &Value| guest(c) || matches!(
        c["type"].as_str(),
        Some("Ready" | "Paused" | "Synchronized" | "PodScheduled")
    );
    let mut conditions: Vec<_> = vm["status"]["conditions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| !instance(c))
        .map(|c| json!({"type":c["type"],"status":c["status"],"reason":c["reason"],"message":condition_message(c)}))
        .collect();
    if let Some(vmi) = vmi {
        conditions.extend(vmi.data["status"]["conditions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| instance(c) && !(c["type"] == "Ready" && c["status"] == "True"
                && (vmi.data["status"]["phase"] != "Running" || vmi.metadata.deletion_timestamp.is_some())))
            .map(|c| if guest(c) {
                json!({"type":c["type"],"status":c["status"]})
            } else {
                json!({"type":c["type"],"status":c["status"],"reason":c["reason"],"message":condition_message(c)})
            }));
    }
    Value::Array(conditions)
}
pub async fn project(
    worker: &Worker,
    update: &crate::controllers::ProjectionUpdate,
) -> Result<(), Error> {
    use crate::controllers::ObservedStatus;
    let id = update.resource.resource_id;
    let vm_event = update.resource.kind == "VirtualMachine";
    if update.status == ObservedStatus::Unknown
        || (vm_event && update.status == ObservedStatus::Deleted)
    {
        if vm_event {
            let status = if update.status == ObservedStatus::Deleted {
                "deleted"
            } else {
                "unknown"
            };
            sqlx::query("UPDATE resource.resource_projection p SET status=$2,last_observed_at=CASE WHEN $2='unknown' THEN p.last_observed_at ELSE now() END FROM resource.resource_locations l WHERE p.resource_id=$1 AND l.resource_id=p.resource_id AND l.kind='vm' AND l.cluster_id=$3 AND (l.uid IS NULL OR l.uid=$4)")
                .bind(id)
                .bind(status)
                .bind(worker.cluster_id)
                .bind(&update.resource.uid)
                .execute(&worker.store.pool)
                .await?;
        }
        return Ok(());
    }
    let Some(row) = sqlx::query("SELECT refs FROM resource.resource_locations WHERE resource_id=$1 AND kind='vm' AND cluster_id=$2")
        .bind(id)
        .bind(worker.cluster_id)
        .fetch_optional(&worker.store.pool)
        .await?
    else {
        return Ok(());
    };
    let refs: Vec<ResourceRef> = serde_json::from_value(row.try_get("refs")?)?;
    let Some(vm_ref) = refs.iter().find(|r| r.kind == "VirtualMachine") else {
        return Ok(());
    };
    let client = VmClient::new(worker.kube.clone());
    let Some(vm) = (if vm_event && update.resource.uid == vm_ref.uid {
        match update.object.as_deref() {
            Some(object) => Some(object.clone()),
            None => client.observe(vm_ref).await?,
        }
    } else {
        client.observe(vm_ref).await?
    }) else {
        return Ok(());
    };
    let vm_value = serde_json::to_value(&vm)?;
    let vmi = client.vmi(vm_ref).await?;
    let quota = vmi
        .as_ref()
        .and_then(|vmi| quota_observation(&vmi.data))
        .or_else(|| quota_observation(&vm_value));
    let status = vm_status(&vm, vmi.as_ref());
    let observation = if quota.is_some() {
        quota
    } else if let Some(vmi) = &vmi {
        let mut observed = vmi_observation(vmi);
        if observed.phase.as_deref() == Some("Failed")
            && update.resource.kind == "VirtualMachineInstance"
            && vmi.metadata.uid.as_deref() == Some(&update.resource.uid)
        {
            tracing::warn!(
                event = "resource.vm.instance_failed",
                resource_id = %id, vm_uid = %vm_ref.uid, vmi_uid = %update.resource.uid,
                node = observed.node_name.as_deref().unwrap_or_default()
            );
        }
        if status != "ready" && observed.reason.is_none()
            && vm_value["status"]["printableStatus"] != "CrashLoopBackOff"
            && let Some(failure) = failure_observation(&vm_value)
        {
            observed.reason = failure.reason;
            observed.message = failure.message;
        }
        Some(observed)
    } else if status == "stopped" {
        None
    } else if let Some(failure) = failure_observation(&vm_value) {
        Some(failure)
    } else if let Some(disk) = refs.iter().find(|r| r.kind == "DataVolume") {
        client
            .observe(disk)
            .await?
            .as_ref()
            .and_then(disk_observation)
    } else {
        None
    };
    sqlx::query("UPDATE resource.resource_projection p SET status=$2,conditions=$3,last_observed_at=now(),resource_version=$4,native_config=$5,observation=$6 FROM resource.resource_locations l WHERE p.resource_id=$1 AND l.resource_id=p.resource_id AND l.kind='vm' AND l.cluster_id=$7 AND (l.uid IS NULL OR l.uid=$8)")
        .bind(id)
        .bind(status)
        .bind(conditions(&vm_value, vmi.as_ref()))
        .bind(vm.resource_version())
        .bind(&vm_value)
        .bind(observation.map(serde_json::to_value).transpose()?)
        .bind(worker.cluster_id)
        .bind(&vm_ref.uid)
        .execute(&worker.store.pool)
        .await?;
    Ok(())
}

#[cfg(test)]
mod guest_access {
    use super::*;
    use super::super::placement::{initialization, interfaces};
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use kubevirt::VmAccess;

    fn key(byte: u8) -> String {
        let key = ssh_key::public::Ed25519PublicKey([byte; 32]);
        ssh_key::PublicKey::from(key).to_openssh().unwrap()
    }

    fn plan(capabilities: Option<VmImageCapabilities>, initialization: Initialization) -> VmPlan {
        let context = ResourceContext {
            resource_id: Uuid::from_u128(1),
            cluster_id: Uuid::from_u128(2),
            stage: container::Stage::Dev,
            owner: container::ResourceOwner {
                project_id: Uuid::from_u128(3),
                owner_service: OwnerService::Project,
                owner_id: Uuid::from_u128(3),
            },
            in_course_window: false,
        };
        VmPlan {
            context,
            spec: VmSpec {
                image_id: Uuid::from_u128(4),
                cpu: 2,
                memory: "4Gi".into(),
                firmware: Firmware::Bios,
                disk_bus: DiskBus::Virtio,
                system_disk: SystemDisk { size_gi_b: 20 },
                data_volumes: vec![],
                interfaces: interfaces(&[]),
                initialization,
                gpu: None,
                shared_directories: vec![],
            },
            bindings: VmBindings {
                data_source_name: "disk".into(),
                data_source_namespace: "images".into(),
                storage_class: "network".into(),
                architecture: "amd64".into(),
                image_capabilities: capabilities,
                routing_sample: None,
                routing_digest: None,
                claims: BTreeMap::new(),
                network_attachments: BTreeMap::new(),
                device: None,
                node_selector: BTreeMap::new(),
                template_annotations: BTreeMap::new(),
                access: None,
            },
        }
    }

    fn seed(plan: &VmPlan, field: &str) -> Value {
        let secret = plan.render_cloud_init().unwrap();
        let bytes = STANDARD.decode(secret.data["data"][field].as_str().unwrap()).unwrap();
        serde_yaml::from_slice(&bytes).unwrap()
    }

    #[test]
    fn managed_guest_never_keeps_a_static_copy_of_a_registered_key() -> Result<(), Error> {
        let registered = BTreeSet::from([key(1)]);
        let explicit = format!("{} different-comment", key(1));
        let init = initialization(registered, &[explicit], true)?;
        let mut vm = plan(Some(VmImageCapabilities {
            default_user: "debian".into(),
            guest_agent: true,
        }), init);
        let machine = vm.render_vm()?;
        let spec = &machine.data["spec"]["template"]["spec"];
        let credential = &spec["accessCredentials"][0]["sshPublicKey"];
        assert_eq!(credential["source"]["secret"]["secretName"], crate::keys::SECRET_NAME);
        assert_eq!(credential["propagationMethod"], json!({"qemuGuestAgent":{"users":["debian"]}}));
        let cloud = seed(&vm, "userdata");
        assert_eq!(cloud["user"], json!({"name":"debian"}));
        assert_eq!(cloud["ssh_pwauth"], false);
        assert!(cloud.get("ssh_authorized_keys").is_none());
        vm.spec.initialization.ssh_authorized_keys.push(key(2));
        assert!(vm.render_cloud_init().is_err());
        Ok(())
    }

    #[test]
    fn unmanaged_or_malformed_cli_keys_cannot_bypass_revocation() {
        let rejected = initialization(BTreeSet::from([key(1)]), &[key(2)], true).unwrap_err();
        assert_eq!(rejected.status, StatusCode::UNPROCESSABLE_ENTITY);
        for line in [
            "ssh-ed25519 AAA".to_owned(),
            format!("{}\n{}", key(1), key(2)),
            format!("command=\"id\" {}", key(1)),
        ] {
            assert!(initialization(BTreeSet::new(), &[line], false).is_err());
        }
    }

    #[test]
    fn undeclared_image_uses_its_own_login_and_a_deduplicated_creation_snapshot() -> Result<(), Error> {
        let registered = BTreeSet::from([key(1)]);
        let init = initialization(registered, &[format!("{} cli", key(1)), key(2)], false)?;
        let vm = plan(None, init);
        let objects = vm.render()?;
        let spec = &objects.last().unwrap().data["spec"]["template"]["spec"];
        assert!(spec.get("accessCredentials").is_none());
        let data = &spec["volumes"][1]["cloudInitNoCloud"];
        assert_eq!(data["secretRef"]["name"], objects[1].name_any());
        let cloud = seed(&vm, "userdata");
        assert!(cloud.get("user").is_none());
        let keys: Vec<String> = serde_json::from_value(cloud["ssh_authorized_keys"].clone())?;
        assert_eq!(keys.len(), 2);
        assert!(keys.contains(&key(1)) && keys.contains(&key(2)));
        Ok(())
    }

    #[test]
    fn empty_keys_allow_boot_in_either_mode_without_enabling_passwords() -> Result<(), Error> {
        for guest_agent in [false, true] {
            let vm = plan(Some(VmImageCapabilities {
                default_user: "cloud-user".into(),
                guest_agent,
            }), initialization(BTreeSet::new(), &[], guest_agent)?);
            let machine = vm.render_vm()?;
            let spec = &machine.data["spec"]["template"]["spec"];
            assert_eq!(spec.get("accessCredentials").is_some(), guest_agent);
            let cloud = seed(&vm, "userdata");
            assert_eq!(cloud["user"], json!({"name":"cloud-user"}));
            assert_eq!(cloud["ssh_pwauth"], false);
            assert!(cloud.get("ssh_authorized_keys").is_none());
        }
        Ok(())
    }

    #[test]
    fn tunnel_and_router_keep_distinct_return_paths_for_multus_guests() -> Result<(), Error> {
        let mut vm = plan(None, initialization(BTreeSet::new(), &[], false)?);
        let subnet = Uuid::from_u128(5);
        vm.spec.interfaces = interfaces(&[VmInterfaceRequest {
            name: "lab".into(),
            network_id: Some(subnet),
        }]);
        vm.bindings.network_attachments.insert(subnet, "lab".into());
        vm.bindings.access = Some(VmAccess {
            network_name: "project/access".into(),
            route_subnet: "172.16.192.0/27".into(),
            gateway: std::net::IpAddr::from([172,16,192,33]),
        });
        let machine = vm.render_vm()?;
        let devices = &machine.data["spec"]["template"]["spec"]["domain"]["devices"];
        let nics = devices["interfaces"].as_array().unwrap();
        assert_eq!(nics.iter().filter(|nic| nic.get("masquerade").is_some()).count(), 1);
        let data = seed(&vm, "networkdata");
        let ethernet = &data["ethernets"];
        for nic in nics {
            let cfg = &ethernet[nic["name"].as_str().unwrap()];
            assert_eq!(cfg["match"]["macaddress"], nic["macAddress"]);
            assert_eq!(cfg["dhcp4"], true);
            assert_eq!(cfg["optional"], true);
        }
        assert_eq!(ethernet["access"]["dhcp4-overrides"]["use-routes"], false);
        assert_eq!(ethernet["access"]["routes"], json!([
            {"to":"172.16.192.0/27","via":"172.16.192.33","on-link":true}
        ]));
        let networks = &machine.data["spec"]["template"]["spec"]["networks"];
        let cidr = networks[0]["pod"]["vmNetworkCIDR"].as_str().unwrap();
        let gateway = crate::attached_network::first_usable(cidr)?;
        let primary = &ethernet["default"];
        assert_eq!(primary["accept-ra"], false);
        assert_eq!(primary["dhcp6"], false);
        assert_eq!(primary["dhcp4-overrides"]["use-routes"], false);
        assert_eq!(primary["routes"][0]["to"], "0.0.0.0/0");
        assert_eq!(primary["routes"][0]["via"], gateway.to_string());
        assert_eq!(primary["addresses"], json!(["10.0.2.2/24"]));
        assert!(primary["routes"][0]["metric"].as_u64().unwrap()
            < ethernet["lab"]["dhcp4-overrides"]["route-metric"].as_u64().unwrap());
        Ok(())
    }

    #[test]
    fn running_is_not_proof_that_the_agent_can_update_keys() {
        let mut vmi = json!({
            "spec":{"accessCredentials":[{"sshPublicKey":{
                "propagationMethod":{"qemuGuestAgent":{"users":["cloud-user"]}}
            }}]},
            "status":{"phase":"Running","conditions":[
                {"type":"AccessCredentialsSynchronized","status":"True"}
            ]}
        });
        assert_eq!(guest_access_problem(&vmi).unwrap().0, "GuestAgentUnavailable");
        vmi["status"]["conditions"] = json!([
            {"type":"AgentConnected","status":"True"},
            {"type":"AccessCredentialsSynchronized","status":"False"}
        ]);
        assert_eq!(guest_access_problem(&vmi).unwrap().0, "GuestKeysPending");
        vmi["status"]["conditions"][1]["status"] = json!("True");
        assert!(guest_access_problem(&vmi).is_none());
    }

    #[test]
    fn power_state_does_not_mask_an_unready_or_replaced_guest() -> Result<(), CoreError> {
        let mut vm = network::dynamic("kubevirt.io/v1", "VirtualMachine", json!({
            "spec":{"runStrategy":"RerunOnFailure"},
            "status":{"printableStatus":"Running","ready":true,
                "conditions":[{"type":"Ready","status":"True"}]}
        }))?;
        let mut vmi = network::dynamic("kubevirt.io/v1", "VirtualMachineInstance", json!({
            "status":{"phase":"Running","conditions":[
                {"type":"Ready","status":"False","reason":"GuestNotRunning"}
            ]}
        }))?;
        assert_eq!(vm_status(&vm, None), "creating");
        assert_eq!(vm_status(&vm, Some(&vmi)), "creating");
        assert_eq!(vmi_observation(&vmi).reason.as_deref(), Some("GuestNotRunning"));
        assert_eq!(conditions(&vm.data, Some(&vmi))[0]["status"], "False");
        vmi.data["status"]["conditions"] = json!([{"type":"Ready","status":"True"}]);
        assert_eq!(vm_status(&vm, Some(&vmi)), "ready");
        vmi.data["status"]["phase"] = json!("Failed");
        assert_eq!(vm_status(&vm, Some(&vmi)), "creating");
        assert_eq!(vmi_observation(&vmi).reason.as_deref(), Some("InstanceFailed"));
        assert_eq!(conditions(&vm.data, Some(&vmi)), json!([]));
        vm.data["status"]["printableStatus"] = json!("CrashLoopBackOff");
        assert_eq!(vm_status(&vm, None), "failed");
        assert_eq!(failure_observation(&vm.data).unwrap().reason.as_deref(), Some("CrashLoopBackOff"));
        vmi.data["status"]["phase"] = json!("Scheduling");
        assert_eq!(vm_status(&vm, Some(&vmi)), "creating");
        vm.data["spec"]["runStrategy"] = json!("Halted");
        vm.data["status"]["printableStatus"] = json!("Running");
        assert_eq!(vm_status(&vm, Some(&vmi)), "creating");
        assert_eq!(vm_status(&vm, None), "stopped");
        vm.data["status"]["printableStatus"] = json!("DataVolumeError");
        assert_eq!(vm_status(&vm, None), "failed");
        Ok(())
    }

    #[test]
    fn sync_failure_is_diagnostic_and_never_exposes_url_parameters() -> Result<(), CoreError> {
        let vm = network::dynamic("kubevirt.io/v1", "VirtualMachine", json!({
            "status":{"printableStatus":"Running","ready":true}
        }))?;
        let vmi = network::dynamic("kubevirt.io/v1", "VirtualMachineInstance", json!({
            "status":{"phase":"Running","conditions":[
                {"type":"Ready","status":"True"},
                {"type":"Synchronized","status":"False","reason":"SyncFailed",
                 "message":"cannot import https://example.org/disk?query=hidden"}
            ]}
        }))?;
        let observation = vmi_observation(&vmi);
        assert_eq!(vm_status(&vm, Some(&vmi)), "creating");
        assert_eq!(observation.reason.as_deref(), Some("SyncFailed"));
        assert_eq!(observation.message.as_deref(), Some("cannot import https://example.org/disk"));
        assert!(!conditions(&vm.data, Some(&vmi)).to_string().contains("hidden"));
        Ok(())
    }

    #[test]
    fn stale_vm_conditions_cannot_claim_an_offline_guest_is_synced() -> Result<(), CoreError> {
        let vm = json!({"status":{"conditions":[
            {"type":"AgentConnected","status":"True"},
            {"type":"AccessCredentialsSynchronized","status":"True"}
        ]}});
        let instance = network::dynamic("kubevirt.io/v1", "VirtualMachineInstance", json!({
            "status":{"conditions":[{"type":"AccessCredentialsSynchronized","status":"False"}]}
        }))?;
        assert_eq!(conditions(&vm, Some(&instance)), json!([
            {"type":"AccessCredentialsSynchronized","status":"False"}
        ]));
        assert_eq!(conditions(&vm, None), json!([]));
        Ok(())
    }

    #[test]
    fn shared_directories_use_only_cloud_init_mounts_with_nofail_fstab_entries() -> Result<(), Error> {
        let mut vm = plan(None, initialization(BTreeSet::new(), &[], false)?);
        let cloud = seed(&vm, "userdata");
        assert!(cloud.get("mounts").is_none());
        assert!(cloud.get("runcmd").is_none());
        assert!(cloud.get("bootcmd").is_some());

        let first = Uuid::from_u128(7);
        let second = Uuid::from_u128(8);
        vm.spec.shared_directories = vec![
            SharedDirectory { resource_id: first, mount_path: "/workspace".into() },
        ];
        vm.bindings.claims.insert(first, "share-a".into());
        let cloud = seed(&vm, "userdata");
        assert!(cloud.get("runcmd").is_none());
        assert_eq!(cloud["mounts"], json!([
            ["share-0", "/workspace", "virtiofs", "defaults,nofail", "0", "0"]
        ]));

        vm.spec.shared_directories.push(SharedDirectory {
            resource_id: second,
            mount_path: "/srv/course:2026#数据".into(),
        });
        vm.bindings.claims.insert(second, "share-b".into());
        let cloud = seed(&vm, "userdata");
        assert!(cloud.get("runcmd").is_none());
        assert_eq!(cloud["mounts"], json!([
            ["share-0", "/workspace", "virtiofs", "defaults,nofail", "0", "0"],
            ["share-1", "/srv/course:2026#数据", "virtiofs", "defaults,nofail", "0", "0"]
        ]));
        let rendered = format!("#cloud-config\n{}", serde_yaml::to_string(&cloud).unwrap());
        let reparsed: Value = serde_yaml::from_str(&rendered).unwrap();
        assert_eq!(reparsed["mounts"][1][1], "/srv/course:2026#数据");
        assert!(reparsed.get("runcmd").is_none());

        vm.spec.shared_directories[1].mount_path = "/srv/with space".into();
        assert!(vm.render_cloud_init().is_err());
        vm.spec.shared_directories[1].mount_path = "/workspace".into();
        assert!(vm.render_cloud_init().is_err());
        Ok(())
    }

    #[test]
    fn nfs_system_disk_uses_native_io_without_touching_other_disks() -> Result<(), Error> {
        for storage_class in ["network", "lw-nfs-data"] {
            let mut vm = plan(None, initialization(BTreeSet::new(), &[], false)?);
            vm.bindings.storage_class = storage_class.into();
            let data_id = Uuid::from_u128(6);
            vm.spec.data_volumes = vec![DataDisk {
                resource_id: data_id,
                name: "data".into(),
                read_only: false,
            }];
            vm.bindings.claims.insert(data_id, "data-claim".into());
            let machine = vm.render_vm()?;
            let disks = machine.data["spec"]["template"]["spec"]["domain"]["devices"]["disks"]
                .as_array()
                .unwrap();
            assert_eq!(disks[0]["name"], "system");
            assert_eq!(disks[0]["bootOrder"], 1);
            assert_eq!(disks[1]["name"], "cloudinit");
            assert_eq!(disks[2]["name"], "data");
            for disk in disks {
                assert_eq!(disk["disk"], json!({"bus":vm.spec.disk_bus}));
                assert!(disk.get("cache").is_none());
                if disk["name"] == "system" && storage_class == "lw-nfs-data" {
                    assert_eq!(disk["io"], "native");
                } else {
                    assert!(disk.get("io").is_none());
                }
            }
            assert!(disks[1].get("bootOrder").is_none());
            assert!(disks[2].get("bootOrder").is_none());
        }
        Ok(())
    }
}
