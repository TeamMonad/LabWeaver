use crate::{
    container::Stage,
    identity::ScenarioEndpoint,
    network::{ClusterNetworkFacts, ModelEndpoint, PlatformEndpoint, ProjectLimits},
};
use contracts::resource::ImageKind;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};
use uuid::Uuid;
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Config {
    pub bind_address: String,
    pub issuer: String,
    pub allowed_client_ids: BTreeSet<String>,
    pub allowed_service_client_ids: BTreeSet<String>,
    pub gateway_client_ids: BTreeSet<String>,
    pub jwt_algorithms: BTreeSet<String>,
    pub ca_secret_ref: PathBuf,
    pub certificate_secret_ref: PathBuf,
    pub private_key_secret_ref: PathBuf,
    pub database_url_secret_ref: PathBuf,
    pub service_client_id: String,
    pub service_client_secret_ref: PathBuf,
    pub supervisor_base: url::Url,
    /// Experiment's internal base, used by the billing binding readiness check.
    pub experiment_base: url::Url,
    pub scenarios: BTreeMap<String, ScenarioEndpoint>,
    pub migrations_root: PathBuf,
    pub stage: Stage,
    #[serde(default)]
    pub worker_lease_name: Option<String>,
    #[serde(default = "default_worker_service_account")]
    pub worker_service_account: String,
    pub cluster_id: Uuid,
    pub kubeconfig_secret_ref: PathBuf,
    pub api_server: String,
    pub access_base_url: String,
    pub network: ClusterNetworkFacts,
    pub platform_endpoints: Vec<PlatformEndpoint>,
    #[serde(default)]
    pub model_endpoints: Vec<ModelEndpoint>,
    pub workspace_storage_class: String,
    pub network_volume_storage_class: String,
    pub vm_disk_storage_class: String,
    pub toolbox_image: String,
    pub task_io_image: String,
    #[serde(default)]
    pub buildkit_image: Option<String>,
    pub docker_mirror: String,
    pub builtin_images: Vec<BuiltinImage>,
    pub project_defaults: ProjectLimits,
    pub node_admin: bool,
    #[serde(default)]
    pub node_admin_stage: Option<Stage>,
    /// Digest-pinned pause image for classroom reservation holds. Empty means the
    /// deployment was rendered before the image was added; the worker then skips
    /// holds and reports the misconfiguration instead of starting without a pin.
    #[serde(default)]
    pub reservation_hold_pause: String,
    /// Digest-pinned Trivy image the worker runs against VM disks. Empty disables
    /// the scan and images report `unscanned` with a configuration reason.
    #[serde(default)]
    pub vm_scan_image: String,
    pub secret_keyring_ref: PathBuf,
    pub active_secret_key_id: String,
    pub idempotency_hmac_key_ref: PathBuf,
    pub harbor: HarborSettings,
    pub staging_directory: PathBuf,
    pub prometheus_base: url::Url,
    pub s3: artifact_store::S3StoreConfig,
    pub s3_access_key_secret_ref: PathBuf,
    pub s3_secret_key_secret_ref: PathBuf,
    /// M12 per-resource backups: digest-pinned restic image, the stage object
    /// store bucket for backup repositories, and the protected file holding
    /// the repository password. Rendered together; all absent disables
    /// backups and the worker then creates no CronJob (fail closed).
    #[serde(default)]
    pub restic_image: String,
    #[serde(default)]
    pub backup_s3: Option<BackupS3>,
    #[serde(default)]
    pub restic_password_secret_ref: Option<PathBuf>,
    #[serde(default)]
    pub access: Option<AccessSettings>,
    #[serde(default)]
    pub routing_sample: Option<crate::vm_probe::Deployment>,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccessSettings {
    /// Stage access block; its first /27 is the bootstrap-created routing subnet.
    pub network: String,
    /// Headscale API base including the /api/v1 suffix.
    pub headscale_api: url::Url,
    /// Dedicated, live Secret shared by the Resource API and worker.
    pub api_key_secret_namespace: String,
    pub api_key_secret_name: String,
    pub api_key_secret_key: String,
    #[serde(default = "default_api_key_rotation_days")]
    pub api_key_rotation_days: u64,
    /// Namespace and Secret the access-router reads its preauth key from.
    pub vpn_namespace: String,
    pub router_secret: String,
    pub router_secret_key: String,
    /// Headscale MagicDNS suffix: `<machine>.<project>.<base_domain>`.
    pub base_domain: String,
    /// Resource API origin used for internal gateway Host validation.
    #[serde(default)]
    pub internal_base: Option<url::Url>,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BuiltinImage {
    pub name: String,
    pub kind: ImageKind,
    pub reference: String,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HarborSettings {
    pub base: url::Url,
    pub catalog_repository: String,
    pub username_secret_ref: PathBuf,
    pub password_secret_ref: PathBuf,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BackupS3 {
    pub endpoint: url::Url,
    pub bucket: String,
}
#[derive(Clone, Debug)]
pub struct Platform {
    pub workspace_storage_class: String,
    pub network_volume_storage_class: String,
    pub vm_disk_storage_class: String,
    pub toolbox_image: String,
    pub task_io_image: String,
    pub buildkit_image: Option<String>,
    pub docker_mirror: String,
    pub builtin_images: Vec<BuiltinImage>,
    pub project_defaults: ProjectLimits,
    pub node_admin: bool,
    pub node_admin_stage: Option<Stage>,
    pub reservation_hold_pause: String,
    pub vm_scan_image: String,
    pub model_endpoints: Vec<ModelEndpoint>,
    pub harbor: HarborSettings,
    pub prometheus_base: url::Url,
    pub transfer_ca_file: Option<PathBuf>,
    pub transfer_endpoint: url::Url,
    pub access: Option<AccessSettings>,
    pub routing_sample: Option<crate::vm_probe::Deployment>,
    pub(crate) routing_workspace: Option<url::Url>,
    pub restic_image: String,
    pub backup_s3: Option<BackupS3>,
}
pub fn read_secret(path: &std::path::Path) -> Result<String, String> {
    let metadata = std::fs::metadata(path).map_err(|_| "secret reference unreadable".to_owned())?;
    if !metadata.is_file() {
        return Err("Secret reference must be a protected regular file".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err("Secret reference must be a protected regular file".into());
        }
    }
    Ok(std::fs::read_to_string(path)
        .map_err(|_| "secret reference unreadable".to_owned())?
        .trim_end_matches(['\n', '\r'])
        .to_owned())
}
impl Config {
    pub fn platform(&self) -> Result<Platform, String> {
        if self.node_admin != (self.node_admin_stage == Some(self.stage)) {
            return Err("nodeAdmin must be true exactly on nodeAdminStage".into());
        }
        if !crate::images::digest_image(&self.toolbox_image)
            || !crate::images::digest_image(&self.task_io_image)
            || self
                .buildkit_image
                .as_deref()
                .is_some_and(|image| !crate::images::digest_image(image))
            || self
                .builtin_images
                .iter()
                .any(|image| !crate::images::digest_image(&image.reference))
            || (!self.reservation_hold_pause.is_empty()
                && !crate::images::digest_image(&self.reservation_hold_pause))
            || (!self.vm_scan_image.is_empty()
                && !crate::images::digest_image(&self.vm_scan_image))
        {
            return Err(
                "toolbox, task-io, builtin, reservation and scan images must be digest-pinned"
                    .into(),
            );
        }
        if self
            .builtin_images
            .iter()
            .any(|image| image.kind != ImageKind::Container)
        {
            return Err("builtin images must be container images".into());
        }
        if self.docker_mirror.is_empty()
            || self.workspace_storage_class.is_empty()
            || self.network_volume_storage_class.is_empty()
            || self.vm_disk_storage_class.is_empty()
        {
            return Err("storage classes and docker mirror are required".into());
        }
        let mut backup_parts = 0;
        if !self.restic_image.is_empty() {
            if !crate::images::digest_image(&self.restic_image) {
                return Err("resticImage must be digest-pinned".into());
            }
            backup_parts += 1;
        }
        if let Some(backup) = &self.backup_s3 {
            if backup.endpoint.scheme() != "https"
                || backup.endpoint.cannot_be_a_base()
                || backup.endpoint.query().is_some()
                || backup.endpoint.fragment().is_some()
                || backup.bucket.trim().is_empty()
            {
                return Err("backupS3 needs an HTTPS endpoint and a bucket".into());
            }
            backup_parts += 1;
        }
        if self.restic_password_secret_ref.is_some() {
            backup_parts += 1;
        }
        if backup_parts != 0 && backup_parts != 3 {
            return Err(
                "resticImage, backupS3 and resticPasswordSecretRef must be configured together"
                    .into(),
            );
        }
        let mut model_names = BTreeSet::new();
        if self.model_endpoints.iter().any(|endpoint| {
            endpoint.name.trim().is_empty()
                || !model_names.insert(endpoint.name.as_str())
                || endpoint.port == 0
                || endpoint.address.is_loopback()
                || endpoint.address.is_unspecified()
                || endpoint.address.is_multicast()
        }) {
            return Err(
                "modelEndpoints need unique names, a usable unicast address and a nonzero port"
                    .into(),
            );
        }
        let access = self.access.clone();
        if let Some(access) = &access {
            crate::attached_network::validate_access_block(&access.network).map_err(|_| {
                "access.network must be an IPv4 stage block larger than a /27".to_owned()
            })?;
            if access.headscale_api.scheme() != "https"
                || access.headscale_api.cannot_be_a_base()
                || !access.headscale_api.username().is_empty()
                || access.headscale_api.password().is_some()
                || access.headscale_api.query().is_some()
                || access.headscale_api.fragment().is_some()
            {
                return Err("headscaleApi must be an HTTPS API base".into());
            }
            if access.vpn_namespace != format!("lw-{}-vpn", self.stage.as_str())
                || access.api_key_secret_namespace != access.vpn_namespace
                || access.api_key_secret_name != "lw-headscale-api-key"
                || access.api_key_secret_key != "headscale-api-key"
            {
                return Err("Headscale requires the dedicated stage VPN API key Secret".into());
            }
            if !contracts::names::dns_label(&access.router_secret)
                || !contracts::names::dns_label(&access.router_secret_key)
                || !access.base_domain.split('.').all(contracts::names::dns_label)
            {
                return Err("access network names and the base domain must be DNS labels".into());
            }
            if !(30..=365).contains(&access.api_key_rotation_days) {
                return Err("access.apiKeyRotationDays must be between 30 and 365".into());
            }
            if access
                .internal_base
                .as_ref()
                .is_some_and(|url| url.scheme() != "https")
            {
                return Err("access.internalBase must be HTTPS".into());
            }
        }
        if self.routing_sample.as_ref().is_some_and(|s| !s.valid(&self.builtin_images)) {
            return Err("routingSample requires a locked disk, template version and deployed grader digest".into());
        }
        let routing_workspace = self.routing_sample.as_ref().map(|_| {
            self.scenarios.get("labweaver-workspace")
                .filter(|s| s.owner_service == contracts::resource::OwnerService::Workspace
                    && s.audience == "labweaver-workspace" && s.base_url.scheme() == "https"
                    && s.base_url.username().is_empty() && s.base_url.password().is_none())
                .map(|s| s.base_url.clone())
                .ok_or_else(|| "routingSample requires the authenticated Workspace endpoint".to_owned())
        }).transpose()?;
        Ok(Platform {
            routing_sample: self.routing_sample.clone(),
            routing_workspace,
            workspace_storage_class: self.workspace_storage_class.clone(),
            network_volume_storage_class: self.network_volume_storage_class.clone(),
            vm_disk_storage_class: self.vm_disk_storage_class.clone(),
            toolbox_image: self.toolbox_image.clone(),
            task_io_image: self.task_io_image.clone(),
            buildkit_image: self.buildkit_image.clone(),
            docker_mirror: self.docker_mirror.clone(),
            builtin_images: self.builtin_images.clone(),
            project_defaults: self.project_defaults.clone(),
            node_admin: self.node_admin,
            node_admin_stage: self.node_admin_stage,
            model_endpoints: self.model_endpoints.clone(),
            reservation_hold_pause: self.reservation_hold_pause.clone(),
            vm_scan_image: self.vm_scan_image.clone(),
            harbor: self.harbor.clone(),
            prometheus_base: self.prometheus_base.clone(),
            transfer_ca_file: self.s3.ca_bundle_file.as_ref().map(PathBuf::from),
            transfer_endpoint: self.s3.endpoint.clone(),
            access,
            restic_image: self.restic_image.clone(),
            backup_s3: self.backup_s3.clone(),
        })
    }
    pub fn secret_keys(&self) -> Result<crate::secret::SecretKeys, String> {
        crate::secret::SecretKeys::load(
            &self.secret_keyring_ref,
            self.active_secret_key_id.clone(),
            &self.idempotency_hmac_key_ref,
        )
    }
}
fn default_worker_service_account() -> String {
    "resource-worker".into()
}
fn default_api_key_rotation_days() -> u64 {
    60
}
