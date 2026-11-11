//! Explicit, secret-reference-only process settings shared with cluster tests.
use crate::{
    container::{AuthorizedProfile, Stage},
    identity::ScenarioEndpoint,
    network::{ClusterNetworkFacts, EgressEndpoint, ProjectLimits},
};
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
    pub default_profile: AuthorizedProfile,
    pub network: ClusterNetworkFacts,
    pub project_limits: ProjectLimits,
    pub platform_endpoints: Vec<EgressEndpoint>,
    pub volume_storage_class: String,
    pub staging_directory: PathBuf,
    pub prometheus_base: url::Url,
    pub s3: artifact_store::S3StoreConfig,
    pub s3_access_key_secret_ref: PathBuf,
    pub s3_secret_key_secret_ref: PathBuf,
}
fn default_worker_service_account() -> String {
    "resource-worker".into()
}
