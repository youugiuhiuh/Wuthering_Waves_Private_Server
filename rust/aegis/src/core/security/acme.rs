use crate::core::{paths::acme, types::DnsProvider};
use anyhow::{Context, Result, bail};
use percent_encoding::percent_decode_str;
use sha2::{Digest, Sha256};
use std::{
    fmt, fs,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    process::{Output, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use x509_parser::{extensions::GeneralName, pem::Pem, prelude::FromDer};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(120);
const CLOUDFLARE_API_BASE: &str = "https://api.cloudflare.com/client/v4";
const PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(10);
const MIN_VALIDITY: u64 = 30 * 24 * 60 * 60;
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(2);
const ACME_SERVER: &str = "letsencrypt";
const STAGING_SERVER: &str = "letsencrypt_test";
const STAGING_TIMEOUT: Duration = Duration::from_secs(300);
const ACME_SH_VERSION: &str = "3.1.7";
const ACME_SH_SHA256: &str = "e068807a3e296dd3f45070335f9dc091ecfac3049faa1fb5e1ef89f7a9836655";
const ACME_SH_MAX_ARCHIVE_BYTES: u64 = 5 * 1024 * 1024;
// Two passes cover direct and once-wrapped provider output without unbounded decoding.
const CREDENTIAL_ENCODING_DEPTH: usize = 2;
#[cfg(target_os = "linux")]
const PROCESS_TOKEN_ENV: &str = "AEGIS_ACME_PROCESS_TOKEN";

const DNS_CREDENTIAL_VARS: &[&str] = &[
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "CF_Token",
    "CF_Zone_ID",
    "CF_Account_ID",
    "SAVED_AWS_ACCESS_KEY_ID",
    "SAVED_AWS_SECRET_ACCESS_KEY",
    "SAVED_CF_Token",
    "SAVED_CF_Zone_ID",
    "SAVED_CF_Account_ID",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertPaths {
    pub fullchain: PathBuf,
    pub privkey: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcmeFailureKind {
    Authentication,
    Scope,
    Dns,
    Network,
    Timeout,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AcmeCommandError {
    kind: AcmeFailureKind,
}

impl AcmeCommandError {
    pub fn new(kind: AcmeFailureKind) -> Self {
        Self { kind }
    }

    pub fn kind(&self) -> AcmeFailureKind {
        self.kind
    }

    pub fn code(&self) -> &'static str {
        match self.kind {
            AcmeFailureKind::Authentication => "ACME-AUTH",
            AcmeFailureKind::Scope => "ACME-SCOPE",
            AcmeFailureKind::Dns => "ACME-DNS",
            AcmeFailureKind::Network => "ACME-NETWORK",
            AcmeFailureKind::Timeout => "ACME-TIMEOUT",
            AcmeFailureKind::Unknown => "ACME-UNKNOWN",
        }
    }
}

impl fmt::Display for AcmeCommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for AcmeCommandError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AcmeStageEvent {
    TrialStarting,
    ProductionStarting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AcmeFailureStage {
    Preflight,
    Trial,
    Production,
}

impl AcmeFailureStage {
    fn label(self) -> &'static str {
        match self {
            Self::Preflight => "preflight",
            Self::Trial => "trial",
            Self::Production => "production",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AcmeStageError {
    kind: AcmeFailureKind,
    stage: AcmeFailureStage,
}

impl AcmeStageError {
    pub fn new(kind: AcmeFailureKind, stage: AcmeFailureStage) -> Self {
        Self { kind, stage }
    }

    pub fn kind(&self) -> AcmeFailureKind {
        self.kind
    }

    pub fn stage(&self) -> AcmeFailureStage {
        self.stage
    }
}

impl fmt::Display for AcmeStageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}/{}",
            AcmeCommandError::new(self.kind).code(),
            self.stage().label()
        )
    }
}

impl std::error::Error for AcmeStageError {}

pub(crate) type AcmeStageFuture<'a> = Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;
pub(crate) type AcmeProgress<'a> =
    &'a (dyn Fn(AcmeStageEvent) -> AcmeStageFuture<'a> + Send + Sync);

pub(crate) fn acme_error_kind(error: &anyhow::Error) -> Option<AcmeFailureKind> {
    if let Some(staged) = error.downcast_ref::<AcmeStageError>() {
        return Some(staged.kind());
    }
    error
        .downcast_ref::<AcmeCommandError>()
        .map(AcmeCommandError::kind)
}

fn stage_error(stage: AcmeFailureStage, error: anyhow::Error) -> anyhow::Error {
    let kind = acme_error_kind(&error).unwrap_or(AcmeFailureKind::Unknown);
    AcmeStageError::new(kind, stage).into()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XhttpDeployMode {
    Reality,
    Tls {
        domain: String,
        cert_paths: CertPaths,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AcmeCertificateOperation {
    Issue,
    Renew,
}

pub struct AcmeManager;

impl AcmeManager {
    pub fn validate_domain(input: &str) -> Result<String> {
        if !input.is_ascii() {
            bail!("domain must contain ASCII characters only");
        }

        let domain = input
            .strip_suffix('.')
            .unwrap_or(input)
            .to_ascii_lowercase();
        if domain.len() > 253 || !domain.contains('.') {
            bail!("domain must be a dotted DNS name of at most 253 characters");
        }

        for label in domain.split('.') {
            if label.is_empty()
                || label.len() > 63
                || !label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                || !label
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                || !label
                    .as_bytes()
                    .last()
                    .is_some_and(u8::is_ascii_alphanumeric)
            {
                bail!("domain contains an invalid DNS label");
            }
        }

        Ok(domain)
    }

    pub fn cert_paths(domain: &str) -> Result<CertPaths> {
        let domain = Self::validate_domain(domain)?;
        let directory = Path::new(acme::CERT_ROOT).join(domain);
        Ok(CertPaths {
            fullchain: directory.join("fullchain.pem"),
            privkey: directory.join("privkey.pem"),
        })
    }

    fn ecc_domain_config_path_at(domain: &str, acme_home: &Path) -> Result<PathBuf> {
        let domain = Self::validate_domain(domain)?;
        Ok(acme_home
            .join(format!("{domain}_ecc"))
            .join(format!("{domain}.conf")))
    }

    fn ecc_domain_config_path(domain: &str) -> Result<PathBuf> {
        Self::ecc_domain_config_path_at(domain, Path::new(acme::HOME))
    }

    pub(crate) fn operation_for_domain(domain: &str) -> Result<AcmeCertificateOperation> {
        let state_config = Self::ecc_domain_config_path(domain)?;
        Self::operation_for_domain_at(domain, &state_config)
    }

    fn operation_for_domain_at(
        domain: &str,
        state_config: &Path,
    ) -> Result<AcmeCertificateOperation> {
        Self::validate_domain(domain)?;
        Ok(if state_config.is_file() {
            AcmeCertificateOperation::Renew
        } else {
            AcmeCertificateOperation::Issue
        })
    }

    pub fn configured_provider_for_domain(domain: &str) -> Result<Option<DnsProvider>> {
        Self::configured_provider_for_domain_at(
            domain,
            Path::new(acme::HOME),
            Path::new(acme::ACCOUNT_CONF),
        )
    }

    fn configured_provider_for_domain_at(
        domain: &str,
        acme_home: &Path,
        account_conf: &Path,
    ) -> Result<Option<DnsProvider>> {
        let domain_config = Self::ecc_domain_config_path_at(domain, acme_home)?;
        let domain_config = fs::read_to_string(domain_config).unwrap_or_default();
        let account_config = fs::read_to_string(account_conf).unwrap_or_default();
        Ok(configured_provider_from_configs(
            &domain_config,
            &account_config,
        ))
    }

    pub async fn ensure_installed() -> Result<PathBuf> {
        if Path::new(acme::BIN).is_file() {
            tighten_acme_permissions()?;
            return Ok(PathBuf::from(acme::BIN));
        }

        let url = acme_sh_download_url();
        let max_filesize = ACME_SH_MAX_ARCHIVE_BYTES.to_string();
        let output = run_command(
            "curl",
            &[
                "-fsSL",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--max-redirs",
                "3",
                "--max-filesize",
                &max_filesize,
                &url,
            ],
            &[],
        )
        .await?;
        let archive = output.stdout;
        let limit = usize::try_from(ACME_SH_MAX_ARCHIVE_BYTES).unwrap_or(usize::MAX);
        if archive.is_empty() {
            bail!("acme.sh archive download from {url} was empty");
        }
        if archive.len() > limit {
            bail!("acme.sh archive download from {url} exceeded {ACME_SH_MAX_ARCHIVE_BYTES} bytes");
        }
        verify_sha256_hex(&archive, ACME_SH_SHA256)?;

        let directory = tempfile::tempdir().context("failed to create acme.sh temp dir")?;
        let archive_path = directory.path().join("acme.sh.zip");
        fs::write(&archive_path, &archive).context("failed to write acme.sh archive")?;
        let script = extract_acme_sh_archive(&archive_path, directory.path())?;
        let root = script
            .parent()
            .context("acme.sh extracted path has no parent directory")?;

        run_command_in_dir(
            "sh",
            &["./acme.sh", "--install", "--nocron", "--home", acme::HOME],
            &[],
            root,
        )
        .await?;
        if !Path::new(acme::BIN).is_file() {
            bail!("ACME installer completed without creating {}", acme::BIN);
        }
        run_command(acme::BIN, &["--install-cronjob", "--home", acme::HOME], &[]).await?;
        tighten_acme_permissions()?;
        Ok(PathBuf::from(acme::BIN))
    }

    pub async fn cert_valid(domain: &str) -> Option<CertPaths> {
        let domain = Self::validate_domain(domain).ok()?;
        let paths = Self::cert_paths(&domain).ok()?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_secs()
            .try_into()
            .ok()?;
        certificate_files_valid(&domain, &paths, now)
            .await
            .then_some(paths)
    }

    // AcmeProgress 是 crate 内类型，保留 issue_cert 的既有 pub 签名。
    #[allow(private_interfaces)]
    pub async fn issue_cert(
        domain: &str,
        provider: DnsProvider,
        credentials: Option<(&str, &str)>,
        progress: Option<AcmeProgress<'_>>,
    ) -> Result<CertPaths> {
        let operation = Self::operation_for_domain(domain)?;
        Self::issue_cert_for_operation(domain, provider, credentials, operation, progress).await
    }

    pub(crate) async fn issue_cert_for_operation(
        domain: &str,
        provider: DnsProvider,
        credentials: Option<(&str, &str)>,
        operation: AcmeCertificateOperation,
        progress: Option<AcmeProgress<'_>>,
    ) -> Result<CertPaths> {
        let domain = Self::validate_domain(domain)?;
        let paths = Self::cert_paths(&domain)?;
        let directory = paths
            .fullchain
            .parent()
            .context("certificate path has no parent directory")?;
        tokio::fs::create_dir_all(directory).await?;
        tighten_cert_permissions(&paths)?;
        let commands = certificate_commands(&domain, provider, operation, &paths)?;
        let names = provider.credential_names();
        let environment = credentials
            .map(|(first, second)| {
                vec![
                    (names.0.to_string(), first.to_string()),
                    (names.1.to_string(), second.to_string()),
                ]
            })
            .unwrap_or_default();
        if matches!(provider, DnsProvider::Cloudflare) {
            let credentials = credentials
                .map(|(token, zone)| (token.to_string(), zone.to_string()))
                .or_else(|| stored_cloudflare_credentials(&domain));
            if let Some((token, zone_id)) = credentials {
                if let Some(kind) =
                    cloudflare_zone_probe(CLOUDFLARE_API_BASE, &token, &zone_id).await
                {
                    return Err(AcmeStageError::new(kind, AcmeFailureStage::Preflight).into());
                }
                if let Some(progress) = progress {
                    progress(AcmeStageEvent::TrialStarting).await?;
                }
                run_staging_issue(&domain, &token, &zone_id)
                    .await
                    .map_err(|error| stage_error(AcmeFailureStage::Trial, error))?;
                if let Some(progress) = progress {
                    progress(AcmeStageEvent::ProductionStarting).await?;
                }
            }
        }

        let command_result =
            execute_acme_sequence(commands, environment, |args, environment| async move {
                let arg_refs = args.iter().map(String::as_str).collect::<Vec<_>>();
                let env_refs = environment
                    .iter()
                    .map(|(name, value)| (name.as_str(), value.as_str()))
                    .collect::<Vec<_>>();
                run_command(acme::BIN, &arg_refs, &env_refs)
                    .await
                    .map(|_| ())
            })
            .await;
        tighten_acme_permissions()?;
        tighten_cert_permissions(&paths)?;
        command_result.map_err(|error| stage_error(AcmeFailureStage::Production, error))?;
        if !certificate_files_valid(
            &domain,
            &paths,
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64,
        )
        .await
        {
            return Err(stage_error(
                AcmeFailureStage::Production,
                anyhow::anyhow!("ACME command produced invalid certificate material"),
            ));
        }
        Ok(paths)
    }

    fn issue_args(domain: &str, provider: DnsProvider) -> Result<Vec<String>> {
        let domain = Self::validate_domain(domain)?;
        Ok(vec![
            "--issue".to_string(),
            "--server".to_string(),
            ACME_SERVER.to_string(),
            "--keylength".to_string(),
            "ec-256".to_string(),
            "--dns".to_string(),
            provider.acme_flag().to_string(),
            "-d".to_string(),
            domain,
        ])
    }

    fn renew_args(domain: &str) -> Result<Vec<String>> {
        let domain = Self::validate_domain(domain)?;
        Ok(vec![
            "--renew".to_string(),
            "--server".to_string(),
            ACME_SERVER.to_string(),
            "--ecc".to_string(),
            "-d".to_string(),
            domain,
            "--force".to_string(),
        ])
    }

    #[cfg(test)]
    fn install_args(domain: &str) -> Result<Vec<String>> {
        let domain = Self::validate_domain(domain)?;
        let paths = Self::cert_paths(&domain)?;
        Self::install_args_for_paths(&domain, &paths)
    }

    fn install_args_for_paths(domain: &str, paths: &CertPaths) -> Result<Vec<String>> {
        let domain = Self::validate_domain(domain)?;
        Ok(vec![
            "--install-cert".to_string(),
            "--ecc".to_string(),
            "-d".to_string(),
            domain,
            "--fullchain-file".to_string(),
            paths.fullchain.to_string_lossy().into_owned(),
            "--key-file".to_string(),
            paths.privkey.to_string_lossy().into_owned(),
        ])
    }
}

fn certificate_commands(
    domain: &str,
    provider: DnsProvider,
    operation: AcmeCertificateOperation,
    paths: &CertPaths,
) -> Result<Vec<Vec<String>>> {
    let domain = AcmeManager::validate_domain(domain)?;
    let primary = match operation {
        AcmeCertificateOperation::Issue => AcmeManager::issue_args(&domain, provider)?,
        AcmeCertificateOperation::Renew => AcmeManager::renew_args(&domain)?,
    };
    Ok(vec![
        primary,
        AcmeManager::install_args_for_paths(&domain, paths)?,
    ])
}

async fn execute_acme_sequence<F, Fut>(
    commands: Vec<Vec<String>>,
    environment: Vec<(String, String)>,
    mut execute: F,
) -> Result<()>
where
    F: FnMut(Vec<String>, Vec<(String, String)>) -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    let mut first_environment = Some(environment);
    for args in commands {
        execute(args, first_environment.take().unwrap_or_default()).await?;
    }
    Ok(())
}

fn configured_provider_from_configs(
    domain_config: &str,
    account_config: &str,
) -> Option<DnsProvider> {
    if assignment_value(domain_config, "CF_Token").is_some()
        && assignment_value(domain_config, "CF_Zone_ID").is_some()
    {
        return Some(DnsProvider::Cloudflare);
    }

    (has_non_empty_assignment(account_config, "AWS_ACCESS_KEY_ID")
        && has_non_empty_assignment(account_config, "AWS_SECRET_ACCESS_KEY"))
    .then_some(DnsProvider::Route53)
}

fn has_non_empty_assignment(config: &str, name: &str) -> bool {
    [format!("SAVED_{name}"), name.to_string()]
        .iter()
        .any(|candidate| assignment_value(config, candidate).is_some())
}

fn assignment_value<'a>(config: &'a str, name: &str) -> Option<&'a str> {
    config.lines().find_map(|line| {
        let line = line.trim().strip_prefix("export ").unwrap_or(line.trim());
        let (key, value) = line.split_once('=')?;
        (key.trim() == name)
            .then(|| parse_assignment_value(value))
            .flatten()
    })
}

fn parse_assignment_value(value: &str) -> Option<&str> {
    let value = value.trim();
    if let Some(quote) = value
        .chars()
        .next()
        .filter(|quote| matches!(quote, '\'' | '"'))
    {
        let quoted = &value[quote.len_utf8()..];
        let end = quoted.find(quote)?;
        let remainder = quoted[end + quote.len_utf8()..].trim();
        if !remainder.is_empty() && !remainder.starts_with('#') {
            return None;
        }
        let content = &quoted[..end];
        return if content.is_empty() {
            None
        } else {
            Some(content)
        };
    }
    let comment = value
        .char_indices()
        .find(|(index, character)| {
            *character == '#'
                && (*index == 0
                    || value[..*index]
                        .chars()
                        .next_back()
                        .is_some_and(char::is_whitespace))
        })
        .map_or(value, |(index, _)| &value[..index]);
    let result = comment.trim_end();
    if result.is_empty() {
        None
    } else {
        Some(result)
    }
}

async fn certificate_files_valid(domain: &str, paths: &CertPaths, now: i64) -> bool {
    let Ok(domain) = AcmeManager::validate_domain(domain) else {
        return false;
    };
    if !paths.fullchain.is_file() || !paths.privkey.is_file() {
        return false;
    }

    let Ok(pem_data) = fs::read(&paths.fullchain) else {
        return false;
    };
    let Ok((pem, _)) = Pem::read(std::io::Cursor::new(pem_data)) else {
        return false;
    };
    let Ok((_, certificate)) = x509_parser::certificate::X509Certificate::from_der(&pem.contents)
    else {
        return false;
    };
    let Some(minimum_expiry) = now.checked_add(MIN_VALIDITY as i64) else {
        return false;
    };
    if certificate.validity().not_before.timestamp() > now
        || certificate.validity().not_after.timestamp() <= minimum_expiry
        || !certificate_matches_domain(&certificate, &domain)
    {
        return false;
    }

    let (certificate_key, private_key) = tokio::join!(
        public_key(&paths.fullchain, true),
        public_key(&paths.privkey, false)
    );
    certificate_key
        .zip(private_key)
        .is_some_and(|(certificate_key, private_key)| certificate_key == private_key)
}

fn certificate_matches_domain(
    certificate: &x509_parser::certificate::X509Certificate<'_>,
    domain: &str,
) -> bool {
    match certificate.subject_alternative_name() {
        Ok(Some(names)) => names.value.general_names.iter().any(|name| {
            matches!(name, GeneralName::DNSName(pattern) if dns_name_matches(pattern, domain))
        }),
        Ok(None) => certificate
            .subject()
            .iter_common_name()
            .filter_map(|name| name.as_str().ok())
            .any(|pattern| dns_name_matches(pattern, domain)),
        Err(_) => false,
    }
}

fn dns_name_matches(pattern: &str, domain: &str) -> bool {
    let pattern = pattern.to_ascii_lowercase();
    let domain = domain.to_ascii_lowercase();
    if pattern == domain {
        return true;
    }
    pattern
        .strip_prefix("*.")
        .and_then(|suffix| domain.strip_suffix(suffix))
        .is_some_and(|prefix| prefix.ends_with('.') && !prefix[..prefix.len() - 1].contains('.'))
}

async fn public_key(path: &Path, certificate: bool) -> Option<Vec<u8>> {
    public_key_with_program("openssl", path, certificate, COMMAND_TIMEOUT).await
}

async fn public_key_with_program(
    program: &str,
    path: &Path,
    certificate: bool,
    timeout: Duration,
) -> Option<Vec<u8>> {
    let path = path.to_str()?;
    let args = if certificate {
        vec!["x509", "-in", path, "-pubkey", "-noout"]
    } else {
        vec!["pkey", "-in", path, "-pubout"]
    };
    run_command_with_timeout(program, &args, &[], timeout)
        .await
        .ok()
        .map(|output| output.stdout)
}

#[cfg(unix)]
fn set_mode_if_exists(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    if path.exists() {
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn set_mode_if_exists(_path: &Path, _mode: u32) -> Result<()> {
    Ok(())
}

fn acme_sh_download_url() -> String {
    format!("https://github.com/acmesh-official/acme.sh/archive/refs/tags/{ACME_SH_VERSION}.zip")
}

fn verify_sha256_hex(bytes: &[u8], expected_hex: &str) -> Result<()> {
    let actual = hex::encode(Sha256::digest(bytes));
    if actual.eq_ignore_ascii_case(expected_hex.trim()) {
        return Ok(());
    }
    bail!("acme.sh archive SHA-256 mismatch: expected {expected_hex}, got {actual}")
}

fn extract_acme_sh_archive(archive: &Path, destination: &Path) -> Result<PathBuf> {
    let file = fs::File::open(archive).context("failed to open acme.sh archive")?;
    let mut zip = zip::ZipArchive::new(file).context("acme.sh archive is not a valid zip")?;
    zip.extract(destination)
        .context("failed to extract acme.sh archive")?;
    find_acme_sh_script(destination).context("acme.sh script missing from extracted archive")
}

fn find_acme_sh_script(root: &Path) -> Option<PathBuf> {
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.file_name().is_some_and(|name| name == "acme.sh") && path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

fn tighten_acme_permissions() -> Result<()> {
    set_mode_if_exists(Path::new(acme::HOME), 0o700)?;
    set_mode_if_exists(Path::new(acme::ACCOUNT_CONF), 0o600)?;
    set_mode_if_exists(Path::new(acme::STAGING_CONFIG_HOME), 0o700)?;
    set_mode_if_exists(
        &Path::new(acme::STAGING_CONFIG_HOME).join("account.conf"),
        0o600,
    )
}

fn tighten_cert_permissions(paths: &CertPaths) -> Result<()> {
    if let Some(directory) = paths.fullchain.parent() {
        set_mode_if_exists(directory, 0o700)?;
    }
    set_mode_if_exists(&paths.fullchain, 0o600)?;
    set_mode_if_exists(&paths.privkey, 0o600)
}

fn cloudflare_preflight_kind(status: u16, body: &str) -> Option<AcmeFailureKind> {
    // 429/5xx 是服务端/限流问题，不是 token 问题，必须先判 Network 免得把用户赶去重填凭据。
    if status == 429 || status >= 500 {
        return Some(AcmeFailureKind::Network);
    }
    let Ok(json) = serde_json::from_str::<serde_json::Value>(body) else {
        return Some(AcmeFailureKind::Network);
    };
    let success = json.get("success").and_then(serde_json::Value::as_bool);
    if !(200..300).contains(&status) && success != Some(false) {
        return Some(AcmeFailureKind::Network);
    }
    if success == Some(true) {
        return None;
    }
    let error = json.get("errors").and_then(|errors| errors.get(0));
    let code = error
        .and_then(|error| error.get("code"))
        .and_then(serde_json::Value::as_u64);
    let message = error
        .and_then(|error| error.get("message"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(code, Some(9109 | 1000))
        || message.contains("invalid access token")
        || message.contains("invalid api token")
    {
        Some(AcmeFailureKind::Authentication)
    } else {
        Some(AcmeFailureKind::Scope)
    }
}

async fn cloudflare_zone_probe(
    base_url: &str,
    token: &str,
    zone_id: &str,
) -> Option<AcmeFailureKind> {
    let client = match reqwest::Client::builder()
        .timeout(PREFLIGHT_TIMEOUT)
        .build()
    {
        Ok(client) => client,
        Err(_) => return Some(AcmeFailureKind::Network),
    };
    let response = match client
        .get(format!("{base_url}/zones/{zone_id}"))
        .bearer_auth(token)
        .send()
        .await
    {
        Ok(response) => response,
        Err(_) => return Some(AcmeFailureKind::Network),
    };
    let status = response.status().as_u16();
    match response.text().await {
        Ok(body) => cloudflare_preflight_kind(status, &body),
        Err(_) => Some(AcmeFailureKind::Network),
    }
}

fn stored_cloudflare_credentials_at(domain: &str, acme_home: &Path) -> Option<(String, String)> {
    let path = AcmeManager::ecc_domain_config_path_at(domain, acme_home).ok()?;
    let config = fs::read_to_string(path).ok()?;
    Some((
        assignment_value(&config, "CF_Token")?.to_string(),
        assignment_value(&config, "CF_Zone_ID")?.to_string(),
    ))
}

fn stored_cloudflare_credentials(domain: &str) -> Option<(String, String)> {
    stored_cloudflare_credentials_at(domain, Path::new(acme::HOME))
}

fn staging_issue_args_at(domain: &str, home: &Path, config_home: &Path) -> Result<Vec<String>> {
    let domain = AcmeManager::validate_domain(domain)?;
    Ok(vec![
        "--issue".to_string(),
        "--server".to_string(),
        STAGING_SERVER.to_string(),
        "--keylength".to_string(),
        "ec-256".to_string(),
        "--dns".to_string(),
        DnsProvider::Cloudflare.acme_flag().to_string(),
        "-d".to_string(),
        domain,
        "--force".to_string(),
        "--home".to_string(),
        home.to_string_lossy().into_owned(),
        "--config-home".to_string(),
        config_home.to_string_lossy().into_owned(),
    ])
}

async fn run_staging_issue(domain: &str, token: &str, zone_id: &str) -> Result<()> {
    tokio::fs::create_dir_all(acme::STAGING_CONFIG_HOME).await?;
    tighten_acme_permissions()?;
    let args = staging_issue_args_at(
        domain,
        Path::new(acme::HOME),
        Path::new(acme::STAGING_CONFIG_HOME),
    )?;
    let arg_refs = args.iter().map(String::as_str).collect::<Vec<_>>();
    let result = run_command_with_timeout(
        acme::BIN,
        &arg_refs,
        &[("CF_Token", token), ("CF_Zone_ID", zone_id)],
        STAGING_TIMEOUT,
    )
    .await;
    tighten_acme_permissions()?;
    result?;
    Ok(())
}

fn classify_acme_failure(
    stdout: &[u8],
    stderr: &[u8],
    environment: &[(String, String)],
) -> AcmeFailureKind {
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(stdout),
        String::from_utf8_lossy(stderr)
    );
    let mut values = environment
        .iter()
        .map(|(_, value)| value.as_str())
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();
    values
        .sort_unstable_by(|left, right| right.len().cmp(&left.len()).then_with(|| left.cmp(right)));
    values.dedup();

    let mut representations = values
        .into_iter()
        .flat_map(|value| {
            std::iter::once(normalize_percent_escapes(value.to_string()))
                .chain(canonicalized_views(value))
        })
        .collect::<Vec<_>>();
    representations
        .sort_unstable_by(|left, right| right.len().cmp(&left.len()).then_with(|| left.cmp(right)));
    representations.dedup();
    let texts = canonicalized_views(&text)
        .into_iter()
        .map(|mut text| {
            for representation in &representations {
                text = text.replace(representation, "[REDACTED]");
            }
            text.to_ascii_lowercase()
        })
        .collect::<Vec<_>>();

    let contains = |signatures: &[&str]| {
        signatures
            .iter()
            .any(|signature| texts.iter().all(|text| text.contains(signature)))
    };
    if contains(&[
        "invalid access token",
        "invalid api token",
        "authentication error",
        "unauthorized",
        "\"code\":9109",
        "\"code\":10000",
        "signaturedoesnotmatch",
        "invalidclienttokenid",
        "invalidaccesskeyid",
    ]) {
        AcmeFailureKind::Authentication
    } else if contains(&[
        "invalid domain",
        "permission denied",
        "forbidden",
        "not authorized",
        "accessdenied",
        "zone not found",
        "no matching zone",
        "domain not found",
    ]) {
        AcmeFailureKind::Scope
    } else if contains(&[
        "add txt record error",
        "error adding txt",
        "can not get record id",
        "delete record error",
        "dns problem",
        "dns validation error",
    ]) {
        AcmeFailureKind::Dns
    } else if contains(&[
        "could not resolve host",
        "connection timed out",
        "connection refused",
        "network is unreachable",
        "ssl connect error",
        "tls connect error",
        "order status",
        "rate limit",
        // Let's Encrypt 的速率限制原文是 rateLimited / too many failed authorizations，
        // 没有空格也不是 "rate limit"，不补就会退化成 ACME-UNKNOWN。
        "ratelimited",
        "too many failed authorizations",
        "too many certificates",
    ]) {
        AcmeFailureKind::Network
    } else {
        AcmeFailureKind::Unknown
    }
}

fn normalize_percent_escapes(text: String) -> String {
    let mut bytes = text.into_bytes();
    for index in 0..bytes.len().saturating_sub(2) {
        if bytes[index] == b'%'
            && bytes[index + 1].is_ascii_hexdigit()
            && bytes[index + 2].is_ascii_hexdigit()
        {
            bytes[index + 1].make_ascii_uppercase();
            bytes[index + 2].make_ascii_uppercase();
        }
    }
    String::from_utf8(bytes).expect("percent-escape normalization preserves UTF-8")
}

fn canonicalized_views(value: &str) -> Vec<String> {
    let raw = normalize_percent_escapes(value.to_string());
    let mut percent = raw.clone();
    let mut form = raw;
    for _ in 0..CREDENTIAL_ENCODING_DEPTH {
        percent = normalize_percent_escapes(
            percent_decode_str(&percent)
                .decode_utf8_lossy()
                .into_owned(),
        );
        form = normalize_percent_escapes(
            percent_decode_str(&form.replace('+', " "))
                .decode_utf8_lossy()
                .into_owned(),
        );
    }
    let mut views = vec![percent];
    if views[0] != form {
        views.push(form);
    }
    views
}

fn acme_command_failure(
    is_acme_program: bool,
    timed_out: bool,
    stdout: &[u8],
    stderr: &[u8],
    environment: &[(String, String)],
) -> Option<AcmeCommandError> {
    if !is_acme_program {
        return None;
    }
    let kind = if timed_out {
        AcmeFailureKind::Timeout
    } else {
        classify_acme_failure(stdout, stderr, environment)
    };
    Some(AcmeCommandError::new(kind))
}

fn is_acme_program(program: &str) -> bool {
    program == acme::BIN
}

async fn run_command(program: &str, args: &[&str], environment: &[(&str, &str)]) -> Result<Output> {
    let owned_env: Vec<(String, String)> = environment
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    let stripped_env: Vec<String> = DNS_CREDENTIAL_VARS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    run_command_inner(
        program,
        args,
        owned_env,
        &stripped_env,
        COMMAND_TIMEOUT,
        is_acme_program(program),
        None,
    )
    .await
}

async fn run_command_in_dir(
    program: &str,
    args: &[&str],
    environment: &[(&str, &str)],
    dir: &Path,
) -> Result<Output> {
    let owned_env: Vec<(String, String)> = environment
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    let stripped_env: Vec<String> = DNS_CREDENTIAL_VARS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    run_command_inner(
        program,
        args,
        owned_env,
        &stripped_env,
        COMMAND_TIMEOUT,
        is_acme_program(program),
        Some(dir),
    )
    .await
}

async fn run_command_with_timeout(
    program: &str,
    args: &[&str],
    environment: &[(&str, &str)],
    timeout: Duration,
) -> Result<Output> {
    let owned_env: Vec<(String, String)> = environment
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    let stripped_env: Vec<String> = DNS_CREDENTIAL_VARS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    run_command_inner(
        program,
        args,
        owned_env,
        &stripped_env,
        timeout,
        is_acme_program(program),
        None,
    )
    .await
}

async fn run_command_inner(
    program: &str,
    args: &[&str],
    environment: Vec<(String, String)>,
    strip_vars: &[String],
    timeout: Duration,
    is_acme_program: bool,
    current_dir: Option<&Path>,
) -> Result<Output> {
    #[cfg(target_os = "linux")]
    let process_token = process_token();
    #[cfg(target_os = "linux")]
    let mut command = {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "kill -STOP $$; exec \"$@\"",
            "aegis-acme-command",
            program,
        ]);
        command.args(args).env(PROCESS_TOKEN_ENV, &process_token);
        command
    };
    #[cfg(not(target_os = "linux"))]
    let mut command = {
        let mut command = Command::new(program);
        command.args(args);
        command
    };
    if let Some(dir) = current_dir {
        command.current_dir(dir);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(target_os = "linux")]
    {
        // SAFETY: prctl is called with the documented subreaper option and integer flag.
        if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) } != 0 {
            bail!("failed to configure subprocess isolation");
        }
        command.process_group(0);
    }
    for name in strip_vars {
        command.env_remove(name.as_str());
    }
    for (name, value) in &environment {
        command.env(name.as_str(), value.as_str());
    }

    let child = command
        .spawn()
        .with_context(|| format!("failed to start {program}"))?;
    let mut cleanup = CommandCleanup::new(child);
    let process_id = cleanup
        .child_mut()
        .id()
        .context("subprocess has no process ID")? as i32;
    #[cfg(target_os = "linux")]
    let process_scope =
        initialize_process_scope(process_id, process_token, cleanup.child_mut()).await?;
    #[cfg(not(target_os = "linux"))]
    let process_scope = ProcessScope { pid: process_id };
    cleanup.set_scope(process_scope);
    let mut stdout = cleanup
        .child_mut()
        .stdout
        .take()
        .context("subprocess stdout unavailable")?;
    let mut stderr = cleanup
        .child_mut()
        .stderr
        .take()
        .context("subprocess stderr unavailable")?;
    let mut stdout_task = tokio::spawn(async move {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).await.map(|_| bytes)
    });
    let mut stderr_task = tokio::spawn(async move {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).await.map(|_| bytes)
    });

    let deadline = tokio::time::Instant::now() + timeout;
    let status = match tokio::time::timeout_at(deadline, cleanup.child_mut().wait()).await {
        Ok(status) => status.context("failed to wait for subprocess")?,
        Err(_) => {
            stdout_task.abort();
            stderr_task.abort();
            cleanup.cleanup().await;
            let _ = stdout_task.await;
            let _ = stderr_task.await;
            if let Some(error) = acme_command_failure(is_acme_program, true, b"", b"", &environment)
            {
                return Err(error.into());
            }
            bail!("command timed out after {} seconds", timeout.as_secs());
        }
    };
    let output = tokio::time::timeout_at(deadline, async {
        let stdout = (&mut stdout_task)
            .await
            .context("stdout reader task failed")??;
        let stderr = (&mut stderr_task)
            .await
            .context("stderr reader task failed")??;
        Ok::<_, anyhow::Error>((stdout, stderr))
    })
    .await;
    let (stdout, stderr) = match output {
        Ok(output) => output?,
        Err(_) => {
            stdout_task.abort();
            stderr_task.abort();
            cleanup.cleanup().await;
            let _ = stdout_task.await;
            let _ = stderr_task.await;
            if let Some(error) = acme_command_failure(is_acme_program, true, b"", b"", &environment)
            {
                return Err(error.into());
            }
            bail!("command timed out after {} seconds", timeout.as_secs());
        }
    };
    cleanup.disarm();
    if !status.success() {
        if let Some(error) =
            acme_command_failure(is_acme_program, false, &stdout, &stderr, &environment)
        {
            return Err(error.into());
        }
        bail!("command {program} failed with status {status}");
    }
    Ok(Output {
        status,
        stdout: if is_acme_program { Vec::new() } else { stdout },
        stderr: if is_acme_program { Vec::new() } else { stderr },
    })
}

async fn terminate_subprocess_tree(scope: &ProcessScope, child: &mut tokio::process::Child) {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = scope.pid;
        let _ = child.start_kill();
        let _ = tokio::time::timeout(CLEANUP_TIMEOUT, child.wait()).await;
    }
    #[cfg(target_os = "linux")]
    terminate_and_reap_process_scope(scope, child).await;
}

#[cfg(target_os = "linux")]
async fn terminate_and_reap_process_scope(scope: &ProcessScope, child: &mut tokio::process::Child) {
    let scope = scope.clone();
    let descendants = tokio::time::timeout(
        CLEANUP_TIMEOUT * 2,
        tokio::task::spawn_blocking(move || stop_and_kill_subtree(&scope)),
    )
    .await
    .ok()
    .and_then(|result| result.ok())
    .unwrap_or_default();
    let _ = tokio::time::timeout(CLEANUP_TIMEOUT, child.wait()).await;
    let _ = tokio::time::timeout(
        CLEANUP_TIMEOUT,
        tokio::task::spawn_blocking(move || reap_descendants(descendants)),
    )
    .await;
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ProcessIdentity {
    pid: i32,
    start_time: u64,
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone)]
struct ProcessScope {
    root: ProcessIdentity,
    token: String,
}

#[cfg(not(target_os = "linux"))]
struct ProcessScope {
    pid: i32,
}

struct CommandCleanup {
    child: Option<tokio::process::Child>,
    scope: Option<ProcessScope>,
    runtime: tokio::runtime::Handle,
    #[cfg(all(test, target_os = "linux"))]
    cleanup_pause: Option<(
        tokio::sync::oneshot::Sender<()>,
        tokio::sync::oneshot::Receiver<()>,
    )>,
}

impl CommandCleanup {
    fn new(child: tokio::process::Child) -> Self {
        Self {
            child: Some(child),
            scope: None,
            runtime: tokio::runtime::Handle::current(),
            #[cfg(all(test, target_os = "linux"))]
            cleanup_pause: None,
        }
    }

    fn child_mut(&mut self) -> &mut tokio::process::Child {
        self.child.as_mut().expect("child is present until cleanup")
    }

    fn set_scope(&mut self, scope: ProcessScope) {
        self.scope = Some(scope);
    }

    fn start_cleanup(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        let mut child = self.child.take()?;
        let scope = self.scope.take();
        #[cfg(all(test, target_os = "linux"))]
        let cleanup_pause = self.cleanup_pause.take();
        Some(self.runtime.spawn(async move {
            #[cfg(all(test, target_os = "linux"))]
            if let Some((started, resume)) = cleanup_pause {
                let _ = started.send(());
                let _ = resume.await;
            }
            cleanup_owned_child(&mut child, scope.as_ref()).await;
        }))
    }

    async fn cleanup(&mut self) {
        if let Some(task) = self.start_cleanup()
            && let Err(error) = task.await
        {
            log::error!("command cleanup task failed: {error}");
        }
    }

    #[cfg(all(test, target_os = "linux"))]
    fn pause_cleanup(
        &mut self,
        started: tokio::sync::oneshot::Sender<()>,
        resume: tokio::sync::oneshot::Receiver<()>,
    ) {
        self.cleanup_pause = Some((started, resume));
    }

    fn disarm(&mut self) {
        self.scope = None;
        self.child = None;
    }
}

impl Drop for CommandCleanup {
    fn drop(&mut self) {
        drop(self.start_cleanup());
    }
}

async fn cleanup_owned_child(child: &mut tokio::process::Child, scope: Option<&ProcessScope>) {
    if let Some(scope) = scope {
        terminate_subprocess_tree(scope, child).await;
    } else {
        let _ = child.start_kill();
        let _ = tokio::time::timeout(CLEANUP_TIMEOUT, child.wait()).await;
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy)]
struct ProcessEntry {
    identity: ProcessIdentity,
    state: char,
}

#[cfg(target_os = "linux")]
async fn initialize_process_scope(
    pid: i32,
    token: String,
    child: &mut tokio::process::Child,
) -> Result<ProcessScope> {
    let root = process_entry(pid).context("failed to establish subprocess identity")?;
    let deadline = tokio::time::Instant::now() + CLEANUP_TIMEOUT;
    loop {
        let current = process_entry(pid);
        if !identity_matches(root.identity, current) {
            bail!("subprocess identity changed during startup");
        }
        if current.is_some_and(|entry| entry.state == 'T') {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            signal_if_same(root.identity, libc::SIGKILL);
            let _ = tokio::time::timeout(CLEANUP_TIMEOUT, child.wait()).await;
            bail!("subprocess startup timed out");
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    if !signal_if_same(root.identity, libc::SIGCONT) {
        bail!("subprocess identity changed before startup");
    }
    Ok(ProcessScope {
        root: root.identity,
        token,
    })
}

#[cfg(target_os = "linux")]
fn process_token() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TOKEN: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    format!(
        "{}-{nanos}-{}",
        std::process::id(),
        NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)
    )
}

#[cfg(target_os = "linux")]
fn stop_and_kill_subtree(scope: &ProcessScope) -> Vec<ProcessIdentity> {
    let mut tracked = std::collections::HashMap::from([(scope.root.pid, scope.root)]);
    signal_if_same(scope.root, libc::SIGSTOP);
    let deadline = std::time::Instant::now() + CLEANUP_TIMEOUT;

    loop {
        let added = process_snapshot()
            .into_iter()
            .filter(|entry| process_has_token(entry.identity.pid, &scope.token))
            .filter(|entry| !tracked.contains_key(&entry.identity.pid))
            .map(|entry| entry.identity)
            .collect::<Vec<_>>();
        for identity in &added {
            tracked.insert(identity.pid, *identity);
            signal_if_same(*identity, libc::SIGSTOP);
        }
        if added.is_empty() || std::time::Instant::now() >= deadline {
            break;
        }
    }

    let identities = tracked.into_values().collect::<Vec<_>>();
    for identity in &identities {
        signal_if_same(*identity, libc::SIGKILL);
    }
    identities
}

#[cfg(target_os = "linux")]
fn process_has_token(pid: i32, token: &str) -> bool {
    let expected = format!("{PROCESS_TOKEN_ENV}={token}");
    fs::read(format!("/proc/{pid}/environ"))
        .ok()
        .is_some_and(|environment| {
            environment
                .split(|byte| *byte == 0)
                .any(|value| value == expected.as_bytes())
        })
}

#[cfg(target_os = "linux")]
fn process_snapshot() -> Vec<ProcessEntry> {
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().to_string_lossy().parse::<i32>().ok())
        .filter_map(process_entry)
        .collect()
}

#[cfg(target_os = "linux")]
fn process_entry(pid: i32) -> Option<ProcessEntry> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields = stat
        .get(stat.rfind(')')? + 2..)?
        .split_whitespace()
        .collect::<Vec<_>>();
    Some(ProcessEntry {
        identity: ProcessIdentity {
            pid,
            start_time: fields.get(19)?.parse().ok()?,
        },
        state: fields.first()?.chars().next()?,
    })
}

#[cfg(target_os = "linux")]
fn identity_matches(expected: ProcessIdentity, current: Option<ProcessEntry>) -> bool {
    current.is_some_and(|entry| entry.identity == expected)
}

#[cfg(target_os = "linux")]
fn signal_if_same(identity: ProcessIdentity, signal: i32) -> bool {
    if identity_matches(identity, process_entry(identity.pid)) {
        // SAFETY: identity was read from /proc and revalidated immediately before signaling.
        return unsafe { libc::kill(identity.pid, signal) } == 0;
    }
    false
}

#[cfg(target_os = "linux")]
fn reap_descendants(identities: Vec<ProcessIdentity>) {
    let mut pending = identities
        .into_iter()
        .map(|identity| identity.pid)
        .collect::<std::collections::HashSet<_>>();
    let deadline = std::time::Instant::now() + CLEANUP_TIMEOUT;
    while !pending.is_empty() && std::time::Instant::now() < deadline {
        pending.retain(|pid| {
            let mut status = 0;
            // SAFETY: status is writable and waitpid is scoped to a known descendant PID.
            unsafe { libc::waitpid(*pid, &mut status, libc::WNOHANG) == 0 }
        });
        if !pending.is_empty() {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::DnsProvider;
    use std::{
        path::PathBuf,
        process::Stdio,
        sync::{Arc, Mutex},
    };
    use tokio::io::AsyncWriteExt;

    fn generated_certificate(domain: &str, with_san: bool) -> (tempfile::TempDir, CertPaths) {
        let directory = tempfile::tempdir().unwrap();
        let fullchain = directory.path().join("fullchain.pem");
        let privkey = directory.path().join("privkey.pem");
        let mut command = std::process::Command::new("openssl");
        command.args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            privkey.to_str().unwrap(),
            "-out",
            fullchain.to_str().unwrap(),
            "-days",
            "90",
            "-subj",
            &format!("/CN={domain}"),
        ]);
        if with_san {
            command.args(["-addext", &format!("subjectAltName=DNS:{domain}")]);
        }
        assert!(
            command
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
        );
        (directory, CertPaths { fullchain, privkey })
    }

    fn unix_now() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    #[test]
    fn classifies_safe_acme_failures() {
        let cases = [
            (
                r#"{\"errors\":[{\"code\":9109,\"message\":\"Invalid access token\"}]}"#,
                AcmeFailureKind::Authentication,
            ),
            ("invalid domain", AcmeFailureKind::Scope),
            ("Add txt record error.", AcmeFailureKind::Dns),
            ("curl: (6) Could not resolve host", AcmeFailureKind::Network),
            (
                r#"{"type":"urn:ietf:params:acme:error:rateLimited","detail":"too many failed authorizations (5)"}"#,
                AcmeFailureKind::Network,
            ),
            ("unrecognized provider response", AcmeFailureKind::Unknown),
        ];
        for (stderr, expected) in cases {
            assert_eq!(classify_acme_failure(b"", stderr.as_bytes(), &[]), expected);
        }
    }

    #[test]
    fn command_error_never_contains_credentials_or_raw_output() {
        let environment = vec![
            ("CF_Token".to_string(), "token-secret/value".to_string()),
            ("CF_Account_ID".to_string(), "account-secret".to_string()),
        ];
        let kind = classify_acme_failure(
            b"",
            b"unrecognized token-secret/value account-secret private detail",
            &environment,
        );
        let error = AcmeCommandError::new(kind).to_string();
        assert_eq!(error, "ACME-UNKNOWN");
        assert!(!error.contains("token-secret"));
        assert!(!error.contains("account-secret"));
        assert!(!error.contains("private detail"));
    }

    #[test]
    fn stage_error_keeps_kind_and_reports_stage() {
        let staged: anyhow::Error =
            AcmeStageError::new(AcmeFailureKind::Authentication, AcmeFailureStage::Preflight)
                .into();
        assert_eq!(
            acme_error_kind(&staged),
            Some(AcmeFailureKind::Authentication)
        );
        assert_eq!(
            staged.downcast_ref::<AcmeStageError>().map(|e| e.stage()),
            Some(AcmeFailureStage::Preflight)
        );
        let plain: anyhow::Error = AcmeCommandError::new(AcmeFailureKind::Scope).into();
        assert_eq!(acme_error_kind(&plain), Some(AcmeFailureKind::Scope));
        assert_eq!(acme_error_kind(&anyhow::anyhow!("boom")), None);
        assert!(staged.to_string().contains("preflight"));
    }

    #[test]
    fn credential_redaction_handles_overlapping_values() {
        let environment = vec![
            ("SHORT".to_string(), "prefix-".to_string()),
            ("LONG".to_string(), "prefix-unauthorized".to_string()),
        ];
        assert_eq!(
            classify_acme_failure(b"", b"prefix-unauthorized", &environment),
            AcmeFailureKind::Unknown
        );
    }

    #[test]
    fn credential_redaction_handles_case_equivalent_percent_escapes() {
        let environment = vec![("TOKEN".to_string(), "a/:unauthorized".to_string())];
        assert_eq!(
            classify_acme_failure(b"", b"a%2f%3Aunauthorized", &environment),
            AcmeFailureKind::Unknown
        );
    }

    #[test]
    fn credential_redaction_handles_form_encoded_spaces() {
        let environment = vec![("TOKEN".to_string(), "secret unauthorized".to_string())];
        assert_eq!(
            classify_acme_failure(b"", b"secret+unauthorized", &environment),
            AcmeFailureKind::Unknown
        );
    }

    #[test]
    fn credential_redaction_handles_mixed_percent_encoding() {
        let environment = vec![("TOKEN".to_string(), "a/:unauthorized".to_string())];
        assert_eq!(
            classify_acme_failure(b"", b"a/%3Aunauthorized", &environment),
            AcmeFailureKind::Unknown
        );
    }

    #[test]
    fn credential_redaction_handles_two_encoding_levels() {
        let environment = vec![("TOKEN".to_string(), "a/:unauthorized".to_string())];
        assert_eq!(
            classify_acme_failure(b"", b"a%252F%3Aunauthorized", &environment),
            AcmeFailureKind::Unknown
        );
    }

    #[test]
    fn malformed_percent_escapes_remain_classifiable() {
        assert_eq!(
            classify_acme_failure(b"", b"%GG unauthorized", &[]),
            AcmeFailureKind::Authentication
        );
    }

    #[test]
    fn canonicalization_handles_fully_encoded_and_malformed_values() {
        let credential = canonicalized_views("a/:unauthorized");
        let fully_encoded = canonicalized_views("%61%2F%3A%75%6E%61%75%74%68%6F%72%69%7A%65%64");

        assert!(fully_encoded.iter().any(|view| credential.contains(view)));
        assert_eq!(canonicalized_views("%GG"), vec!["%GG"]);
    }

    #[test]
    fn converts_acme_command_failures_to_typed_errors() {
        assert!(is_acme_program(acme::BIN));
        assert!(!is_acme_program("sh"));
        let classified =
            acme_command_failure(true, false, b"", b"Add txt record error.", &[]).unwrap();
        assert_eq!(classified.kind(), AcmeFailureKind::Dns);

        let timed_out = acme_command_failure(true, true, b"", b"", &[]).unwrap();
        assert_eq!(timed_out.kind(), AcmeFailureKind::Timeout);
        assert!(acme_command_failure(false, false, b"", b"invalid domain", &[]).is_none());
        assert!(acme_command_failure(false, true, b"", b"", &[]).is_none());
    }

    struct EnvRestore {
        name: &'static str,
        value: Option<std::ffi::OsString>,
    }

    impl EnvRestore {
        fn set(name: &'static str, value: &str) -> Self {
            let previous = std::env::var_os(name);
            // SAFETY: credential environment mutation is serialized by the test attribute.
            unsafe {
                std::env::set_var(name, value);
            }
            Self {
                name,
                value: previous,
            }
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            // SAFETY: credential environment mutation is serialized by the test attribute.
            unsafe {
                if let Some(value) = &self.value {
                    std::env::set_var(self.name, value);
                } else {
                    std::env::remove_var(self.name);
                }
            }
        }
    }

    #[test]
    fn validates_plain_dns_names_only() {
        assert_eq!(
            AcmeManager::validate_domain("Example.COM.").unwrap(),
            "example.com"
        );
        for value in [
            "",
            "localhost",
            "-bad.example",
            "bad_.example",
            "a..example.com",
            "example.com;id",
        ] {
            assert!(
                AcmeManager::validate_domain(value).is_err(),
                "accepted {value}"
            );
        }
    }

    #[test]
    fn cert_paths_cannot_escape_root() {
        let paths = AcmeManager::cert_paths("example.com").unwrap();
        assert_eq!(
            paths.fullchain,
            PathBuf::from("/root/cert/example.com/fullchain.pem")
        );
        assert!(AcmeManager::cert_paths("../../etc").is_err());
    }

    #[test]
    fn issue_arguments_use_letsencrypt_without_destination_paths() {
        let args = AcmeManager::issue_args("example.com", DnsProvider::Cloudflare).unwrap();
        assert_eq!(
            args,
            vec![
                "--issue",
                "--server",
                "letsencrypt",
                "--keylength",
                "ec-256",
                "--dns",
                "dns_cf",
                "-d",
                "example.com",
            ]
        );
        assert!(!args.iter().any(|arg| arg == "--ecc"));
    }

    #[test]
    fn renewal_arguments_use_letsencrypt_and_force() {
        assert_eq!(
            AcmeManager::renew_args("example.com").unwrap(),
            vec![
                "--renew",
                "--server",
                "letsencrypt",
                "--ecc",
                "-d",
                "example.com",
                "--force",
            ]
        );
    }

    #[test]
    fn install_arguments_target_production_certificate_paths() {
        assert_eq!(
            AcmeManager::install_args("example.com").unwrap(),
            vec![
                "--install-cert",
                "--ecc",
                "-d",
                "example.com",
                "--fullchain-file",
                "/root/cert/example.com/fullchain.pem",
                "--key-file",
                "/root/cert/example.com/privkey.pem",
            ]
        );
    }

    #[test]
    fn ecc_domain_config_path_is_validated_and_domain_specific() {
        assert_eq!(
            AcmeManager::ecc_domain_config_path("Example.COM.").unwrap(),
            PathBuf::from("/root/.acme.sh/example.com_ecc/example.com.conf")
        );
        assert!(AcmeManager::ecc_domain_config_path("../../etc").is_err());
    }

    #[test]
    fn acme_state_present_renews_when_destination_is_missing() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().join("example.com.conf");
        fs::write(&state, "Le_Domain='example.com'\n").unwrap();
        let paths = CertPaths {
            fullchain: directory.path().join("missing-fullchain.pem"),
            privkey: directory.path().join("missing-privkey.pem"),
        };

        let operation = AcmeManager::operation_for_domain_at("example.com", &state).unwrap();
        let commands =
            certificate_commands("example.com", DnsProvider::Cloudflare, operation, &paths)
                .unwrap();

        assert_eq!(commands[0], AcmeManager::renew_args("example.com").unwrap());
        assert_eq!(commands[1][0], "--install-cert");
    }

    #[test]
    fn absent_acme_state_issues_when_destination_is_present() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().join("missing-domain.conf");
        let paths = CertPaths {
            fullchain: directory.path().join("fullchain.pem"),
            privkey: directory.path().join("privkey.pem"),
        };
        fs::write(&paths.fullchain, "stale destination").unwrap();
        fs::write(&paths.privkey, "stale destination").unwrap();

        let operation = AcmeManager::operation_for_domain_at("example.com", &state).unwrap();
        let commands =
            certificate_commands("example.com", DnsProvider::Cloudflare, operation, &paths)
                .unwrap();

        assert_eq!(
            commands[0],
            AcmeManager::issue_args("example.com", DnsProvider::Cloudflare).unwrap()
        );
        assert_eq!(commands[1][0], "--install-cert");
    }

    #[test]
    fn selected_operation_survives_acme_state_change() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().join("example.com.conf");
        let paths = CertPaths {
            fullchain: directory.path().join("fullchain.pem"),
            privkey: directory.path().join("privkey.pem"),
        };
        let operation = AcmeManager::operation_for_domain_at("example.com", &state).unwrap();
        assert_eq!(operation, AcmeCertificateOperation::Issue);

        fs::write(&state, "Le_Domain='example.com'\n").unwrap();
        let commands =
            certificate_commands("example.com", DnsProvider::Cloudflare, operation, &paths)
                .unwrap();

        assert_eq!(commands[0][0], "--issue");
    }

    #[tokio::test]
    async fn acme_sequence_stops_before_install_after_primary_failure() {
        let calls = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
        let recorded = Arc::clone(&calls);
        let commands = vec![
            vec!["--issue".to_string()],
            vec!["--install-cert".to_string()],
        ];

        let result = execute_acme_sequence(
            commands,
            vec![("CF_Token".to_string(), "secret".to_string())],
            move |args, environment| {
                let recorded = Arc::clone(&recorded);
                async move {
                    recorded.lock().unwrap().push(args);
                    assert_eq!(environment.len(), 1);
                    bail!("primary failed")
                }
            },
        )
        .await;

        assert!(result.is_err());
        assert_eq!(*calls.lock().unwrap(), vec![vec!["--issue".to_string()]]);
    }

    #[tokio::test]
    async fn acme_sequence_installs_without_provider_credentials() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&calls);
        execute_acme_sequence(
            vec![
                vec!["--issue".to_string()],
                vec!["--install-cert".to_string()],
            ],
            vec![
                ("CF_Token".to_string(), "token".to_string()),
                ("CF_Zone_ID".to_string(), "zone".to_string()),
            ],
            move |args, environment| {
                let recorded = Arc::clone(&recorded);
                async move {
                    recorded.lock().unwrap().push((args, environment));
                    Ok(())
                }
            },
        )
        .await
        .unwrap();

        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].1.len(), 2);
        assert!(calls[1].1.is_empty());
    }

    #[tokio::test]
    async fn acme_sequence_completes_only_after_install_succeeds() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&calls);
        execute_acme_sequence(
            vec![
                vec!["--issue".to_string()],
                vec!["--install-cert".to_string()],
            ],
            Vec::new(),
            move |args, _| {
                let recorded = Arc::clone(&recorded);
                async move {
                    recorded.lock().unwrap().push(args.clone());
                    if args[0] == "--install-cert" {
                        bail!("install failed");
                    }
                    Ok(())
                }
            },
        )
        .await
        .unwrap_err();

        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                vec!["--issue".to_string()],
                vec!["--install-cert".to_string()],
            ]
        );
    }

    #[test]
    fn every_ca_command_is_letsencrypt_only() {
        for args in [
            AcmeManager::issue_args("example.com", DnsProvider::Cloudflare).unwrap(),
            AcmeManager::renew_args("example.com").unwrap(),
        ] {
            assert!(
                args.windows(2)
                    .any(|pair| pair == ["--server", "letsencrypt"])
            );
            assert!(
                !args
                    .iter()
                    .any(|arg| arg.to_ascii_lowercase().contains("zerossl"))
            );
        }
    }

    #[test]
    fn discovers_cloudflare_credentials_from_ecc_domain_config() {
        let directory = tempfile::tempdir().unwrap();
        let domain_directory = directory.path().join("example.com_ecc");
        fs::create_dir(&domain_directory).unwrap();
        fs::write(
            domain_directory.join("example.com.conf"),
            "CF_Token='token-value'\nCF_Zone_ID='zone-value'\n",
        )
        .unwrap();
        let account = directory.path().join("account.conf");
        fs::write(&account, "").unwrap();

        assert_eq!(
            AcmeManager::configured_provider_for_domain_at(
                "Example.COM.",
                directory.path(),
                &account,
            )
            .unwrap(),
            Some(DnsProvider::Cloudflare)
        );
    }

    #[test]
    fn account_only_cloudflare_zone_id_is_not_discovered() {
        assert_eq!(
            configured_provider_from_configs(
                "",
                "CF_Token='token-value'\nCF_Zone_ID='zone-value'\n"
            ),
            None
        );
    }

    #[test]
    fn cloudflare_account_id_is_not_a_supported_contract() {
        assert_eq!(
            configured_provider_from_configs(
                "CF_Token='token-value'\nCF_Account_ID='account-value'\n",
                ""
            ),
            None
        );
    }

    #[test]
    fn cloudflare_domain_config_requires_exact_assignment_names() {
        assert_eq!(
            configured_provider_from_configs(
                "NOT_CF_Token='token-value'\nNOT_CF_Zone_ID='zone-value'\n",
                ""
            ),
            None
        );
    }

    #[test]
    fn assignment_parser_rejects_unterminated_quotes() {
        for config in ["CF_Token='unterminated\n", "CF_Token=\"unterminated\n"] {
            assert_eq!(assignment_value(config, "CF_Token"), None);
        }
    }

    #[test]
    fn assignment_parser_rejects_trailing_garbage_after_quotes() {
        for config in ["CF_Token='token' garbage\n", "CF_Token=\"token\"; next\n"] {
            assert_eq!(assignment_value(config, "CF_Token"), None);
        }
    }

    #[test]
    fn assignment_parser_rejects_empty_quoted_values() {
        for config in ["CF_Token=''\n", "CF_Token=\"\" # unset\n"] {
            assert_eq!(assignment_value(config, "CF_Token"), None);
        }
    }

    #[test]
    fn assignment_parser_accepts_valid_quoted_and_unquoted_values() {
        let cases = [
            ("CF_Token=token-value\n", "token-value"),
            ("export CF_Token = 'single-value' # note\n", "single-value"),
            ("CF_Token=\"double-value\"\n", "double-value"),
            ("CF_Token=unquoted-value # note\n", "unquoted-value"),
        ];
        for (config, expected) in cases {
            assert_eq!(assignment_value(config, "CF_Token"), Some(expected));
        }
    }

    #[test]
    fn malformed_cloudflare_domain_config_is_not_discovered() {
        assert_eq!(
            configured_provider_from_configs(
                "CF_Token='unterminated\nCF_Zone_ID='zone-value'\n",
                ""
            ),
            None
        );
    }

    #[test]
    fn domain_provider_discovery_rejects_invalid_domains_before_io() {
        assert!(AcmeManager::configured_provider_for_domain("../../etc").is_err());
    }

    #[test]
    fn other_providers_remain_discoverable_from_account_config() {
        assert_eq!(
            configured_provider_from_configs(
                "",
                "SAVED_AWS_ACCESS_KEY_ID='id'\nSAVED_AWS_SECRET_ACCESS_KEY='secret'\n"
            ),
            Some(DnsProvider::Route53)
        );
    }

    #[test]
    fn ignores_empty_saved_provider_credentials() {
        let config = "SAVED_CF_Token=''\nSAVED_CF_Zone_ID='zone-value'\n";
        assert_eq!(configured_provider_from_configs(config, ""), None);
    }

    #[test]
    fn ignores_quoted_empty_credentials_followed_by_comments() {
        let config = "SAVED_CF_Token='' # unset\nSAVED_CF_Zone_ID='zone-value'\n";
        assert_eq!(configured_provider_from_configs(config, ""), None);
    }

    #[test]
    fn detects_non_empty_legacy_provider_credentials() {
        let config = "AWS_ACCESS_KEY_ID=legacy-id\nAWS_SECRET_ACCESS_KEY=legacy-secret\n";
        assert_eq!(
            configured_provider_from_configs("", config),
            Some(DnsProvider::Route53)
        );
    }

    #[tokio::test]
    async fn accepts_valid_certificate_material() {
        let (_directory, paths) = generated_certificate("example.com", true);
        assert!(certificate_files_valid("example.com", &paths, unix_now()).await);
    }

    #[tokio::test]
    async fn accepts_matching_common_name_when_san_is_absent() {
        let (_directory, paths) = generated_certificate("example.com", false);
        assert!(certificate_files_valid("example.com", &paths, unix_now()).await);
    }

    #[tokio::test]
    async fn accepts_normalized_domain_for_certificate_matching() {
        let (_directory, paths) = generated_certificate("example.com", true);
        assert!(certificate_files_valid("Example.COM.", &paths, unix_now()).await);
    }

    #[tokio::test]
    async fn rejects_not_yet_valid_certificate() {
        let (_directory, paths) = generated_certificate("example.com", true);
        assert!(!certificate_files_valid("example.com", &paths, 0).await);
    }

    #[tokio::test]
    async fn rejects_certificate_for_another_domain() {
        let (_directory, paths) = generated_certificate("other.example", true);
        assert!(!certificate_files_valid("example.com", &paths, unix_now()).await);
    }

    #[tokio::test]
    async fn rejects_mismatched_private_key() {
        let (_first_directory, mut paths) = generated_certificate("example.com", true);
        let (_second_directory, second_paths) = generated_certificate("example.com", true);
        paths.privkey = second_paths.privkey;
        assert!(!certificate_files_valid("example.com", &paths, unix_now()).await);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn public_key_command_uses_bounded_runner() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let program = directory.path().join("slow-openssl");
        let key = directory.path().join("key.pem");
        fs::write(&program, "#!/bin/sh\nsleep 2\n").unwrap();
        fs::write(&key, "unused").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        let started = tokio::time::Instant::now();
        let result = public_key_with_program(
            program.to_str().unwrap(),
            &key,
            false,
            Duration::from_millis(100),
        )
        .await;
        assert!(result.is_none());
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[cfg(unix)]
    #[test]
    fn tightens_certificate_file_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let (_directory, paths) = generated_certificate("example.com", true);
        tighten_cert_permissions(&paths).unwrap();
        assert_eq!(
            fs::metadata(paths.fullchain).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(paths.privkey).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[tokio::test]
    async fn command_failure_does_not_return_stderr() {
        let error = run_command_with_timeout(
            "sh",
            &["-c", "printf transformed-secret >&2; exit 7"],
            &[],
            Duration::from_secs(1),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("status"));
        assert!(!error.contains("transformed-secret"));
    }

    #[tokio::test]
    async fn acme_like_success_discards_captured_output_at_process_boundary() {
        let output = run_command_inner(
            "sh",
            &[
                "-c",
                "printf success-secret; printf success-error-secret >&2",
            ],
            Vec::new(),
            &[],
            Duration::from_secs(1),
            true,
            None,
        )
        .await
        .unwrap();

        assert!(output.status.success());
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
    }

    #[tokio::test]
    async fn acme_like_nonzero_returns_typed_error_at_process_boundary() {
        let error = run_command_inner(
            "sh",
            &["-c", "printf 'Add txt record error. private' >&2; exit 7"],
            Vec::new(),
            &[],
            Duration::from_secs(1),
            true,
            None,
        )
        .await
        .unwrap_err();

        assert_eq!(
            error
                .downcast_ref::<AcmeCommandError>()
                .map(|error| error.kind()),
            Some(AcmeFailureKind::Dns)
        );
        assert_eq!(error.to_string(), "ACME-DNS");
    }

    #[tokio::test]
    async fn non_acme_success_preserves_captured_output() {
        let output = run_command_inner(
            "sh",
            &["-c", "printf ordinary-output; printf ordinary-error >&2"],
            Vec::new(),
            &[],
            Duration::from_secs(1),
            false,
            None,
        )
        .await
        .unwrap();

        assert_eq!(output.stdout, b"ordinary-output");
        assert_eq!(output.stderr, b"ordinary-error");
    }

    #[serial_test::serial]
    #[tokio::test]
    async fn child_receives_only_selected_provider_credentials() {
        let _environment = [
            EnvRestore::set("SAVED_AWS_SECRET_ACCESS_KEY", "parent-aws-secret"),
            EnvRestore::set("SAVED_CF_Token", "parent-saved-token"),
            EnvRestore::set("CF_Account_ID", "parent-account-id"),
            EnvRestore::set("SAVED_CF_Account_ID", "parent-saved-account-id"),
            EnvRestore::set("ACME_OPERATIONAL_TEST", "retained"),
        ];
        run_command_with_timeout(
            "sh",
            &[
                "-c",
                "test -z \"${SAVED_AWS_SECRET_ACCESS_KEY+x}\" && test -z \"${SAVED_CF_Token+x}\" && test -z \"${CF_Account_ID+x}\" && test -z \"${SAVED_CF_Account_ID+x}\" && test \"$ACME_OPERATIONAL_TEST\" = retained && test -n \"$CF_Token\" && test -n \"$CF_Zone_ID\"",
            ],
            &[("CF_Token", "selected-token"), ("CF_Zone_ID", "selected-zone")],
            Duration::from_secs(2),
        )
        .await
        .unwrap();
    }

    #[serial_test::serial]
    #[tokio::test]
    async fn route53_credentials_isolated_from_other_providers() {
        let _environment = [
            EnvRestore::set("CF_Token", "parent-cf-token"),
            EnvRestore::set("SAVED_CF_Token", "parent-saved-cf"),
            EnvRestore::set("ACME_OPERATIONAL_TEST", "retained"),
        ];
        run_command_with_timeout(
            "sh",
            &[
                "-c",
                "test -z \"${CF_Token+x}\" && test -z \"${SAVED_CF_Token+x}\" && test \"$ACME_OPERATIONAL_TEST\" = retained && test -n \"$AWS_ACCESS_KEY_ID\" && test -n \"$AWS_SECRET_ACCESS_KEY\"",
            ],
            &[("AWS_ACCESS_KEY_ID", "selected-aws-key"), ("AWS_SECRET_ACCESS_KEY", "selected-aws-secret")],
            Duration::from_secs(2),
        )
        .await
        .unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn startup_cleanup_terminates_self_stopped_wrapper() {
        let mut command = Command::new("sh");
        command
            .args(["-c", "kill -STOP $$; exec sleep 60"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        let child = command.spawn().unwrap();
        let pid = child.id().unwrap() as i32;
        let cleanup = CommandCleanup::new(child);
        tokio::time::timeout(Duration::from_secs(2), async {
            while !process_entry(pid).is_some_and(|entry| entry.state == 'T') {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();

        drop(cleanup);

        tokio::time::timeout(Duration::from_secs(2), async {
            while process_entry(pid).is_some() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("startup cleanup left the self-stopped wrapper alive");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn cancelling_command_future_terminates_child() {
        let directory = tempfile::tempdir().unwrap();
        let root_pid = Arc::new(directory.path().join("root-pid"));
        let descendant_pid = Arc::new(directory.path().join("descendant-pid"));
        let root_pid_for_task = root_pid.clone();
        let descendant_pid_for_task = descendant_pid.clone();
        let task = tokio::spawn(async move {
            run_command_with_timeout(
                "sh",
                &[
                    "-c",
                    "printf %s $$ > \"$1\"; setsid sh -c 'printf %s $$ > \"$1\"; exec sleep 60' sh \"$2\" & wait",
                    "sh",
                    root_pid_for_task.to_str().unwrap(),
                    descendant_pid_for_task.to_str().unwrap(),
                ],
                &[],
                Duration::from_secs(60),
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            while !root_pid.exists() || !descendant_pid.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let root_pid = fs::read_to_string(&*root_pid)
            .unwrap()
            .parse::<i32>()
            .unwrap();
        let descendant_pid = fs::read_to_string(&*descendant_pid)
            .unwrap()
            .parse::<i32>()
            .unwrap();
        task.abort();
        let _ = task.await;
        tokio::time::timeout(Duration::from_secs(2), async {
            while process_entry(root_pid).is_some() || process_entry(descendant_pid).is_some() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("cancelled command left its child or detached descendant alive");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn cancelling_explicit_cleanup_keeps_process_tree_cleanup_running() {
        let directory = tempfile::tempdir().unwrap();
        let root_pid_path = directory.path().join("root-pid");
        let descendant_pid_path = directory.path().join("descendant-pid");
        let token = process_token();
        let mut command = Command::new("sh");
        command
            .args([
                "-c",
                "kill -STOP $$; exec \"$@\"",
                "aegis-cleanup-test",
                "sh",
                "-c",
                "printf %s $$ > \"$1\"; setsid sh -c 'printf %s $$ > \"$1\"; exec sleep 60' sh \"$2\" & wait",
                "sh",
                root_pid_path.to_str().unwrap(),
                descendant_pid_path.to_str().unwrap(),
            ])
            .env(PROCESS_TOKEN_ENV, &token)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        let child = command.spawn().unwrap();
        let pid = child.id().unwrap() as i32;
        let mut cleanup = CommandCleanup::new(child);
        let scope = initialize_process_scope(pid, token, cleanup.child_mut())
            .await
            .unwrap();
        let rescue_scope = scope.clone();
        cleanup.set_scope(scope);
        tokio::time::timeout(Duration::from_secs(2), async {
            while !root_pid_path.exists() || !descendant_pid_path.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let root_pid = fs::read_to_string(root_pid_path)
            .unwrap()
            .parse::<i32>()
            .unwrap();
        let descendant_pid = fs::read_to_string(descendant_pid_path)
            .unwrap()
            .parse::<i32>()
            .unwrap();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
        cleanup.pause_cleanup(started_tx, resume_rx);
        let task = tokio::spawn(async move {
            cleanup.cleanup().await;
        });
        started_rx.await.unwrap();

        task.abort();
        let _ = task.await;
        let _ = resume_tx.send(());

        let reaped = tokio::time::timeout(Duration::from_secs(2), async {
            while process_entry(root_pid).is_some() || process_entry(descendant_pid).is_some() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        if reaped.is_err() {
            let identities =
                tokio::task::spawn_blocking(move || stop_and_kill_subtree(&rescue_scope))
                    .await
                    .unwrap();
            tokio::task::spawn_blocking(move || reap_descendants(identities))
                .await
                .unwrap();
        }
        assert!(
            reaped.is_ok(),
            "cancelling explicit cleanup left its child or detached descendant alive"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn timeout_terminates_spawned_descendants() {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("descendant-survived");
        let result = tokio::time::timeout(
            Duration::from_millis(500),
            run_command_with_timeout(
                "sh",
                &[
                    "-c",
                    "(sleep 1; printf leaked > \"$1\") &",
                    "sh",
                    marker.to_str().unwrap(),
                ],
                &[],
                Duration::from_millis(100),
            ),
        )
        .await;
        let error = result
            .expect("runner exceeded its timeout")
            .expect_err("descendant unexpectedly survived command timeout");
        assert!(error.to_string().contains("timed out"));
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(!marker.exists());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn timeout_terminates_detached_descendants() {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("detached-descendant-survived");
        let result = tokio::time::timeout(
            Duration::from_millis(600),
            run_command_with_timeout(
                "sh",
                &[
                    "-c",
                    "setsid sh -c '(sleep 1; printf leaked > \"$1\")' sh \"$1\" & wait",
                    "sh",
                    marker.to_str().unwrap(),
                ],
                &[],
                Duration::from_millis(100),
            ),
        )
        .await;
        let bounded =
            matches!(result, Ok(Err(ref error)) if error.to_string().contains("timed out"));
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(bounded, "runner exceeded its timeout");
        assert!(!marker.exists());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn timeout_tracks_detached_descendant_after_root_exits() {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("orphaned-descendant-survived");
        let result = tokio::time::timeout(
            Duration::from_millis(600),
            run_command_with_timeout(
                "sh",
                &[
                    "-c",
                    "setsid sh -c '(sleep 1; printf leaked > \"$1\")' sh \"$1\" &",
                    "sh",
                    marker.to_str().unwrap(),
                ],
                &[],
                Duration::from_millis(100),
            ),
        )
        .await;
        let bounded =
            matches!(result, Ok(Err(ref error)) if error.to_string().contains("timed out"));
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(bounded, "runner exceeded its timeout");
        assert!(!marker.exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn process_identity_rejects_reused_pid() {
        let expected = ProcessIdentity {
            pid: 42,
            start_time: 100,
        };
        let same = ProcessEntry {
            identity: expected,
            state: 'S',
        };
        let reused = ProcessEntry {
            identity: ProcessIdentity {
                pid: 42,
                start_time: 101,
            },
            state: 'S',
        };
        assert!(identity_matches(expected, Some(same)));
        assert!(!identity_matches(expected, Some(reused)));
        assert!(!identity_matches(expected, None));
    }

    #[test]
    fn verify_sha256_hex_rejects_wrong_digest() {
        assert!(verify_sha256_hex(b"acme.sh archive", &"0".repeat(64)).is_err());
    }

    #[test]
    fn verify_sha256_hex_accepts_matching_digest() {
        let expected = hex::encode(Sha256::digest(b"acme.sh archive"));
        assert!(verify_sha256_hex(b"acme.sh archive", &expected).is_ok());
    }

    #[test]
    fn verify_sha256_hex_is_case_insensitive() {
        let expected = hex::encode(Sha256::digest(b"acme.sh archive")).to_uppercase();
        assert!(verify_sha256_hex(b"acme.sh archive", &expected).is_ok());
    }

    #[test]
    fn acme_sh_download_url_is_pinned() {
        let url = acme_sh_download_url();
        assert!(
            url.contains(ACME_SH_VERSION),
            "url must pin the version: {url}"
        );
        assert!(!url.contains("master"));
        assert!(!url.contains("latest"));
    }

    #[test]
    fn find_acme_sh_script_searches_nested_directories() {
        let directory = tempfile::tempdir().unwrap();
        let nested = directory.path().join("acme.sh-3.1.7");
        fs::create_dir_all(nested.join("deploy")).unwrap();
        fs::write(nested.join("acme.sh"), b"#!/bin/sh\n").unwrap();
        assert_eq!(
            find_acme_sh_script(directory.path()),
            Some(nested.join("acme.sh"))
        );
        assert_eq!(find_acme_sh_script(&nested.join("deploy")), None);
    }

    #[test]
    fn cloudflare_preflight_classifies_zone_probe_results() {
        let cases = [
            (
                200,
                r#"{"success":true,"errors":[],"result":{"id":"z"}}"#,
                None,
            ),
            (
                403,
                r#"{"success":false,"errors":[{"code":9109,"message":"Invalid access token"}]}"#,
                Some(AcmeFailureKind::Authentication),
            ),
            (
                200,
                r#"{"success":false,"errors":[{"code":1000,"message":"Invalid API Token"}]}"#,
                Some(AcmeFailureKind::Authentication),
            ),
            // 2027-01-02 服务器实测：token 有效但 zone 不在其 scope 内时 CF 返回 400 + 1001。
            (
                400,
                r#"{"success":false,"errors":[{"code":1001,"message":"Invalid zone identifier"}]}"#,
                Some(AcmeFailureKind::Scope),
            ),
            (
                200,
                r#"{"success":false,"errors":[{"code":7003,"message":"No route for the URI"}]}"#,
                Some(AcmeFailureKind::Scope),
            ),
            (
                429,
                r#"{"success":false,"errors":[]}"#,
                Some(AcmeFailureKind::Network),
            ),
            (502, "bad gateway", Some(AcmeFailureKind::Network)),
        ];
        for (status, body, expected) in cases {
            assert_eq!(cloudflare_preflight_kind(status, body), expected);
        }
    }

    #[tokio::test]
    async fn cloudflare_zone_probe_sends_bearer_token_to_zone_endpoint() {
        crate::bootstrap::install_crypto_provider();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let request = String::from_utf8_lossy(&buf[..n]).to_string();
            let body = r#"{"success":true,"errors":[],"result":{"id":"zone-id"}}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.shutdown().await.ok();
            request
        });
        let base = format!("http://{addr}/client/v4");
        let kind = cloudflare_zone_probe(&base, "test-token", "zone-id").await;
        let request = server.await.unwrap();
        assert_eq!(kind, None);
        assert!(
            request.starts_with("GET /client/v4/zones/zone-id HTTP/1.1"),
            "{request}"
        );
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer test-token"),
            "{request}"
        );
    }

    #[test]
    fn stored_cloudflare_credentials_reads_domain_config() {
        let dir = tempfile::tempdir().unwrap();
        let domain_dir = dir.path().join("example.com_ecc");
        std::fs::create_dir_all(&domain_dir).unwrap();
        std::fs::write(
            domain_dir.join("example.com.conf"),
            "Le_Domain='example.com'\nCF_Token='tok'\nCF_Zone_ID='zone'\n",
        )
        .unwrap();
        assert_eq!(
            stored_cloudflare_credentials_at("example.com", dir.path()),
            Some(("tok".to_string(), "zone".to_string()))
        );
        assert_eq!(
            stored_cloudflare_credentials_at("other.com", dir.path()),
            None
        );
    }

    #[test]
    fn staging_issue_args_target_staging_and_isolate_config_home() {
        let args = staging_issue_args_at(
            "example.com",
            Path::new(acme::HOME),
            Path::new(acme::STAGING_CONFIG_HOME),
        )
        .unwrap();
        for expected in [
            "--issue",
            "--server",
            STAGING_SERVER,
            "--dns",
            "dns_cf",
            "--force",
            "--home",
            acme::HOME,
            "--config-home",
            acme::STAGING_CONFIG_HOME,
            "example.com",
        ] {
            assert!(
                args.iter().any(|arg| arg == expected),
                "missing {expected}: {args:?}"
            );
        }
        assert!(!args.iter().any(|arg| arg == "--install-cert"));
        assert_ne!(acme::HOME, acme::STAGING_CONFIG_HOME);
    }
}
