use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use clap::{Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use crate::{AppError, repository_root};
const SMOKE_DEADLINE_SECONDS: u64 = 2400;
const SMOKE_CLEANUP_MARGIN_SECONDS: u64 = 300;
const COMPONENTS: &[&str] = &[
    "resource-service",
    "sandbox-service",
    "supervisor-service",
    "access-gateway",
    "web",
    "test-runner",
    "web-test-runner",
    "migration",
    "toolbox",
    "ubuntu-24.04",
    "ubuntu-24.04-docker",
    "cuda-check",
    "task-io",
    "buildkit",
    "workspace-service",
];

const FULL_COMPONENTS: &[&str] = &[
    "experiment-service",
    "access-audit",
    "ubuntu-24.04-desktop",
    "pi",
    "grader-reference",
    "grader-templates",
    "xv6-lab",
    "grader-xv6",
];
// Explicit component builds only. A regular full build/apply needs no PyTorch image.
const PYTORCH: &str = "pytorch-cu126";
const RUNTIME_COMPONENTS: &[&str] = &[
    "toolbox",
    "ubuntu-24.04",
    "ubuntu-24.04-docker",
    "ubuntu-24.04-desktop",
    "cuda-check",
    "task-io",
    "buildkit",
    "pi",
    "grader-reference",
    "grader-templates",
    "xv6-lab",
    "grader-xv6",
];
fn is_false(value: &bool) -> bool {
    !*value
}
fn known_components(features: Features) -> Vec<&'static str> {
    let mut all = COMPONENTS.to_vec();
    if matches!(features, Features::Full) {
        all.extend_from_slice(FULL_COMPONENTS);
    }
    all
}
fn resolve_build_components(
    features: Features,
    services_only: bool,
    skip_runtime: bool,
    requested: &[String],
) -> Result<(Vec<&'static str>, bool), AppError> {
    let mut allowed = known_components(features);
    if !requested.is_empty() {
        if matches!(features, Features::Full) && !skip_runtime {
            allowed.push(PYTORCH);
        }
        let mut selected = Vec::new();
        for name in requested {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                continue;
            }
            let canonical = allowed
                .iter()
                .copied()
                .find(|candidate| *candidate == trimmed)
                .ok_or_else(|| {
                    invalid(format!(
                        "unknown component '{trimmed}' for features={}",
                        features.name()
                    ))
                })?;
            if !selected.contains(&canonical) {
                selected.push(canonical);
            }
        }
        if selected.is_empty() {
            return Err(invalid("--components must name at least one component"));
        }
        let ordered: Vec<&'static str> = allowed
            .into_iter()
            .filter(|candidate| selected.contains(candidate))
            .collect();
        return Ok((ordered, true));
    }
    let mut components = allowed;
    if services_only {
        components.retain(|name| !["test-runner", "web-test-runner"].contains(name));
    }
    if skip_runtime {
        components.retain(|name| !RUNTIME_COMPONENTS.contains(name));
    }
    Ok((components, skip_runtime))
}
type RuntimeBuild = (String, Vec<(&'static str, String)>);
fn runtime_image(
    component: &str,
    versions: &serde_yaml::Value,
    images: &BTreeMap<String, String>,
) -> Result<Option<RuntimeBuild>, AppError> {
    let lock = |path: &[&str]| locked(versions, path).map(str::to_owned);
    let toolbox = |name: &str, field: &str| lock(&["runtime_toolbox", name, field]);
    let docker = |field: &str| lock(&["runtime_images", "docker_apt", field]);
    let built = |base: &str| {
        images
            .get(base)
            .cloned()
            .ok_or_else(|| invalid(format!("{base} must be built before {component}")))
    };
    let args = match component {
        "toolbox" => vec![
            ("TOOLBOX_BUILDER", lock(&["runtime_toolbox", "builder"])?),
            ("BASH_URL", toolbox("bash", "url")?),
            ("BASH_SHA256", toolbox("bash", "sha256")?),
            ("NCURSES_URL", toolbox("ncurses", "url")?),
            ("NCURSES_SHA256", toolbox("ncurses", "sha256")?),
            ("LIBEVENT_URL", toolbox("libevent", "url")?),
            ("LIBEVENT_SHA256", toolbox("libevent", "sha256")?),
            ("TMUX_URL", toolbox("tmux", "url")?),
            ("TMUX_SHA256", toolbox("tmux", "sha256")?),
        ],
        "ubuntu-24.04" => vec![
            ("UBUNTU_BASE", lock(&["runtime_images", "ubuntu_base"])?),
            (
                "CA_BUNDLE_IMAGE",
                lock(&["platform_images", "bases", "gateway_runtime"])?,
            ),
            (
                "UBUNTU_SNAPSHOT",
                lock(&["runtime_images", "ubuntu_snapshot"])?,
            ),
            (
                "UBUNTU_APT_MIRROR",
                lock(&["runtime_images", "ubuntu_apt_mirror"])?,
            ),
        ],
        "ubuntu-24.04-desktop" | "xv6-lab" | PYTORCH => {
            vec![("UBUNTU_BASE", built("ubuntu-24.04")?)]
        }
        "grader-xv6" => vec![("GRADER_BASE", built("grader-reference")?)],
        "ubuntu-24.04-docker" => vec![
            ("BASE", built("ubuntu-24.04")?),
            (
                "UBUNTU_APT_MIRROR",
                lock(&["runtime_images", "ubuntu_apt_mirror"])?,
            ),
            ("DOCKER_APT_REPOSITORY", docker("repository")?),
            ("DOCKER_APT_KEY_SHA256", docker("key_sha256")?),
            ("DOCKER_CE_VERSION", docker("docker_ce")?),
            ("CONTAINERD_IO_VERSION", docker("containerd_io")?),
            ("COMPOSE_PLUGIN_VERSION", docker("compose_plugin")?),
            ("BUILDX_PLUGIN_VERSION", docker("buildx_plugin")?),
        ],
        "cuda-check" => vec![
            ("CUDA_DEVEL", lock(&["runtime_images", "cuda_devel"])?),
            ("CUDA_RUNTIME", lock(&["runtime_images", "cuda_runtime"])?),
        ],
        "task-io" => vec![
            (
                "TASK_IO_BUILDER",
                lock(&["platform_images", "bases", "gateway_builder"])?,
            ),
            (
                "TASK_IO_RUNTIME",
                lock(&["platform_images", "bases", "gateway_runtime"])?,
            ),
        ],
        "buildkit" => vec![(
            "BUILDKIT_ROOTLESS",
            lock(&["platform_foundation", "buildkit_rootless"])?,
        )],
        "pi" => Vec::new(),
        "grader-reference" | "grader-templates" => vec![(
            "RUST_BUILDER",
            lock(&["platform_images", "bases", "rust_builder"])?,
        )],
        _ => return Ok(None),
    };
    let file = if component == "grader-reference" { "Dockerfile" } else { "Containerfile" };
    Ok(Some((format!("runtime-images/{component}/{file}"), args)))
}
#[cfg(test)]
fn test_images(registry: &str, omit: &[&str]) -> BTreeMap<String, String> {
    COMPONENTS
        .iter()
        .copied()
        .chain([PYTORCH])
        .filter(|name| !omit.contains(name))
        .map(|name| {
            (
                name.to_owned(),
                format!("{registry}/labweaver/{name}@sha256:{}", "a".repeat(64)),
            )
        })
        .collect()
}
#[cfg(test)]
fn test_manifest(stage: Stage, omit: &[&str]) -> DigestManifest {
    DigestManifest {
        schema_version: 1,
        stage,
        source_commit: "a".repeat(40),
        fast_dev: false,
        images: test_images("registry.example.org", omit),
    }
}
#[test]
fn pytorch_requires_opt_in_and_an_existing_ubuntu_digest() {
    let requested = [PYTORCH.to_owned()];
    let build = |features, selected: &[String]| {
        resolve_build_components(features, false, false, selected)
    };
    assert!(!build(Features::Full, &[]).unwrap().0.contains(&PYTORCH));
    assert!(build(Features::Sandbox, &requested).is_err());
    assert_eq!(build(Features::Full, &requested).unwrap(), (vec![PYTORCH], true));
    let registry = "registry.example.org";
    assert!(runtime_image(PYTORCH, &serde_yaml::Value::Null, &BTreeMap::new()).is_err());
    let images = test_images(registry, &[]);
    let (_, args) = runtime_image(PYTORCH, &serde_yaml::Value::Null, &images).unwrap().unwrap();
    assert_eq!(args, [("UBUNTU_BASE", images["ubuntu-24.04"].clone())]);
    let manifest = DigestManifest {
        schema_version: 1,
        stage: Stage::Dev,
        source_commit: "a".repeat(40),
        fast_dev: false,
        images,
    };
    let promoted = manifest.promoted(Stage::Dev, Stage::Test, registry).unwrap();
    assert_eq!(promoted.images[PYTORCH], manifest.images[PYTORCH]);
}
#[test]
fn promotion_requires_both_test_runners() {
    let registry = "registry.example.org";
    for (from, to) in [
        (Stage::Dev, Stage::Test),
        (Stage::Test, Stage::Prod),
    ] {
        let source = test_manifest(from, &[]);
        let promoted = source.promoted(from, to, registry).unwrap();
        assert_eq!(promoted.stage, to);
        assert_eq!(promoted.images, source.images);
        for missing in ["test-runner", "web-test-runner"] {
            let incomplete = test_manifest(from, &[missing]);
            assert!(incomplete.validate(registry).is_ok());
            let error = incomplete
                .promoted(from, to, registry)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("cannot promote without both test-runner and web-test-runner"),
                "{error}"
            );
        }
    }
    let no_runners = test_manifest(Stage::Dev, &["test-runner", "web-test-runner"]);
    assert!(no_runners.validate(registry).is_ok());
    assert!(no_runners.promoted(Stage::Dev, Stage::Test, registry).is_err());
}

#[cfg(test)]
#[test]
fn xv6_builds_use_distinct_runtime_and_grading_bases() {
    let (full, _) = resolve_build_components(Features::Full, false, false, &[]).unwrap();
    let (services, _) = resolve_build_components(Features::Full, false, true, &[]).unwrap();
    let position = |name: &str| full.iter().position(|&item| item == name).unwrap();
    for (component, base, arg) in [
        ("xv6-lab", "ubuntu-24.04", "UBUNTU_BASE"),
        ("grader-xv6", "grader-reference", "GRADER_BASE"),
    ] {
        assert!(position(base) < position(component));
        assert!(!services.contains(&component));
        assert!(!known_components(Features::Sandbox).contains(&component));
        let reference = format!("registry.example.org/labweaver/{base}@sha256:{}", "d".repeat(64));
        let images = BTreeMap::from([(base.to_owned(), reference.clone())]);
        let (_, args) = runtime_image(component, &serde_yaml::Value::Null, &images).unwrap().unwrap();
        assert_eq!(args, [(arg, reference)]);
    }
}

#[cfg(test)]
#[test]
fn desktop_build_uses_the_stage_ubuntu_digest_only_in_full() {
    let component = "ubuntu-24.04-desktop";
    let selected = [component.to_owned()];
    assert!(resolve_build_components(Features::Sandbox, false, false, &selected).is_err());
    let (without_runtime, _) = resolve_build_components(Features::Full, false, true, &[]).unwrap();
    assert!(!without_runtime.contains(&component));
    let (full, _) = resolve_build_components(Features::Full, false, false, &[]).unwrap();
    let position = |name: &str| full.iter().position(|&item| item == name).unwrap();
    assert!(position("ubuntu-24.04") < position(component));

    let mut images = BTreeMap::new();
    let versions = serde_yaml::Value::Null;
    assert!(runtime_image(component, &versions, &images).is_err());
    let base = format!("registry.example.org/labweaver/ubuntu-24.04@sha256:{}", "a".repeat(64));
    images.insert("ubuntu-24.04".to_owned(), base.clone());
    let (file, args) = runtime_image(component, &versions, &images).unwrap().unwrap();
    assert_eq!(file, "runtime-images/ubuntu-24.04-desktop/Containerfile");
    assert_eq!(args, [("UBUNTU_BASE", base)]);
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Stage {
    Dev,
    Test,
    Prod,
}
impl Stage {
    fn name(self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Test => "test",
            Self::Prod => "prod",
        }
    }
    fn namespace(self) -> String {
        format!("lw-{}", self.name())
    }
    fn allow_test(self) -> Result<(), AppError> {
        if self == Self::Prod {
            return Err(invalid("full test suites refuse prod; use smoke"));
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum Features {
    Sandbox,
    Full,
}
impl Features {
    fn name(self) -> &'static str {
        match self {
            Self::Sandbox => "sandbox",
            Self::Full => "full",
        }
    }
}
#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum Suite {
    Contracts,
    Sandbox,
    Workspace,
    Experiment,
    Credits,
    Network,
    Vm,
    Gpu,
    Recovery,
    Web,
}
impl Suite {
    fn name(self) -> &'static str {
        match self {
            Self::Contracts => "contracts",
            Self::Sandbox => "sandbox",
            Self::Workspace => "workspace",
            Self::Experiment => "experiment",
            Self::Credits => "credits",
            Self::Network => "network",
            Self::Vm => "vm",
            Self::Gpu => "gpu",
            Self::Recovery => "recovery",
            Self::Web => "web",
        }
    }
}
#[derive(Debug, Subcommand)]
pub(crate) enum ClusterCommand {
    Bootstrap {
        #[arg(long)]
        stage: Stage,
    },
    Build {
        #[arg(long)]
        stage: Stage,
        #[arg(long, default_value = "sandbox")]
        features: Features,
        #[arg(long)]
        services_only: bool,
        #[arg(long)]
        skip_runtime: bool,
        #[arg(long, value_delimiter = ',')]
        components: Vec<String>,
        #[arg(long)]
        fast: bool,
    },
    Apply {
        #[arg(long)]
        stage: Stage,
        #[arg(long)]
        features: Features,
    },
    MigrationResolve {
        #[arg(long)]
        stage: Stage,
        #[arg(long)]
        attempt: uuid::Uuid,
        #[arg(long)]
        reason: String,
    },
    Test {
        #[arg(long)]
        stage: Stage,
        #[arg(long)]
        suite: Suite,
    },
    Smoke {
        #[arg(long)]
        stage: Stage,
    },
    Promote {
        #[arg(long)]
        from: Stage,
        #[arg(long)]
        to: Stage,
        #[arg(long)]
        features: Features,
    },
}
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DigestManifest {
    schema_version: u32,
    stage: Stage,
    source_commit: String,
    #[serde(default, skip_serializing_if = "is_false")]
    fast_dev: bool,
    images: BTreeMap<String, String>,
}
impl DigestManifest {
    fn validate(&self, registry: &str) -> Result<(), AppError> {
        if self.schema_version != 1
            || self.source_commit.len() != 40
            || !hex(&self.source_commit)
            || !COMPONENTS
                .iter()
                .filter(|component| !["test-runner", "web-test-runner"].contains(component))
                .all(|component| self.images.contains_key(*component))
        {
            return Err(invalid("invalid digest manifest identity/components"));
        }
        for (component, reference) in &self.images {
            if !COMPONENTS.contains(&component.as_str())
                && !FULL_COMPONENTS.contains(&component.as_str())
                && component != PYTORCH
            {
                return Err(invalid("unknown image component"));
            }
            let prefix = format!("{registry}/labweaver/{component}@sha256:");
            let digest = reference
                .strip_prefix(&prefix)
                .ok_or_else(|| invalid("image must use approved Harbor repository and digest"))?;
            if digest.len() != 64 || !hex(digest) {
                return Err(invalid("invalid sha256 image digest"));
            }
        }
        Ok(())
    }
    fn promoted(&self, from: Stage, to: Stage, registry: &str) -> Result<Self, AppError> {
        self.validate(registry)?;
        if self.fast_dev {
            return Err(invalid(
                "cannot promote a --fast dev manifest; run a standard release build before promote",
            ));
        }
        if self.stage != from
            || !matches!(
                (from, to),
                (Stage::Dev, Stage::Test) | (Stage::Test, Stage::Prod)
            )
        {
            return Err(invalid(
                "promotion only permits dev -> test or test -> prod, with matching source stage",
            ));
        }
        if !["test-runner", "web-test-runner"]
            .iter()
            .all(|component| self.images.contains_key(*component))
        {
            return Err(invalid(
                "cannot promote without both test-runner and web-test-runner",
            ));
        }
        let mut promoted = self.clone();
        promoted.stage = to;
        Ok(promoted)
    }
}
fn hex(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn invalid(detail: impl Into<String>) -> AppError {
    AppError::Io {
        role: "cluster workflow",
        detail: detail.into(),
    }
}
fn io(error: impl std::fmt::Display) -> AppError {
    invalid(error.to_string())
}
fn run_command(command: &mut Command) -> Result<String, AppError> {
    let output = command.output().map_err(io)?;
    if !output.status.success() {
        if let Ok(directory) = std::env::var("LABWEAVER_CLUSTER_DIAGNOSTICS_DIR") {
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                use std::os::unix::fs::PermissionsExt;
                let directory = Path::new(&directory);
                if directory.is_absolute()
                    && !directory.starts_with(repository_root())
                    && fs::symlink_metadata(directory)
                        .is_ok_and(|m| m.is_dir() && m.permissions().mode() & 0o077 == 0)
                {
                    let stamp = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_err(io)?
                        .as_nanos();
                    let path = directory.join(format!("command-{stamp}.log"));
                    let mut file = fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(&path)
                        .map_err(io)?;
                    file.write_all(&output.stdout).map_err(io)?;
                    file.write_all(&output.stderr).map_err(io)?;
                    eprintln!("Protected command diagnostics: {}", path.display());
                }
            }
            #[cfg(not(unix))]
            {
                let _ = directory;
            }
        }
        return Err(AppError::ExternalCommand {
            role: "cluster subprocess",
            code: output.status.code(),
            detail: Some(command.get_program().to_string_lossy().into_owned()),
        });
    }
    String::from_utf8(output.stdout).map_err(io)
}
fn command(root: &Path, program: &str) -> Command {
    let mut c = Command::new(program);
    c.current_dir(root);
    c
}
fn required(name: &str) -> Result<String, AppError> {
    std::env::var(name)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| invalid(format!("{name} is required")))
}
fn kube(root: &Path) -> Result<Command, AppError> {
    let config = required("KUBECONFIG")?;
    if !Path::new(&config).is_absolute() || !Path::new(&config).is_file() {
        return Err(invalid("KUBECONFIG must be an explicit absolute file"));
    }
    let mut c = command(root, "kubectl");
    c.args(["--kubeconfig", &config]);
    Ok(c)
}
fn stdin_json(mut command: Command, value: &Value) -> Result<(), AppError> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command.spawn().map_err(io)?;
    child
        .stdin
        .take()
        .ok_or_else(|| invalid("missing stdin"))?
        .write_all(&serde_json::to_vec(value).map_err(io)?)
        .map_err(io)?;
    let status = child.wait().map_err(io)?;
    if !status.success() {
        return Err(AppError::ExternalCommand {
            role: "apply cluster object",
            code: status.code(),
            detail: None,
        });
    }
    Ok(())
}
fn state_dir(root: &Path, stage: Stage) -> PathBuf {
    root.join(".tmp/cluster").join(stage.name())
}
fn manifest_path(root: &Path, stage: Stage) -> PathBuf {
    state_dir(root, stage).join("digests.json")
}
fn load_manifest(root: &Path, stage: Stage, registry: &str) -> Result<DigestManifest, AppError> {
    let m: DigestManifest =
        serde_json::from_slice(&fs::read(manifest_path(root, stage)).map_err(io)?).map_err(io)?;
    m.validate(registry)?;
    if m.stage != stage {
        return Err(invalid("digest manifest stage mismatch"));
    }
    Ok(m)
}
fn save_manifest(root: &Path, manifest: &DigestManifest, registry: &str) -> Result<(), AppError> {
    manifest.validate(registry)?;
    fs::create_dir_all(state_dir(root, manifest.stage)).map_err(io)?;
    let path = manifest_path(root, manifest.stage);
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(manifest).map_err(io)?).map_err(io)?;
    fs::rename(tmp, &path).map_err(io)?;
    println!("{}", path.display());
    Ok(())
}
fn lock(root: &Path) -> Result<serde_yaml::Value, AppError> {
    serde_yaml::from_slice(&fs::read(root.join("deploy/versions.lock.yml")).map_err(io)?)
        .map_err(io)
}
fn locked<'a>(lock: &'a serde_yaml::Value, path: &[&str]) -> Result<&'a str, AppError> {
    let mut v = lock;
    for key in path {
        v = &v[*key];
    }
    v.as_str()
        .ok_or_else(|| invalid(format!("missing version lock {}", path.join("."))))
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Site {
    registry: String,
    portal_url: String,
    issuer: String,
    chart_values: Value,
    harbor_proxy_projects: BTreeMap<String, String>,
}
impl Site {
    fn buildkit_mirrors(&self) -> BTreeMap<&str, String> {
        self.harbor_proxy_projects
            .iter()
            .map(|(upstream, project)| (upstream.as_str(), format!("{}/{project}", self.registry)))
            .collect()
    }
}
fn buildkit_mirror_config(mirrors: &BTreeMap<&str, String>) -> String {
    let mut config = String::new();
    for (upstream, mirror) in mirrors {
        config.push_str(&format!(
            "[registry.\"{upstream}\"]\n  mirrors = [\"{mirror}\"]\n"
        ));
    }
    config
}
fn verify_builder_mirrors(
    root: &Path,
    builder: &str,
    container: &str,
    mirrors: &BTreeMap<&str, String>,
) -> Result<(), AppError> {
    if mirrors.is_empty() {
        return Ok(());
    }
    run_command(command(root, "docker").args(["buildx", "inspect", "--bootstrap", builder]))?;
    let config = run_command(command(root, "docker").args([
        "exec",
        container,
        "cat",
        "/etc/buildkit/buildkitd.toml",
    ]))?;
    let mut file = tempfile::NamedTempFile::new().map_err(io)?;
    file.write_all(config.as_bytes()).map_err(io)?;
    let parsed = run_command(
        command(root, "python3")
            .args([
                "-I",
                "-c",
                "import json,sys\ntry:\n import tomllib as toml\nexcept ModuleNotFoundError:\n import toml\nprint(json.dumps({k: v.get('mirrors', []) for k, v in toml.loads(sys.stdin.read()).get('registry', {}).items()}))",
            ])
            .stdin(file.reopen().map_err(io)?),
    )?;
    let registries: Value = serde_json::from_str(&parsed).map_err(io)?;
    for (upstream, mirror) in mirrors {
        if registries
            .get(upstream)
            .and_then(|mirrors| mirrors.get(0))
            .and_then(Value::as_str)
            != Some(mirror.as_str())
        {
            return Err(invalid(format!(
                "reused builder {builder} must list {mirror} first for {upstream}; recreate it with --keep-state and --buildkitd-config or unset LABWEAVER_BUILDX_BUILDER"
            )));
        }
    }
    Ok(())
}
fn site(root: &Path, stage: Stage) -> Result<Site, AppError> {
    let output = command(root, "python3")
        .args([
            "-I",
            "deploy/cluster_site.py",
            "export",
            "--stage",
            stage.name(),
            "--config",
            &required("LABWEAVER_BOOTSTRAP_VARS")?,
        ])
        .output()
        .map_err(io)?;
    if !output.status.success() {
        return Err(invalid(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    serde_json::from_slice(&output.stdout).map_err(io)
}
fn bootstrap(root: &Path, stage: Stage) -> Result<(), AppError> {
    let inventory = required("LABWEAVER_ANSIBLE_INVENTORY")?;
    let vars = required("LABWEAVER_BOOTSTRAP_VARS")?;
    let stage_only = std::env::var("LABWEAVER_BOOTSTRAP_STAGE_ONLY").as_deref() == Ok("1");
    let mut c = command(root, "ansible-playbook");
    c.stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .env("ANSIBLE_ROLES_PATH", root.join("deploy/ansible/roles"))
        .args([
            "-i",
            &inventory,
            if stage_only {
                "deploy/ansible/playbooks/v3-bootstrap-stage.yml"
            } else {
                "deploy/ansible/playbooks/v3-bootstrap.yml"
            },
            "--extra-vars",
            &format!("@{vars}"),
            "--extra-vars",
            &format!("stage={}", stage.name()),
        ]);
    run_command(&mut c)?;
    Ok(())
}
/// Pack the `lw` CLI (`examples/sandbox-client`) and stage it with its sha256 and a
/// download manifest under `web/public/downloads/`. The web image build copies that
/// directory into the portal's `/downloads/` static directory; the Downloads page reads
/// `manifest.json` from it. Tarballs and checksums are generated artifacts: the
/// directory is gitignored and never committed.
fn pack_cli(root: &Path) -> Result<(), AppError> {
    let package = root.join("examples/sandbox-client");
    if !package.join("dist/lw.mjs").is_file() || !package.join("dist/pi-labweaver.mjs").is_file() {
        return Err(invalid(
            "Build both CLI bundles first: build packages/client-sdk, install packages/pi-labweaver dependencies, then npm ci and npm run build in examples/sandbox-client",
        ));
    }
    let manifest: Value =
        serde_json::from_slice(&fs::read(package.join("package.json")).map_err(io)?).map_err(io)?;
    let name = manifest["name"]
        .as_str()
        .filter(|name| !name.is_empty())
        .ok_or_else(|| invalid("the CLI package.json has no name"))?;
    let version = manifest["version"]
        .as_str()
        .filter(|version| !version.is_empty())
        .ok_or_else(|| invalid("the CLI package.json has no version"))?;
    let downloads = root.join("web/public/downloads");
    fs::create_dir_all(&downloads).map_err(io)?;
    // One CLI version per image: drop artifacts left by previous builds.
    for entry in fs::read_dir(&downloads).map_err(io)? {
        let path = entry.map_err(io)?.path();
        let artifact = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.ends_with(".tgz") || name.ends_with(".sha256") || name == "manifest.json"
            });
        if artifact {
            let _ = fs::remove_file(&path);
        }
    }
    let destination = downloads.to_string_lossy().into_owned();
    let mut pack = Command::new("npm");
    pack.current_dir(&package)
        .args(["pack", "--pack-destination", &destination]);
    let output = pack.output().map_err(io)?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(invalid(format!(
            "npm pack failed for {}: {}",
            package.display(),
            detail.trim()
        )));
    }
    let file = format!("{name}-{version}.tgz");
    let tarball = downloads.join(&file);
    if !tarball.is_file() {
        return Err(invalid(format!(
            "npm pack did not produce {}",
            tarball.display()
        )));
    }
    let digest = format!("{:x}", Sha256::digest(fs::read(&tarball).map_err(io)?));
    fs::write(
        downloads.join(format!("{file}.sha256")),
        format!("{digest}  {file}\n"),
    )
    .map_err(io)?;
    fs::write(
        downloads.join("manifest.json"),
        serde_json::to_vec_pretty(&json!({
            "version": version,
            "file": file,
            "sha256": digest,
        }))
        .map_err(io)?,
    )
    .map_err(io)?;
    Ok(())
}
fn build(
    root: &Path,
    stage: Stage,
    features: Features,
    services_only: bool,
    skip_runtime: bool,
    requested_components: &[String],
    fast: bool,
) -> Result<(), AppError> {
    if fast && stage != Stage::Dev {
        return Err(invalid("--fast is only permitted for --stage dev"));
    }
    let (components, partial) =
        resolve_build_components(features, services_only, skip_runtime, requested_components)?;
    let versions = lock(root)?;
    let site = site(root, stage)?;
    let base_manifest = if partial {
        Some(load_manifest(root, stage, &site.registry).map_err(|error| {
            invalid(format!(
                "partial build (--components/--skip-runtime) requires an existing stage manifest to reuse unchanged digests: {error}"
            ))
        })?)
    } else {
        None
    };
    let docker_config = required("DOCKER_CONFIG")?;
    if !Path::new(&docker_config).is_absolute()
        || !Path::new(&docker_config).join("config.json").is_file()
    {
        return Err(invalid(
            "DOCKER_CONFIG must point to bootstrap's protected Harbor login directory",
        ));
    }
    let receipt: Value = serde_json::from_slice(
        &fs::read(state_dir(root, stage).join("bootstrap.json")).map_err(io)?,
    )
    .map_err(io)?;
    if receipt["stage"] != stage.name()
        || receipt["registry"] != site.registry.as_str()
        || receipt["oidcDiscoveryVerified"] != true
        || (receipt["registryPushPullVerified"] != true
            && !(receipt["sharedComponentsReused"] == true
                && receipt["registryReadPullVerified"] == true))
    {
        return Err(invalid(
            "bootstrap verification receipt is missing or invalid",
        ));
    }
    // The web image serves the CLI tarball from /downloads; pack it before the build.
    if components.iter().any(|component| *component == "web") {
        pack_cli(root)?;
    }
    let commit = run_command(command(root, "git").args(["rev-parse", "HEAD"]))?
        .trim()
        .to_owned();
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io)?
        .as_nanos();
    let existing_builder = std::env::var("LABWEAVER_BUILDX_BUILDER").ok();
    let persistent_dev = existing_builder.is_none() && stage == Stage::Dev && fast;
    let builder = existing_builder.clone().unwrap_or_else(|| {
        if persistent_dev {
            format!("lw-v3-{}-warm", stage.name())
        } else {
            format!("lw-v3-{}-{epoch}", stage.name())
        }
    });
    let mirrors = site.buildkit_mirrors();
    let container = format!("buildx_buildkit_{builder}0");
    let reuse_existing = existing_builder.is_some()
        || (persistent_dev
            && run_command(command(root, "docker").args(["inspect", &container])).is_ok());
    if reuse_existing {
        if !builder.starts_with(&format!("lw-v3-{}-", stage.name())) {
            return Err(invalid("reused builder must belong to this stage"));
        }
        let image = run_command(command(root, "docker").args([
            "inspect",
            &container,
            "--format",
            "{{.Config.Image}} ",
        ]))?;
        if image.trim() != locked(&versions, &["platform_images", "buildkit_image"])? {
            return Err(invalid(
                "reused builder does not use the locked BuildKit image",
            ));
        }
        verify_builder_mirrors(root, &builder, &container, &mirrors)?;
    } else {
        let mut create = command(root, "docker");
        create.args([
            "buildx",
            "create",
            "--name",
            &builder,
            "--driver",
            "docker-container",
            "--driver-opt",
            &format!(
                "image={}",
                locked(&versions, &["platform_images", "buildkit_image"])?
            ),
            "--driver-opt",
            "network=host",
        ]);
        let config_file = if mirrors.is_empty() {
            None
        } else {
            let mut file = tempfile::NamedTempFile::new().map_err(io)?;
            file.write_all(buildkit_mirror_config(&mirrors).as_bytes())
                .map_err(io)?;
            create.arg("--buildkitd-config").arg(file.path());
            Some(file)
        };
        for name in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "NO_PROXY",
            "http_proxy",
            "https_proxy",
            "no_proxy",
        ] {
            if let Ok(value) = std::env::var(name) {
                create.args([
                    "--driver-opt",
                    &format!("\"env.{name}={}\"", value.replace('"', "\"\"")),
                ]);
            }
        }
        run_command(&mut create)?;
        drop(config_file);
    }
    let result = (|| {
        let mut images = base_manifest
            .as_ref()
            .map_or_else(BTreeMap::new, |manifest| manifest.images.clone());
        fs::create_dir_all(state_dir(root, stage)).map_err(io)?;
        for component in &components {
            let target = match *component {
                "web" => "web",
                "test-runner" => "test-runner",
                "web-test-runner" => "web-test-runner",
                "migration" => "migration",
                "supervisor-service" => "supervisor",
                "access-audit" => "access-audit",
                _ => "service",
            };
            let metadata = state_dir(root, stage).join(format!("{component}-build.json"));
            let tag = format!("{}/labweaver/{component}:{commit}-{epoch}", site.registry);
            let mut c = command(root, "docker");
            let runtime = runtime_image(component, &versions, &images)?;
            let dockerfile = runtime
                .as_ref()
                .map_or("containers/Containerfile.cluster", |(file, _)| {
                    file.as_str()
                });
            c.args([
                "buildx",
                "build",
                "--builder",
                &builder,
                "--platform",
                "linux/amd64",
                "--file",
                dockerfile,
                "--tag",
                &tag,
                "--push",
                "--metadata-file",
            ])
            .arg(&metadata);
            if matches!(*component, "toolbox" | "task-io" | "grader-reference" | "grader-templates")
                || (runtime.is_none() && !matches!(*component, "web" | "web-test-runner"))
            {
                c.args(["--build-arg", concat!("RUST_TOOLCHAIN=", env!("LW_RUST_RELEASE"))]);
            }
            if let Some((_, args)) = &runtime {
                for (name, value) in args {
                    c.args(["--build-arg", &format!("{name}={value}")]);
                }
            } else {
                c.args(["--target", target]);
                for (name, value) in [
                    (
                        "RUST_BUILDER",
                        locked(&versions, &["platform_images", "bases", "rust_builder"])?,
                    ),
                    (
                        "RUST_RUNTIME",
                        locked(&versions, &["platform_images", "bases", "rust_runtime"])?,
                    ),
                    (
                        "NODE_BUILDER",
                        locked(&versions, &["platform_images", "bases", "node_builder"])?,
                    ),
                    (
                        "WEB_RUNTIME",
                        locked(&versions, &["platform_images", "bases", "web_runtime"])?,
                    ),
                    (
                        "PLAYWRIGHT",
                        locked(&versions, &["cluster_tooling", "playwright", "image"])?,
                    ),
                    (
                        "PNPM_VERSION",
                        locked(&versions, &["platform_images", "pnpm"])?,
                    ),
                    ("SERVICE", if *component == "access-audit" { "resource-service" } else { *component }),
                    ("SOURCE_COMMIT", &commit),
                    ("CARGO_PROFILE", if fast { "dev-fast" } else { "release" }),
                    ("FAST_DEV", if fast { "1" } else { "0" }),
                ] {
                    c.args(["--build-arg", &format!("{name}={value}")]);
                }
            }
            for name in [
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "NO_PROXY",
                "http_proxy",
                "https_proxy",
                "no_proxy",
            ] {
                if let Ok(value) = std::env::var(name) {
                    c.args(["--build-arg", &format!("{name}={value}")]);
                }
            }
            c.arg(".");
            run_command(&mut c)?;
            let data: Value =
                serde_json::from_slice(&fs::read(metadata).map_err(io)?).map_err(io)?;
            let digest = data["containerimage.digest"]
                .as_str()
                .ok_or_else(|| invalid("BuildKit did not return image digest"))?;
            images.insert(
                (*component).to_owned(),
                format!("{}/labweaver/{component}@{digest}", site.registry),
            );
        }
        let fast_dev = fast
            || (partial
                && base_manifest
                    .as_ref()
                    .is_some_and(|manifest| manifest.fast_dev));
        let manifest = DigestManifest {
            schema_version: 1,
            stage,
            source_commit: commit,
            fast_dev,
            images,
        };
        save_manifest(root, &manifest, &site.registry)
    })();
    let cleanup = if existing_builder.is_none() && !persistent_dev {
        run_command(command(root, "docker").args(["buildx", "rm", &builder]))
    } else {
        Ok(String::new())
    };
    result?;
    cleanup?;
    Ok(())
}
fn helm(root: &Path, stage: Stage, chart: &str, values: &[&Path]) -> Result<(), AppError> {
    let _ = kube(root)?;
    let mut c = command(root, "helm");
    c.args([
        "upgrade",
        "--install",
        chart,
        &format!("deploy/helm/{chart}"),
        "--namespace",
        &stage.namespace(),
        "--values",
        &format!("deploy/profiles/{}.yaml", stage.name()),
        "--wait",
        "--timeout",
        "15m",
    ]);
    c.args(["--kubeconfig", &required("KUBECONFIG")?]);
    for path in values {
        c.arg("--values").arg(path);
    }
    if chart == "labweaver-foundation" {
        let versions = lock(root)?;
        c.args([
            "--set-string",
            &format!(
                "postgres.image={}",
                locked(&versions, &["high_availability", "cnpg", "postgres_image"])?
            ),
            "--set-string",
            &format!(
                "minio.image={}",
                locked(&versions, &["platform_foundation", "minio"])?
            ),
        ]);
        c.args([
            "--set-string",
            &format!(
                "minio.publicProxyImage={}",
                locked(&versions, &["platform_images", "bases", "web_runtime"])?
            ),
        ]);
        c.arg("--post-renderer")
            .arg(root.join("deploy/helm-post-render.py"));
    }
    run_command(&mut c)?;
    Ok(())
}
fn apply(
    root: &Path,
    stage: Stage,
    features: Features,
    manifest: &DigestManifest,
    site: &Site,
) -> Result<(), AppError> {
    manifest.validate(&site.registry)?;
    if manifest.stage != stage {
        return Err(invalid("apply stage mismatch"));
    }
    if matches!(features, Features::Full)
        && !FULL_COMPONENTS
            .iter()
            .all(|name| manifest.images.contains_key(*name))
    {
        return Err(invalid("full apply requires cluster build --features full"));
    }
    let values = state_dir(root, stage).join("release-values.json");
    let site_values = state_dir(root, stage).join("site-values.json");
    fs::create_dir_all(state_dir(root, stage)).map_err(io)?;
    fs::write(&values, serde_json::to_vec_pretty(&json!({"images":manifest.images, "features":features.name(), "sourceCommit":manifest.source_commit})).map_err(io)?).map_err(io)?;
    fs::write(
        &site_values,
        serde_json::to_vec_pretty(&site.chart_values).map_err(io)?,
    )
    .map_err(io)?;
    template_step(root, stage, "s3")?;
    helm(root, stage, "labweaver-foundation", &[&site_values])?;
    template_step(root, stage, "s3-cors")?;
    run_command(command(root, "python3").args([
        "-I",
        "deploy/cluster-bootstrap.py",
        "service-configs",
        "--stage",
        stage.name(),
        "--features",
        features.name(),
        "--config",
        &required("LABWEAVER_BOOTSTRAP_VARS")?,
    ]))?;
    if stage != Stage::Prod {
        template_step(root, stage, "template-open")?;
    }
    job(
        root,
        stage,
        manifest,
        site,
        "migration",
        &["python3", "-I", "/workspace/containers/cluster-migrate.py"],
        900,
        false,
    )?;
    if stage != Stage::Prod {
        template_step(root, stage, "template-seal")?;
    }
    helm(root, stage, "labweaver", &[&site_values, &values])?;
    // Configuration Secrets change without a pod-template change, so a Helm
    // upgrade alone leaves running services on the previous files (observed as
    // workers keeping a stale runtime image reference). Roll the stage after
    // the upgrade so every pod loads the applied configuration.
    let mut restart = kube(root)?;
    restart.args([
        "-n",
        &format!("lw-{}", stage.name()),
        "rollout",
        "restart",
        "deploy",
        "-l",
        &format!("labweaver.io/stage={}", stage.name()),
    ]);
    run_command(&mut restart)?;
    Ok(())
}
fn template_step(root: &Path, stage: Stage, action: &str) -> Result<(), AppError> {
    run_command(command(root, "python3").args([
        "-I",
        "deploy/cluster-bootstrap.py",
        action,
        "--stage",
        stage.name(),
        "--config",
        &required("LABWEAVER_BOOTSTRAP_VARS")?,
    ]))?;
    Ok(())
}
fn job(
    root: &Path,
    stage: Stage,
    manifest: &DigestManifest,
    site: &Site,
    kind: &str,
    args: &[&str],
    deadline: u64,
    smoke: bool,
) -> Result<(), AppError> {
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io)?
        .as_nanos();
    let name = format!("lw-{}-{kind}-{epoch}", stage.name());
    let migration = matches!(kind, "migration" | "migration-resolve");
    let image_key = match kind {
        "migration" | "migration-resolve" => "migration",
        "web" => "web-test-runner",
        _ => "test-runner",
    };
    let image = manifest
        .images
        .get(image_key)
        .ok_or_else(|| invalid("runner image missing"))?;
    let account = if migration {
        "migration"
    } else {
        "verification"
    };
    let mut env = vec![
        json!({"name":"LABWEAVER_STAGE","value":stage.name()}),
        json!({"name":"LABWEAVER_BASE_URL","value":site.portal_url}),
        json!({"name":"LABWEAVER_OIDC_ISSUER","value":site.issuer}),
        json!({"name":"LABWEAVER_VERIFICATION_AUTH_FILE","value":"/run/verification/auth.json"}),
    ];
    if migration {
        let mut get = kube(root)?;
        get.args([
            "get",
            "namespace",
            "kube-system",
            "-o",
            "jsonpath={.metadata.uid}",
        ]);
        let cluster_uid = run_command(&mut get)?;
        for (key, value) in [
            ("LABWEAVER_CLUSTER_UID", cluster_uid),
            ("LABWEAVER_RELEASE_ID", uuid::Uuid::now_v7().to_string()),
            ("LABWEAVER_GIT_COMMIT", manifest.source_commit.clone()),
            (
                "LABWEAVER_BUILD_DIGEST",
                image.rsplit('@').next().unwrap_or("").to_owned(),
            ),
            ("LABWEAVER_JOB_ID", uuid::Uuid::now_v7().to_string()),
            ("LABWEAVER_ATTEMPT_ID", uuid::Uuid::now_v7().to_string()),
            (
                "LABWEAVER_MIGRATIONS_ROOT",
                "/workspace/migrations".to_owned(),
            ),
        ] {
            env.push(json!({"name":key,"value":value}));
        }
    } else if !smoke {
        env.push(json!({"name":"LABWEAVER_TEST_DATABASE_URL","valueFrom":{"secretKeyRef":{"name":"lw-test-database","key":"url"}}}));
        env.push(json!({"name":"LABWEAVER_TEST_DATABASE_TEMPLATE","value":"lw_test_template"}));
    }
    if smoke {
        env.push(json!({"name":"LABWEAVER_SMOKE_ONLY","value":"1"}));
        let budget = deadline.saturating_sub(SMOKE_CLEANUP_MARGIN_SECONDS);
        env.push(json!({"name":"LABWEAVER_SMOKE_BUDGET_SECONDS","value":budget.to_string()}));
    }
    let env_from = if migration {
        vec![json!({"secretRef":{"name":"lw-migration-database"}})]
    } else {
        Vec::<Value>::new()
    };
    let mut definition = json!({
        "apiVersion":"batch/v1", "kind":"Job",
        "metadata":{"name":name,"namespace":stage.namespace(),"labels":{"labweaver.io/stage":stage.name(),"labweaver.io/verification":"true"}},
        "spec":{"backoffLimit":0,"activeDeadlineSeconds":deadline,"ttlSecondsAfterFinished":86400,"template":{
            "metadata":{"labels":{"labweaver.io/stage":stage.name()}},
            "spec":{"restartPolicy":"Never","serviceAccountName":account,"automountServiceAccountToken":false,
                "imagePullSecrets":[{"name":"harbor-pull"}],
                "securityContext":{"runAsNonRoot":true,"runAsUser":1000,"fsGroup":1000,"seccompProfile":{"type":"RuntimeDefault"}},
                "containers":[{"name":"runner","image":image,"command":args,"env":env,"envFrom":env_from,
                    "resources":{"requests":{"cpu":"250m","memory":"512Mi"},"limits":{"cpu":"2","memory":"4Gi"}},
                    "securityContext":{"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}},
                    "volumeMounts":[{"name":"auth","mountPath":"/run/verification","readOnly":true},{"name":"tmp","mountPath":"/tmp"},{"name":"database-ca","mountPath":"/run/database","readOnly":true}]}],
                "volumes":[{"name":"auth","secret":{"secretName":if smoke {"lw-smoke-auth"} else {"lw-verification-auth"},"optional":migration}},{"name":"tmp","emptyDir":{}},{"name":"database-ca","secret":{"secretName":"lw-database-ca"}}]
            }
        }}
    });
    if !migration && kind != "web" && !smoke {
        let spec = &mut definition["spec"]["template"]["spec"];
        spec["serviceAccountName"] = json!("test-runner");
        spec["initContainers"] = json!([{
            "name":"configuration", "image":manifest.images["resource-service"],
            "command":["/usr/local/bin/lw-config-install"],
            "securityContext":{"allowPrivilegeEscalation":false,"readOnlyRootFilesystem":true,"capabilities":{"drop":["ALL"]}},
            "volumeMounts":[{"name":"configuration-source","mountPath":"/run/config-source","readOnly":true},{"name":"configuration","mountPath":"/etc/labweaver"}]
        }]);
        spec["volumes"].as_array_mut().unwrap().extend([
            json!({"name":"configuration-source","secret":{"secretName":"verification-configuration","defaultMode":288}}),
            json!({"name":"configuration","emptyDir":{"medium":"Memory"}}),
            json!({"name":"tls","secret":{"secretName":"resource-service-tls","defaultMode":288}}),
            json!({"name":"kubernetes-identity","projected":{"defaultMode":288,"sources":[{"serviceAccountToken":{"path":"token","expirationSeconds":3600}},{"configMap":{"name":"kube-root-ca.crt","items":[{"key":"ca.crt","path":"ca.crt"}]}}]}}),
            json!({"name":"gateway-configuration","secret":{"secretName":"access-gateway-configuration","defaultMode":288,"items":[
                {"key":"config.yaml","path":"config.yaml"},{"key":"ca.pem","path":"ca.pem"},
                {"key":"browser-client-secret","path":"browser-client-secret"},
                {"key":"service-client-secret","path":"service-client-secret"},
                {"key":"session-keyring","path":"session-keyring"}]}}),
            json!({"name":"gateway-tls","secret":{"secretName":"access-gateway-public-tls","defaultMode":288}}),
        ]);
        let runner = &mut spec["containers"][0];
        runner["volumeMounts"].as_array_mut().unwrap().extend([
            json!({"name":"configuration","mountPath":"/etc/labweaver","readOnly":true}),
            json!({"name":"tls","mountPath":"/run/tls","readOnly":true}),
            json!({"name":"kubernetes-identity","mountPath":"/run/kubernetes","readOnly":true}),
            json!({"name":"gateway-configuration","mountPath":"/run/gateway-config-source","readOnly":true}),
            json!({"name":"gateway-tls","mountPath":"/run/gateway-tls","readOnly":true}),
        ]);
        for (key, value) in [
            (
                "LABWEAVER_TEST_RESOURCE_CONFIG",
                "/etc/labweaver/config.yaml".to_owned(),
            ),
            (
                "LABWEAVER_TEST_KUBECONFIG",
                "/etc/labweaver/kubeconfig".to_owned(),
            ),
            ("LABWEAVER_TEST_CA_FILE", "/etc/labweaver/ca.pem".to_owned()),
            (
                "LABWEAVER_TEST_RESOURCE_BASE_URL",
                format!("https://resource-service.{}.svc:8443/", stage.namespace()),
            ),
        ] {
            runner["env"]
                .as_array_mut()
                .unwrap()
                .push(json!({"name":key,"value":value}));
        }
    }
    let mut create = kube(root)?;
    create.args(["create", "-f", "-"]);
    stdin_json(create, &definition)?;
    let expires = Instant::now() + Duration::from_secs(deadline + 90);
    loop {
        let mut get = kube(root)?;
        get.args([
            "-n",
            &stage.namespace(),
            "get",
            "pods",
            "-l",
            &format!("job-name={name}"),
            "-o",
            "json",
        ]);
        let pods: Value = serde_json::from_str(&run_command(&mut get)?).map_err(io)?;
        for pod in pods["items"].as_array().into_iter().flatten() {
            for container in pod["status"]["containerStatuses"]
                .as_array()
                .into_iter()
                .flatten()
            {
                if let Some(code) = container["state"]["terminated"]["exitCode"].as_i64() {
                    println!(
                        "job={}/{} pod={} image={} exitCode={code}",
                        stage.namespace(),
                        name,
                        pod["metadata"]["name"].as_str().unwrap_or("unknown"),
                        image
                    );
                    if code == 0 {
                        return Ok(());
                    }
                    return Err(AppError::ExternalCommand {
                        role: "cluster test Job",
                        code: i32::try_from(code).ok(),
                        detail: None,
                    });
                }
            }
        }
        let mut get_job = kube(root)?;
        get_job.args(["-n", &stage.namespace(), "get", "job", &name, "-o", "json"]);
        let state: Value = serde_json::from_str(&run_command(&mut get_job)?).map_err(io)?;
        if state["status"]["conditions"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|c| c["type"] == "Failed" && c["status"] == "True")
        {
            return Err(invalid(format!(
                "Job {name} failed before a container exit code was available"
            )));
        }
        if Instant::now() >= expires {
            return Err(invalid(format!("Job {name} observation deadline exceeded")));
        }
        thread::sleep(Duration::from_secs(2));
    }
}
pub(crate) fn run(workflow: ClusterCommand) -> Result<(), AppError> {
    let root = repository_root();
    match workflow {
        ClusterCommand::Bootstrap { stage } => bootstrap(&root, stage),
        ClusterCommand::Build {
            stage,
            features,
            services_only,
            skip_runtime,
            components,
            fast,
        } => {
            if stage == Stage::Prod {
                return Err(invalid("production only receives promoted digests"));
            }
            build(
                &root,
                stage,
                features,
                services_only,
                skip_runtime,
                &components,
                fast,
            )
        }
        ClusterCommand::Apply { stage, features } => {
            let site = site(&root, stage)?;
            let manifest = load_manifest(&root, stage, &site.registry)?;
            apply(&root, stage, features, &manifest, &site)
        }
        ClusterCommand::MigrationResolve {
            stage,
            attempt,
            reason,
        } => {
            if reason.trim().is_empty() {
                return Err(invalid("migration resolution requires a nonempty reason"));
            }
            let site = site(&root, stage)?;
            job(
                &root,
                stage,
                &load_manifest(&root, stage, &site.registry)?,
                &site,
                "migration-resolve",
                &[
                    "/usr/local/bin/lw-migrate",
                    "resolve",
                    "--attempt",
                    &attempt.to_string(),
                    "--reason",
                    &reason,
                ],
                900,
                false,
            )
        }
        ClusterCommand::Test { stage, suite } => {
            stage.allow_test()?;
            let site = site(&root, stage)?;
            let m = load_manifest(&root, stage, &site.registry)?;
            run_command(command(&root, "python3").args([
                "-I",
                "deploy/cluster-verification.py",
                "--stage",
                stage.name(),
            ]))?;
            let kind = if matches!(suite, Suite::Web) {
                "web"
            } else {
                "test"
            };
            job(
                &root,
                stage,
                &m,
                &site,
                kind,
                &[
                    "python3",
                    "-I",
                    "/workspace/containers/cluster-tests.py",
                    suite.name(),
                ],
                3600,
                false,
            )
        }
        ClusterCommand::Smoke { stage } => {
            let site = site(&root, stage)?;
            job(
                &root,
                stage,
                &load_manifest(&root, stage, &site.registry)?,
                &site,
                "smoke",
                &["python3", "-I", "/workspace/containers/cluster-smoke.py"],
                SMOKE_DEADLINE_SECONDS,
                true,
            )
        }
        ClusterCommand::Promote { from, to, features } => {
            let (source, target) = (site(&root, from)?, site(&root, to)?);
            let promoted = load_manifest(&root, from, &source.registry)?.promoted(
                from,
                to,
                &target.registry,
            )?;
            apply(&root, to, features, &promoted, &target)?;
            save_manifest(&root, &promoted, &target.registry)
        }
    }
}
