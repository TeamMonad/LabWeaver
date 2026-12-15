use super::*;
use crate::{container::ResourceRef, kubevirt, network};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use kube::core::DynamicObject;
use ssh_key::{Algorithm, LineEnding, PrivateKey, certificate, rand_core::OsRng};

pub(crate) fn trust_name(resource: Uuid) -> String {
    format!("r-{}-routing-trust", resource.simple())
}

fn new_key() -> Result<PrivateKey, Error> {
    PrivateKey::random(&mut OsRng, Algorithm::Ed25519).map_err(|_| invalid())
}

fn encoded(key: &PrivateKey) -> Result<String, Error> {
    let bytes = key.to_openssh(LineEnding::LF).map_err(|_| invalid())?;
    Ok(STANDARD.encode(bytes.as_bytes()))
}

// Only the worker reads this Secret. In particular, it is NOT the NoCloud
// volume and the signing key never reaches virt-launcher or a verifier Pod.
async fn trust(worker: &Worker, context: &ResourceContext, uid: &str) -> Result<DynamicObject, Error> {
    let target = ResourceRef {
        resource_id: context.resource_id, cluster_id: context.cluster_id,
        api_version: "v1".into(), kind: "Secret".into(), namespace: context.namespace(),
        name: trust_name(context.resource_id), uid: uid.into(),
    };
    let secret = kubevirt::observe(&worker.kube, &target).await.map_err(|_| invalid())?.ok_or_else(invalid)?;
    if secret.metadata.deletion_timestamp.is_some() || secret.data["immutable"] != true
        || !context.labels().iter().all(|(key, value)| secret.labels().get(key) == Some(value))
    { return Err(invalid()); }
    Ok(secret)
}

fn read_key(secret: &DynamicObject, field: &str) -> Result<PrivateKey, Error> {
    let data = STANDARD.decode(secret.data["data"][field].as_str().ok_or_else(invalid)?)
        .map_err(|_| invalid())?;
    PrivateKey::from_openssh(data).map_err(|_| invalid())
}

fn cloud_config(plan: &VmPlan, keys: &DynamicObject) -> Result<String, Error> {
    let scope = plan.bindings.routing_sample.as_ref().ok_or_else(invalid)?;
    let mut files = vec![
        json!({"path":"/etc/lw-routing/role", "owner":"root:root", "permissions":"0644", "content":scope.role}),
        json!({"path":"/etc/lw-routing/resource", "owner":"root:root", "permissions":"0644", "content":plan.context.resource_id}),
        json!({"path":"/etc/lw-routing/lw-student", "owner":"root:root", "permissions":"0644",
            "content":plan.spec.initialization.ssh_authorized_keys.join("\n")}),
    ];
    if scope.role == Role::Client {
        let ca = read_key(keys, "authority")?;
        let public = ca.public_key().to_openssh().map_err(|_| invalid())?;
        files.push(json!({"path":"/etc/lw-routing/lw-probe", "owner":"root:root", "permissions":"0644",
            "content":format!("restrict,cert-authority,principals=\"{PROBE}\" {public}\n")}));
    }
    let host = read_key(keys, "host")?;
    let private = host.to_openssh(LineEnding::LF).map_err(|_| invalid())?;
    // No distro default user (on Ubuntu that would create a sudo account).
    // The locked disk already contains the two unprivileged forced-command users.
    let config = json!({"users":[], "disable_root":true,"ssh_pwauth":false,"allow_public_ssh_keys":false,
        "ssh_deletekeys":true,"ssh_genkeytypes":["ed25519"],"ssh_keys":{
            "ed25519_private":private.as_str(),
            "ed25519_public":host.public_key().to_openssh().map_err(|_| invalid())?
        },"write_files":files,"ssh_quiet_keygen":true,"no_ssh_fingerprints":true});
    let yaml = serde_yaml::to_string(&config).map_err(|_| invalid())?;
    Ok(STANDARD.encode(format!("#cloud-config\n{yaml}")))
}

pub(crate) async fn prepare_seed(
    worker: &Worker, plan: &VmPlan, refs: &mut Vec<ResourceRef>,
) -> Result<bool, Error> {
    let context = &plan.context;
    let name = trust_name(context.resource_id);
    let Some(reference) = refs.iter().find(|r| r.kind == "Secret" && r.name == name) else {
        let mut data = json!({"host":encoded(&new_key()?)?});
        if plan.bindings.routing_sample.as_ref().is_some_and(|s| s.role == Role::Client) {
            data["authority"] = json!(encoded(&new_key()?)?);
        }
        let secret = network::dynamic("v1", "Secret", json!({"metadata":context.metadata(&name),
            "type":"Opaque","immutable":true,"data":data}))?;
        // Do not expose an API validation error containing submitted Secret data.
        return vm::create_next(worker, context, &[secret], refs).await.map_err(|_| invalid());
    };
    let keys = trust(worker, context, &reference.uid).await?;
    let mut seed = network::dynamic("v1", "Secret", json!({
        "metadata":context.metadata(&kubevirt::cloud_init_name(context)),"type":"Opaque","immutable":true,
        "data":{"networkdata":STANDARD.encode(kubevirt::network_data(plan)?)}
    }))?;
    seed.data["data"]["userdata"] = json!(cloud_config(plan, &keys)?);
    vm::create_next(worker, context, &[seed], refs).await.map_err(|_| invalid())
}

pub(super) async fn credentials(worker: &Worker, task: &ResourceContext, target: &Target, name: &str) -> Result<DynamicObject, Error> {
    let vm = worker.store.resource(target.resource).await?;
    let keys = trust(worker, &vm::context(worker.stage, &vm), &target.live.trust_uid).await?;
    let authority = read_key(&keys, "authority")?;
    let identity = new_key()?;
    let issued = u64::try_from(target.authorized_at).map_err(|_| invalid())?;
    let expires = issued + MAX_AGE as u64;
    let mut builder = certificate::Builder::new_with_random_nonce(
        &mut OsRng, identity.public_key(), issued.saturating_sub(5), expires,
    ).map_err(|_| invalid())?;
    builder.key_id(task.resource_id.to_string()).map_err(|_| invalid())?;
    builder.valid_principal(PROBE).map_err(|_| invalid())?;
    builder.cert_type(certificate::CertType::User).map_err(|_| invalid())?;
    builder.critical_option("force-command", COMMAND).map_err(|_| invalid())?;
    let certificate = builder.sign(&authority).and_then(|cert| cert.to_openssh()).map_err(|_| invalid())?;
    let public = read_key(&keys, "host")?.public_key().to_openssh().map_err(|_| invalid())?;
    let known_hosts = format!("{} {public}\n", target.live.host);
    Ok(network::dynamic("v1", "Secret", json!({"metadata":task.metadata(name),
        "type":"Opaque", "immutable":true, "data":{
            "id_ed25519":encoded(&identity)?,"id_ed25519-cert.pub":STANDARD.encode(certificate),
            "known_hosts":STANDARD.encode(known_hosts)
        }}))?)
}
