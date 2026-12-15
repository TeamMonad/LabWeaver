//! Meter only native allocation evidence. In particular, a Job can be ready
//! while suspended, and an unbound local claim is not allocated storage.
use super::{MeterAllocation, ProjectionObservation, allocation, compute_meters};
use kube::core::DynamicObject;
use serde_json::Value;
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

#[derive(Debug)]
pub struct Sample {
    pub(super) owner_kind: &'static str,
    pub(super) owner_uid: String,
    pub(super) uid: String,
    pub(super) runs: Vec<Run>,
    pub(super) gpu: Option<Device>,
}

#[derive(Debug)]
pub(super) struct Device {
    pub node: String,
    pub resource: String,
    pub mode: &'static str,
    pub count: u64,
}

#[derive(Debug)]
pub(super) struct Run {
    incarnation: String,
    pub started: Option<OffsetDateTime>,
    ended: Option<OffsetDateTime>,
    deleted: bool,
    allocation: Vec<MeterAllocation>,
}

fn timestamp(value: &Value) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(value.as_str()?, &Rfc3339).ok()
}

fn member<'a>(items: &'a Value, name: &str) -> Option<&'a Value> {
    items.as_array()?.iter().find(|item| item["name"] == name)
}

impl Sample {
    pub(crate) fn capture(kind: &str, object: &DynamicObject, deleted: bool) -> Option<Self> {
        let uid = object.metadata.uid.as_ref()?;
        let owners = object.metadata.owner_references.as_deref().unwrap_or_default();
        let parent = |kind: &str| owners.iter().find(|owner| owner.kind == kind);
        let (owner_kind, owner_uid) = match kind {
            "Pod" => {
                if let Some(job) = parent("Job") {
                    ("Job", &job.uid)
                } else {
                    ("StatefulSet", &parent("StatefulSet")?.uid)
                }
            }
            "VirtualMachineInstance" => ("VirtualMachine", &parent("VirtualMachine")?.uid),
            "PersistentVolumeClaim" => match parent("DataVolume") {
                Some(disk) => ("DataVolume", &disk.uid),
                None => ("PersistentVolumeClaim", uid),
            },
            _ => return None,
        };
        let mut sample = Self {
            uid: uid.clone(),
            owner_kind,
            owner_uid: owner_uid.clone(),
            runs: Vec::new(),
            gpu: None,
        };
        let spec = &object.data["spec"];
        let status = &object.data["status"];
        match kind {
            "Pod" => sample.pod(spec, status, deleted),
            "VirtualMachineInstance" => sample.vm(spec, status, deleted),
            _ if status["phase"] == "Bound" => {
                if let Some(bytes) = status.pointer("/capacity/storage")
                    .or_else(|| spec.pointer("/resources/requests/storage"))
                    .and_then(Value::as_str)
                    .and_then(crate::profile::memory_bytes)
                    .filter(|bytes| *bytes > 0)
                {
                    sample.runs.push(Run {
                        incarnation: format!("volume:{uid}"),
                        started: None,
                        ended: None,
                        deleted,
                        allocation: vec![allocation("gib_storage_hour", "volume", bytes, 1 << 30)],
                    });
                }
            }
            _ => {}
        }
        Some(sample)
    }

    fn pod(&mut self, spec: &Value, status: &Value, deleted: bool) {
        if !matches!(status["phase"].as_str(), Some("Running" | "Succeeded" | "Failed")) {
            return;
        }
        let task = self.owner_kind == "Job";
        for (containers, statuses) in [("containers", "containerStatuses"), ("initContainers", "initContainerStatuses")] {
            let Some(items) = status[statuses].as_array() else { continue };
            for item in items {
                let Some(name) = item["name"].as_str() else { continue };
                if task {
                    if !matches!(name, "task" | "results" | "install-io" | "inputs" | "protect-grader" | "materials") {
                        continue;
                    }
                } else if name != "runtime" {
                    continue;
                }
                let Some(container) = member(&spec[containers], name) else { continue };
                let requests = &container["resources"]["requests"];
                for (previous, state) in [(true, &item["lastState"]), (false, &item["state"])] {
                    let (native, ended) = if let Some(terminated) = state.get("terminated") {
                        let Some(end) = timestamp(&terminated["finishedAt"]) else { continue };
                        (terminated, Some(end))
                    } else if let Some(running) = state.get("running") && status["phase"] == "Running" {
                        (running, None)
                    } else {
                        continue;
                    };
                    let Some(start) = timestamp(&native["startedAt"]) else { continue };
                    let id = native["containerID"].as_str()
                        .or_else(|| if previous { None } else { item["containerID"].as_str() });
                    let incarnation = if let Some(id) = id.filter(|s| !s.is_empty()) {
                        format!("compute:{}:{name}:{id}", self.uid)
                    } else {
                        let Some(restarts) = item["restartCount"].as_u64()
                            .and_then(|n| n.checked_sub(u64::from(previous))) else { continue };
                        format!("compute:{}:{name}:{restarts}:{}", self.uid, start.unix_timestamp_nanos())
                    };
                    let meters = compute_meters(if task { "task" } else { "container" }, requests);
                    for (key, mode) in [("nvidia.com/gpu", "exclusive"), ("nvidia.com/gpu.shared", "time_slice")] {
                        if let Some(count) = requests[key].as_str().and_then(|v| v.parse().ok()).filter(|n| *n > 0) {
                            self.gpu = Some(Device {
                                node: spec["nodeName"].as_str().unwrap_or_default().to_owned(),
                                resource: key.to_owned(),
                                mode,
                                count,
                            });
                        }
                    }
                    if !meters.is_empty() {
                        self.runs.push(Run {
                            incarnation,
                            started: Some(start),
                            ended,
                            deleted,
                            allocation: meters,
                        });
                    }
                }
            }
        }
    }

    fn vm(&mut self, spec: &Value, status: &Value, deleted: bool) {
        let transitions = status["phaseTransitionTimestamps"].as_array();
        let transition = |phase: &str| {
            let entry = transitions?.iter().rev().find(|entry| entry["phase"] == phase)?;
            timestamp(&entry["phaseTransitionTimestamp"])
        };
        let started = transition("Running");
        let ended = match status["phase"].as_str() {
            Some("Running") => None,
            Some(phase @ ("Succeeded" | "Failed")) if started.is_some() => {
                let Some(end) = transition(phase) else { return };
                Some(end)
            }
            _ => return,
        };
        let domain = &spec["domain"];
        let meters = compute_meters("vm", &domain["resources"]["requests"]);
        if let Some(devices) = ["gpus", "hostDevices"].iter()
            .filter_map(|key| domain["devices"][key].as_array()).find(|devices| !devices.is_empty())
        {
            self.gpu = Some(Device {
                node: status["nodeName"].as_str().unwrap_or_default().to_owned(),
                resource: devices[0]["deviceName"].as_str().unwrap_or_default().to_owned(),
                mode: "vm_passthrough",
                count: devices.len() as u64,
            });
        }
        if !meters.is_empty() {
            self.runs.push(Run {
                incarnation: format!("compute:{}", self.uid),
                started,
                ended,
                deleted,
                allocation: meters,
            });
        }
    }
}

impl Run {
    pub(super) fn observation(
        &self,
        resource_id: Uuid,
        uid: &str,
        observed: OffsetDateTime,
    ) -> Option<(ProjectionObservation, bool)> {
        let finished = self.ended.is_some() || self.deleted;
        let mut at = self.ended.unwrap_or(observed);
        if at > observed || self.started.is_some_and(|start| start > at) {
            return None;
        }
        let mut known = true;
        if let Some(start) = self.started {
            if self.ended == Some(start) {
                // Kubelet timestamps can have only second precision. Record
                // the uncertainty, never invent a minimum billable duration.
                known = false;
                at = observed.min(start + Duration::SECOND);
                if at <= start { return None; }
            } else if self.ended.is_none() && start.nanosecond() == 0 {
                // Do not advance beyond the precision of a subsequent
                // finishedAt from the same clock.
                at = at.replace_nanosecond(0).ok()?;
            }
        }
        Some((ProjectionObservation {
            resource_id,
            resource_uid: uid.to_owned(),
            incarnation: self.incarnation.clone(),
            component: self.incarnation.clone(),
            observed_at: at,
            known,
            allocation: self.allocation.clone(),
        }, finished))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pod(phase: &str, finish: &str) -> DynamicObject {
        serde_json::from_value(json!({
            "apiVersion":"v1","kind":"Pod",
            "metadata":{"uid":"pod-a","ownerReferences":[
                {"kind":"Job","apiVersion":"batch/v1","uid":"job-a","name":"job"}
            ]},
            "spec":{"containers":[
                {"name":"task","resources":{"requests":{"cpu":"250m","memory":"512Mi"}}},
                {"name":"results","resources":{"requests":{"cpu":"100m","memory":"64Mi"}}}
            ]},
            "status":{"phase":phase,"containerStatuses":[
                {"name":"task","state":{"terminated":{"containerID":"cri://main",
                    "startedAt":"1970-01-01T00:00:01Z","finishedAt":finish}}},
                {"name":"results","state":{"terminated":{"containerID":"cri://collector",
                    "startedAt":"1970-01-01T00:00:02Z","finishedAt":"1970-01-01T00:00:05Z"}}}
            ]}
        })).expect("native pod")
    }

    #[test]
    fn short_job_uses_actual_container_windows_and_never_bills_pending() {
        let end = "1970-01-01T00:00:03Z";
        let pending = Sample::capture("Pod", &pod("Pending", end), false).unwrap();
        assert!(pending.runs.is_empty());
        let sample = Sample::capture("Pod", &pod("Succeeded", end), true).unwrap();
        let seen = OffsetDateTime::UNIX_EPOCH + Duration::seconds(20);
        let (main, closed) = sample.runs[0].observation(Uuid::nil(), &sample.uid, seen).unwrap();
        let (collector, _) = sample.runs[1].observation(Uuid::nil(), &sample.uid, seen).unwrap();
        assert!(closed && main.known);
        assert_eq!(main.observed_at - sample.runs[0].started.unwrap(), Duration::seconds(2));
        assert_eq!(main.allocation[0].allocated, "0.250000");
        assert_eq!(main.allocation[1].allocated, "0.500000");
        assert_eq!(collector.allocation[1].allocated, "0.062500");
        assert_ne!(main.incarnation, collector.incarnation);
        assert_eq!(collector.observed_at.unix_timestamp(), 5);
    }

    #[test]
    fn same_second_completion_is_unknown_not_a_minimum_charge() {
        let task = pod("Failed", "1970-01-01T00:00:01Z");
        let sample = Sample::capture("Pod", &task, false).unwrap();
        let (run, done) = sample.runs[0].observation(
            Uuid::nil(), &sample.uid, OffsetDateTime::UNIX_EPOCH + Duration::seconds(10),
        ).unwrap();
        assert!(done && !run.known);
        assert_eq!(run.observed_at.unix_timestamp(), 2);
    }

    #[test]
    fn vm_and_pvc_charge_only_running_and_bound_allocations() {
        let mut vm: DynamicObject = serde_json::from_value(json!({
            "metadata":{"uid":"vmi-1","ownerReferences":[
                {"kind":"VirtualMachine","apiVersion":"kubevirt.io/v1","uid":"vm","name":"vm"}
            ]},
            "spec":{"domain":{"resources":{"requests":{"cpu":"2","memory":"1Gi"}}}},
            "status":{"phase":"Scheduling"}
        })).unwrap();
        assert!(Sample::capture("VirtualMachineInstance", &vm, false).unwrap().runs.is_empty());
        vm.data["status"]["phase"] = json!("Running");
        let compute = Sample::capture("VirtualMachineInstance", &vm, false).unwrap();
        assert_eq!(compute.runs[0].allocation[0].allocated, "2.000000");
        let mut pvc: DynamicObject = serde_json::from_value(json!({
            "metadata":{"uid":"pvc-1"},
            "status":{"phase":"Pending","capacity":{"storage":"5Gi"}}
        })).unwrap();
        assert!(Sample::capture("PersistentVolumeClaim", &pvc, false).unwrap().runs.is_empty());
        pvc.data["status"]["phase"] = json!("Bound");
        let volume = Sample::capture("PersistentVolumeClaim", &pvc, false).unwrap();
        assert_eq!(volume.runs[0].allocation[0].allocated, "5.000000");
        assert_ne!(volume.runs[0].incarnation, compute.runs[0].incarnation);
    }

    #[test]
    fn local_managed_pvc_is_billed_only_when_bound() {
        let pending: DynamicObject = serde_json::from_value(json!({
            "metadata":{"uid":"pvc-local","labels":{"labweaver.io/volume-backing":"local"}},
            "spec":{"resources":{"requests":{"storage":"5Gi"}}},
            "status":{"phase":"Pending"}
        })).unwrap();
        assert!(
            Sample::capture("PersistentVolumeClaim", &pending, false)
                .unwrap()
                .runs
                .is_empty()
        );
        let mut bound = pending.clone();
        bound.data["status"]["phase"] = json!("Bound");
        let volume = Sample::capture("PersistentVolumeClaim", &bound, false).unwrap();
        assert_eq!(volume.runs[0].allocation[0].allocated, "5.000000");
    }

    #[test]
    fn admission_sees_actual_profile_and_evaluation_request_shapes() {
        let container = crate::billing::meters_for("container", &json!({
            "profile":{"cpu":"1500m","memory":"1536Mi","diskGiB":5}
        }));
        assert_eq!(container[0].allocated, "1.500000");
        assert_eq!(container[1].allocated, "1.500000");
        assert_eq!(container[2].meter, "gib_storage_hour");
        let evaluation = crate::billing::meters_for("task", &json!({
            "resources":{"cpu":"1","memory":"1Gi"}
        }));
        assert_eq!(evaluation[0].resource_class, "task");
        assert_eq!(evaluation[1].allocated, "1.000000");
    }
}
