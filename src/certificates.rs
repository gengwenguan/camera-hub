use crate::atomic_file;
use crate::certificate_edge::{self, CertificateLinks, EdgeCertificateConfig};
use crate::config::Config;
use crate::ddns_control::DdnsControl;
use crate::device_services::{self, DeviceServices, Service};
use anyhow::{Context, Result, bail};
use axum::http::{Request, Response};
use axum_server::tls_rustls::RustlsConfig;
use bytes::Bytes;
use camera_hub::ddns::{DnspodClient, epoch_seconds};
use http_body_util::{BodyExt, Full};
use instant_acme::{
    Account, AuthorizationStatus, BodyWrapper, BytesResponse, ChallengeType, HttpClient,
    Identifier, NewAccount, NewOrder, OrderStatus, RetryPolicy,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Notify, RwLock};
use tracing::{info, warn};
use x509_parser::extensions::GeneralName;

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct CertificateConfig {
    pub enabled: bool,
    pub email: String,
    pub local_domain: String,
    pub edge: Option<EdgeCertificateConfig>,
    pub directory: String,
    pub dnspod_endpoint: String,
    pub interval_seconds: u64,
    pub retry_seconds: u64,
    pub dns_wait_seconds: u64,
}

impl Default for CertificateConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            email: String::new(),
            local_domain: String::new(),
            edge: None,
            directory: "https://acme-v02.api.letsencrypt.org/directory".to_owned(),
            dnspod_endpoint: "https://dnspod.tencentcloudapi.com".to_owned(),
            interval_seconds: 43_200,
            retry_seconds: 300,
            dns_wait_seconds: 60,
        }
    }
}

impl CertificateConfig {
    pub(super) fn validate(&self) -> Result<()> {
        for domain in std::iter::once(self.local_domain.as_str())
            .chain(self.edge.iter().map(|edge| edge.domain.as_str()))
            .filter(|domain| !domain.is_empty())
        {
            if domain.len() > 253
                || domain.split('.').any(|label| {
                    label.is_empty()
                        || label.starts_with('-')
                        || label.ends_with('-')
                        || !label
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                })
            {
                bail!("无效的证书域名");
            }
        }
        if self.enabled && self.local_domain.is_empty() && self.edge.is_none() {
            bail!("至少配置一个证书域名");
        }
        if let Some(edge) = &self.edge {
            certificate_edge::validate(edge)?;
            if edge.domain.is_empty() || edge.domain == self.local_domain {
                bail!("V831 证书需要独立域名");
            }
        }
        for endpoint in [&self.directory, &self.dnspod_endpoint] {
            let url = reqwest::Url::parse(endpoint)?;
            if !matches!(url.scheme(), "http" | "https") {
                bail!("证书服务端点必须是 HTTP(S)");
            }
        }
        if !(10..=86_400).contains(&self.interval_seconds)
            || !(10..=3600).contains(&self.retry_seconds)
            || self.dns_wait_seconds > 300
        {
            bail!("证书检查、重试或 DNS 等待间隔超出范围");
        }
        Ok(())
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
struct CertificateStatus {
    domain: String,
    not_after_epoch: u64,
    renew_at_epoch: u64,
    last_success_epoch: u64,
    last_error: Option<String>,
    renewed: bool,
    reloaded: bool,
    retry_at_epoch: u64,
    consecutive_failures: u32,
    error_kind: Option<String>,
}

#[derive(Clone, Debug)]
pub struct CertAlertCandidate {
    pub domain: String,
    pub not_after_epoch: u64,
    pub consecutive_failures: u32,
    pub last_error: Option<String>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
struct Status {
    checking: bool,
    last_check_epoch: u64,
    next_attempt_epoch: u64,
    last_error: Option<String>,
    certificates: Vec<CertificateStatus>,
}

#[derive(Deserialize, Serialize)]
struct Bundle {
    chain: String,
    key: String,
}

#[derive(Deserialize, Serialize)]
struct ChallengeRecord {
    zone: String,
    id: u64,
}

pub struct CertificateService {
    pub links: CertificateLinks,
    pub devices: DeviceServices,
    ddns: Arc<DdnsControl>,
    hub: Config,
    directory: PathBuf,
    config: Mutex<CertificateConfig>,
    status: Mutex<Status>,
    tls: RwLock<Option<(RustlsConfig, u64)>>,
    wake: Notify,
    force: AtomicBool,
}

#[derive(Clone)]
pub struct ValidCertificateAcceptor(pub Arc<CertificateService>);

impl<S: Send + 'static> axum_server::accept::Accept<tokio::net::TcpStream, S>
    for ValidCertificateAcceptor
{
    type Stream = tokio::net::TcpStream;
    type Service = S;
    type Future = Pin<Box<dyn Future<Output = std::io::Result<(Self::Stream, S)>> + Send>>;

    fn accept(&self, stream: Self::Stream, service: S) -> Self::Future {
        let certificates = self.0.clone();
        Box::pin(async move {
            if certificates.tls_config().await.is_none() {
                return Err(std::io::Error::other(
                    "TLS certificate unavailable or expired",
                ));
            }
            Ok((stream, service))
        })
    }
}

impl CertificateService {
    pub async fn load(hub: &Config, ddns: Arc<DdnsControl>) -> Result<Arc<Self>> {
        let directory = hub.certificates_config_file.with_extension("state");
        let loaded =
            read_json::<CertificateConfig>(&hub.certificates_config_file).and_then(|config| {
                let config = config.unwrap_or_default();
                config.validate()?;
                Ok(config)
            });
        let config = loaded.unwrap_or_else(|error| {
            warn!(%error, "证书配置无效，暂时关闭自动续期");
            CertificateConfig::default()
        });
        let mut status: Status = read_json(&directory.join("status.json"))
            .unwrap_or_else(|error| {
                warn!(%error, "读取证书状态失败");
                None
            })
            .unwrap_or_default();
        status.checking = false;
        let service = Arc::new(Self {
            links: CertificateLinks::default(),
            devices: DeviceServices::load(directory.join("device-services.json"))?,
            ddns,
            hub: hub.clone(),
            directory,
            config: Mutex::new(config.clone()),
            status: Mutex::new(status),
            tls: RwLock::new(None),
            wake: Notify::new(),
            force: AtomicBool::new(false),
        });
        // The bundle is authoritative if a previous process stopped between the two PEM renames.
        if !config.local_domain.is_empty() {
            match service.cached(&config.local_domain) {
                Ok(Some(bundle)) => {
                    if let Err(error) = service.deploy_local(&config.local_domain, &bundle).await {
                        warn!(%error, "恢复本机证书缓存失败");
                    }
                }
                Ok(None) => {}
                Err(error) => warn!(%error, "读取本机证书缓存失败"),
            }
        }
        if service.tls.read().await.is_none() && hub.tls_cert.is_file() && hub.tls_key.is_file() {
            let chain = fs::read_to_string(&hub.tls_cert)?;
            let expiry = leaf_expiry(&chain)?;
            if expiry > epoch_seconds() {
                *service.tls.write().await = Some((
                    RustlsConfig::from_pem_file(&hub.tls_cert, &hub.tls_key).await?,
                    expiry,
                ));
            }
        }
        Ok(service)
    }

    pub async fn tls_config(&self) -> Option<RustlsConfig> {
        self.tls
            .read()
            .await
            .as_ref()
            .filter(|(_, expiry)| *expiry > epoch_seconds())
            .map(|(config, _)| config.clone())
    }

    #[cfg(feature = "remote-control")]
    pub(crate) fn resolve_tls_key(
        &self,
        hello: rustls::server::ClientHello<'_>,
    ) -> Option<Arc<rustls::sign::CertifiedKey>> {
        let tls = self.tls.try_read().ok()?;
        let (config, expiry) = tls.as_ref()?;
        if *expiry <= epoch_seconds() {
            return None;
        }
        config.get_inner().cert_resolver.resolve(hello)
    }

    pub fn overview(&self) -> Value {
        json!({
            "config": self.config.lock().unwrap().clone(),
            "status": self.status.lock().unwrap().clone(),
        })
    }

    pub fn alert_candidates(&self) -> Vec<CertAlertCandidate> {
        self.status
            .lock()
            .unwrap()
            .certificates
            .iter()
            .map(|cert| CertAlertCandidate {
                domain: cert.domain.clone(),
                not_after_epoch: cert.not_after_epoch,
                consecutive_failures: cert.consecutive_failures,
                last_error: cert.last_error.clone(),
            })
            .collect()
    }

    pub fn update(&self, config: CertificateConfig) -> Result<()> {
        config.validate()?;
        let mut current = self.config.lock().unwrap();
        atomic_file::write_json(&self.hub.certificates_config_file, &config)?;
        *current = config;
        self.devices.reset_retries()?;
        self.configuration_changed();
        Ok(())
    }

    pub fn configuration_changed(&self) {
        for status in &mut self.status.lock().unwrap().certificates {
            status.retry_at_epoch = 0;
            status.consecutive_failures = 0;
        }
        self.wake.notify_one();
    }

    pub fn request_check(&self, force: bool) {
        if force {
            self.force.store(true, Ordering::Relaxed);
        }
        self.wake.notify_one();
    }

    pub fn spawn(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        tokio::spawn(async move {
            loop {
                let config = service.config.lock().unwrap().clone();
                let force = service.force.swap(false, Ordering::Relaxed);
                let failed = if config.enabled {
                    let own_failed = service.check(&config, force).await;
                    let external_failed = service.check_devices(&config).await;
                    own_failed || external_failed
                } else {
                    let mut status = service.status.lock().unwrap();
                    status.next_attempt_epoch = 0;
                    false
                };
                let now = epoch_seconds();
                let retry = service
                    .status
                    .lock()
                    .unwrap()
                    .certificates
                    .iter()
                    .filter(|status| status.retry_at_epoch > now)
                    .map(|status| status.retry_at_epoch)
                    .min()
                    .into_iter()
                    .chain(service.devices.next_retry())
                    .min();
                let delay = retry
                    .map(|at| at.saturating_sub(now).min(config.interval_seconds))
                    .unwrap_or(if failed {
                        config.retry_seconds
                    } else {
                        config.interval_seconds
                    })
                    .max(1);
                tokio::select! {
                    _ = service.wake.notified() => {},
                    _ = tokio::time::sleep(Duration::from_secs(delay)) => {},
                }
            }
        })
    }

    pub fn local_domain(&self) -> String {
        self.config.lock().unwrap().local_domain.clone()
    }

    pub fn device_issuance_enabled(&self) -> bool {
        self.config.lock().unwrap().enabled
    }

    pub fn hub_url(&self) -> Option<String> {
        let domain = self.local_domain();
        (!domain.is_empty()).then(|| format!("https://{domain}:{}", self.hub.tls_bind.port()))
    }

    async fn check_devices(&self, config: &CertificateConfig) -> bool {
        let mut failed = false;
        if let Err(error) = self.devices.reconcile_dns(&self.ddns) {
            warn!(%error, "恢复设备 DNS 引用失败");
            failed = true;
        }
        let dns_config = self.ddns.config();
        let dns = match DnspodClient::new(&dns_config, &config.dnspod_endpoint) {
            Ok(dns) => dns,
            Err(error) => {
                warn!(%error, "设备签发 DNS 客户端不可用");
                return true;
            }
        };
        // Recover TXT records even for jobs removed while an issuance was in flight.
        if let Ok(entries) = fs::read_dir(&self.directory) {
            for entry in entries.flatten() {
                if entry
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".external-challenge.json")
                    && let Err(error) = cleanup(&dns, &entry.path()).await
                {
                    warn!(%error, "清理设备 DNS 验证记录失败");
                    failed = true;
                }
            }
        }
        for mut job in self.devices.due() {
            let result = tokio::time::timeout(
                Duration::from_secs(600),
                self.issue_device(config, &dns_config.domain, &dns, &mut job),
            )
            .await;
            match result {
                Ok(Ok(())) => {
                    job.last_error = None;
                    job.retry_at_epoch = 0;
                    job.consecutive_failures = 0;
                    job.error_kind = None;
                }
                error => {
                    failed = true;
                    let error = match error {
                        Ok(Err(error)) => error,
                        Err(_) => anyhow::anyhow!("设备证书签发超时"),
                        _ => unreachable!(),
                    };
                    job.consecutive_failures = job.consecutive_failures.saturating_add(1);
                    let (kind, delay) =
                        failure_retry(&error, job.consecutive_failures, config.retry_seconds);
                    job.last_error = Some(format!("{error:#}"));
                    job.error_kind = Some(kind.into());
                    job.retry_at_epoch = epoch_seconds().saturating_add(delay);
                }
            }
            if let Err(error) = self.devices.update_job(&job) {
                warn!(%error, "保存设备签发结果失败");
                failed = true;
            }
        }
        failed
    }

    async fn issue_device(
        &self,
        config: &CertificateConfig,
        zone: &str,
        dns: &DnspodClient,
        job: &mut Service,
    ) -> Result<()> {
        use sha2::{Digest, Sha256};
        let journal = self.directory.join(format!(
            "{}.external-challenge.json",
            hex::encode(Sha256::digest(format!(
                "{}:{}",
                job.device_id, job.service_id
            )))
        ));
        cleanup(dns, &journal).await?;
        let result = async {
            let (csr, _) = device_services::validate_csr(&job.csr_pem, &job.domain)?;
            let account = self.account(config).await?;
            if job.order_directory.as_deref() != Some(&config.directory) {
                job.order_url = None;
            }
            let mut order = if let Some(url) = &job.order_url {
                // A network failure must retain the order; never create another on an ambiguous result.
                let mut order = account.order(url.clone()).await?;
                if order.state().status == OrderStatus::Invalid {
                    job.order_url = None;
                    self.devices.update_job(job)?;
                    bail!("ACME 订单已失效，将退避重试");
                }
                order
            } else {
                let identifiers = [Identifier::Dns(job.domain.clone())];
                let order = account.new_order(&NewOrder::new(&identifiers)).await?;
                job.order_url = Some(order.url().to_owned());
                job.order_directory = Some(config.directory.clone());
                if !self.devices.update_job(job)? {
                    bail!("registration_changed");
                }
                order
            };
            let retry = RetryPolicy::new().timeout(Duration::from_secs(180));
            if order.state().status == OrderStatus::Pending {
                self.authorize(config, &job.domain, zone, dns, &journal, &mut order)
                    .await?;
                if order.poll_ready(&retry).await? != OrderStatus::Ready {
                    bail!("ACME 订单未进入 ready 状态");
                }
            }
            if order.state().status == OrderStatus::Ready {
                order.finalize_csr(&csr).await?;
            }
            let chain = order.poll_certificate(&retry).await?;
            job.certificate = Some(device_services::validate_chain(
                &chain,
                &job.domain,
                &job.spki_sha256,
            )?);
            job.order_url = None;
            job.order_directory = None;
            self.devices.update_job(job)?;
            Ok(())
        }
        .await;
        let cleaned = cleanup(dns, &journal).await;
        result?;
        cleaned
    }

    async fn check(&self, config: &CertificateConfig, force: bool) -> bool {
        {
            let mut status = self.status.lock().unwrap();
            status.checking = true;
            status.last_check_epoch = epoch_seconds();
            status.last_error = None;
        }
        let mut failed = false;
        let mut statuses = Vec::new();
        for (domain, edge) in std::iter::once((config.local_domain.as_str(), None))
            .chain(
                config
                    .edge
                    .iter()
                    .map(|edge| (edge.domain.as_str(), Some(edge))),
            )
            .filter(|(domain, _)| !domain.is_empty())
        {
            if edge.is_some() && self.devices.owns(domain) {
                continue;
            }
            let previous = self
                .status
                .lock()
                .unwrap()
                .certificates
                .iter()
                .find(|status| status.domain == domain)
                .cloned()
                .unwrap_or_default();
            let mut status = CertificateStatus {
                domain: domain.to_owned(),
                renewed: false,
                reloaded: false,
                ..previous
            };
            if !force && status.retry_at_epoch > epoch_seconds() {
                statuses.push(status);
                continue;
            }
            let result = tokio::time::timeout(
                Duration::from_secs(600),
                self.check_target(config, domain, edge, force, &mut status),
            )
            .await;
            match result {
                Ok(Ok(())) => {
                    status.last_error = None;
                    status.last_success_epoch = epoch_seconds();
                    status.retry_at_epoch = 0;
                    status.consecutive_failures = 0;
                    status.error_kind = None;
                }
                error => {
                    failed = true;
                    let error = match error {
                        Ok(Err(error)) => error,
                        Err(_) => anyhow::anyhow!("证书续期操作超时"),
                        Ok(Ok(())) => unreachable!(),
                    };
                    status.consecutive_failures = status.consecutive_failures.saturating_add(1);
                    let (kind, delay) =
                        failure_retry(&error, status.consecutive_failures, config.retry_seconds);
                    status.retry_at_epoch = epoch_seconds().saturating_add(delay);
                    status.error_kind = Some(kind.into());
                    let message = format!("{error:#}");
                    warn!(%domain, error = %message, "证书检查失败，将自动重试");
                    status.last_error = Some(message);
                }
            }
            statuses.push(status);
        }
        let mut status = self.status.lock().unwrap();
        status.checking = false;
        status.certificates = statuses;
        status.next_attempt_epoch = status
            .certificates
            .iter()
            .filter(|cert| cert.retry_at_epoch > epoch_seconds())
            .map(|cert| cert.retry_at_epoch)
            .min()
            .unwrap_or(epoch_seconds() + config.interval_seconds);
        if let Err(error) = atomic_file::write_json(&self.directory.join("status.json"), &*status) {
            warn!(%error, "保存证书状态失败");
        }
        failed
    }

    fn cached(&self, domain: &str) -> Result<Option<Bundle>> {
        read_json(&self.directory.join(format!("{domain}.json")))
    }

    async fn check_target(
        &self,
        config: &CertificateConfig,
        domain: &str,
        edge: Option<&EdgeCertificateConfig>,
        force: bool,
        status: &mut CertificateStatus,
    ) -> Result<()> {
        let mut bundle = self.cached(domain)?;
        if bundle.is_none()
            && edge.is_none()
            && self.hub.tls_cert.is_file()
            && self.hub.tls_key.is_file()
        {
            bundle = Some(Bundle {
                chain: fs::read_to_string(&self.hub.tls_cert)?,
                key: fs::read_to_string(&self.hub.tls_key)?,
            });
        }
        if let Some(current) = &bundle {
            (status.not_after_epoch, status.renew_at_epoch) =
                certificate_dates(domain, &current.chain)?;
        }
        let dns = self.ddns.config();
        let client = DnspodClient::new(&dns, &config.dnspod_endpoint)?;
        let journal = self.directory.join(format!("{domain}.challenge.json"));
        // Do this even when the certificate isn't due: recover records left by cancellation/crash.
        cleanup(&client, &journal).await?;
        if force || bundle.is_none() || epoch_seconds() >= status.renew_at_epoch {
            if dns.secret_id.is_empty() || dns.secret_key.is_empty() {
                bail!("请先配置 DNSPod SecretId 和 SecretKey");
            }
            let issued = self
                .issue(
                    config,
                    domain,
                    edge.is_some(),
                    &dns.domain,
                    &client,
                    &journal,
                )
                .await?;
            (status.not_after_epoch, status.renew_at_epoch) =
                certificate_dates(domain, &issued.chain)?;
            RustlsConfig::from_pem(
                issued.chain.as_bytes().to_vec(),
                issued.key.as_bytes().to_vec(),
            )
            .await
            .context("验证新证书与私钥")?;
            atomic_file::write_json(&self.directory.join(format!("{domain}.json")), &issued)?;
            status.renewed = true;
            bundle = Some(issued);
        }
        let bundle = bundle.context("没有可部署的证书")?;
        status.reloaded = if let Some(edge) = edge {
            self.links
                .synchronize(edge, &bundle.chain, &bundle.key)
                .await?
        } else {
            self.deploy_local(domain, &bundle).await?
        };
        info!(%domain, expires = status.not_after_epoch, renewed = status.renewed,
            reloaded = status.reloaded, "证书检查完成");
        Ok(())
    }

    async fn deploy_local(&self, domain: &str, bundle: &Bundle) -> Result<bool> {
        let (expiry, _) = certificate_dates(domain, &bundle.chain)?;
        if expiry <= epoch_seconds() {
            bail!("本机证书已过期");
        }
        let candidate = RustlsConfig::from_pem(
            bundle.chain.as_bytes().to_vec(),
            bundle.key.as_bytes().to_vec(),
        )
        .await
        .context("验证本机 TLS 证书与私钥")?;
        let changed = fs::read(&self.hub.tls_cert).ok().as_deref() != Some(bundle.chain.as_bytes())
            || fs::read(&self.hub.tls_key).ok().as_deref() != Some(bundle.key.as_bytes());
        if changed {
            write_pem(&self.hub.tls_key, &bundle.key)?;
            write_pem(&self.hub.tls_cert, &bundle.chain)?;
        }
        let mut tls = self.tls.write().await;
        if let Some((tls, _)) = tls.as_ref() {
            if changed {
                tls.reload_from_config(candidate.get_inner());
            }
        } else {
            *tls = Some((candidate, expiry));
        }
        if let Some((_, installed_expiry)) = tls.as_mut() {
            *installed_expiry = expiry;
        }
        Ok(changed)
    }

    async fn account(&self, config: &CertificateConfig) -> Result<Account> {
        use sha2::{Digest, Sha256};
        let path = self.directory.join(format!(
            "account-{}.json",
            hex::encode(Sha256::digest(config.directory.as_bytes()))
        ));
        let http = AcmeHttp(
            camera_hub::http_client::builder()?
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
        );
        let builder = Account::builder_with_http(Box::new(http));
        if let Some(credentials) = read_json(&path)? {
            return Ok(builder.from_credentials(credentials).await?);
        }
        let contact = (!config.email.is_empty()).then(|| format!("mailto:{}", config.email));
        let contacts = contact.iter().map(String::as_str).collect::<Vec<_>>();
        let (account, credentials) = builder
            .create(
                &NewAccount {
                    contact: &contacts,
                    terms_of_service_agreed: true,
                    only_return_existing: false,
                },
                config.directory.clone(),
                None,
            )
            .await?;
        atomic_file::write_json(&path, &credentials)?;
        Ok(account)
    }

    async fn issue(
        &self,
        config: &CertificateConfig,
        domain: &str,
        shortlived: bool,
        zone: &str,
        dns: &DnspodClient,
        journal: &Path,
    ) -> Result<Bundle> {
        let result = async {
            let account = self.account(config).await?;
            let identifiers = [Identifier::Dns(domain.to_owned())];
            let mut request = NewOrder::new(&identifiers);
            if shortlived {
                request = request.profile("shortlived");
            }
            let mut order = account.new_order(&request).await?;
            self.authorize(config, domain, zone, dns, journal, &mut order)
                .await?;
            let retry = RetryPolicy::new().timeout(Duration::from_secs(180));
            if order.poll_ready(&retry).await? != OrderStatus::Ready {
                bail!("ACME 订单未进入 ready 状态");
            }
            let key = order.finalize().await?;
            let chain = order.poll_certificate(&retry).await?;
            certificate_dates(domain, &chain)?;
            RustlsConfig::from_pem(chain.as_bytes().to_vec(), key.as_bytes().to_vec())
                .await
                .context("验证 ACME 签发证书与私钥")?;
            Ok(Bundle { chain, key })
        }
        .await;
        let cleaned = cleanup(dns, journal).await;
        match (result, cleaned) {
            (Ok(bundle), Err(error)) => {
                // Retain issuance despite a cleanup failure; next check retries only cleanup.
                atomic_file::write_json(&self.directory.join(format!("{domain}.json")), &bundle)?;
                Err(error)
            }
            (Ok(bundle), Ok(())) => Ok(bundle),
            (Err(error), _) => Err(error),
        }
    }

    async fn authorize(
        &self,
        config: &CertificateConfig,
        domain: &str,
        zone: &str,
        dns: &DnspodClient,
        journal: &Path,
        order: &mut instant_acme::Order,
    ) -> Result<()> {
        let name = if domain == zone {
            "_acme-challenge".to_owned()
        } else {
            format!(
                "_acme-challenge.{}",
                domain
                    .strip_suffix(&format!(".{zone}"))
                    .context("证书域名不属于配置的 DNSPod 主域名")?
            )
        };
        let mut authorizations = order.authorizations();
        while let Some(authorization) = authorizations.next().await {
            let mut authorization = authorization?;
            if authorization.status == AuthorizationStatus::Valid {
                continue;
            }
            if authorization.status != AuthorizationStatus::Pending {
                bail!("ACME 授权状态异常: {:?}", authorization.status);
            }
            let mut challenge = authorization
                .challenge(ChallengeType::Dns01)
                .context("ACME 未提供 DNS-01 验证")?;
            let response = dns.call("CreateRecord", json!({
                "Domain": zone, "SubDomain": name, "RecordType": "TXT",
                "RecordLine": "默认", "Value": challenge.key_authorization().dns_value(), "TTL": 600,
            })).await?;
            let id = response
                .get("RecordId")
                .and_then(Value::as_u64)
                .context("DNSPod 创建 TXT 未返回 RecordId")?;
            if let Err(error) = atomic_file::write_json(
                journal,
                &ChallengeRecord {
                    zone: zone.to_owned(),
                    id,
                },
            ) {
                let _ = dns
                    .call("DeleteRecord", json!({"Domain": zone, "RecordId": id}))
                    .await;
                return Err(error);
            }
            tokio::time::sleep(Duration::from_secs(config.dns_wait_seconds)).await;
            challenge.set_ready().await?;
        }
        Ok(())
    }
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(data) => Ok(Some(
            serde_json::from_slice(&data).with_context(|| format!("读取 {}", path.display()))?,
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

async fn cleanup(dns: &DnspodClient, journal: &Path) -> Result<()> {
    let Some(record): Option<ChallengeRecord> = read_json(journal)? else {
        return Ok(());
    };
    let result = dns
        .call(
            "DeleteRecord",
            json!({"Domain": record.zone, "RecordId": record.id}),
        )
        .await;
    if let Err(error) = result {
        if !error.to_string().contains("InvalidParameter.RecordId") {
            return Err(error.context("清理 ACME 临时 TXT"));
        }
    }
    fs::remove_file(journal)?;
    Ok(())
}

fn certificate_dates(domain: &str, chain: &str) -> Result<(u64, u64)> {
    let (_, pem) = x509_parser::pem::parse_x509_pem(chain.as_bytes())
        .map_err(|_| anyhow::anyhow!("解析证书 PEM 失败"))?;
    let certificate = pem.parse_x509().context("解析 X509 证书")?;
    let san = certificate
        .subject_alternative_name()?
        .context("证书缺少 SAN")?;
    if !san.value.general_names.iter().any(
        |name| matches!(name, GeneralName::DNSName(value) if value.eq_ignore_ascii_case(domain)),
    ) {
        bail!("证书 SAN 不匹配域名 {domain}");
    }
    let start = certificate.validity().not_before.timestamp().max(0) as u64;
    let end = certificate.validity().not_after.timestamp().max(0) as u64;
    // Expired certificates still need to be parsed so the scheduler can replace them.
    if end <= start || start > epoch_seconds() + 300 {
        bail!("证书有效期异常");
    }
    let threshold = ((end - start) / 3).min(30 * 86_400);
    Ok((end, end.saturating_sub(threshold)))
}

fn write_pem(path: &Path, value: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("pem.new");
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary)?;
    file.write_all(value.as_bytes())?;
    file.sync_all()?;
    fs::rename(temporary, path)?;
    Ok(())
}

struct AcmeHttp(reqwest::Client);

#[derive(Debug)]
struct AcmeWait {
    status: u16,
    delay: u64,
    detail: String,
}
impl std::fmt::Display for AcmeWait {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ACME HTTP {}: {}", self.status, self.detail)
    }
}
impl std::error::Error for AcmeWait {}

fn retry_after(value: &str, now: u64) -> Option<u64> {
    value.parse::<u64>().ok().or_else(|| {
        chrono::DateTime::parse_from_rfc2822(value)
            .ok()
            .map(|date| (date.timestamp().max(0) as u64).saturating_sub(now))
    })
}

fn failure_retry(error: &anyhow::Error, count: u32, initial: u64) -> (&'static str, u64) {
    let acme = error.downcast_ref::<instant_acme::Error>();
    let hint = match acme {
        Some(instant_acme::Error::Other(error)) => error.downcast_ref::<AcmeWait>(),
        _ => None,
    };
    let message = format!("{error:#}");
    let kind = if hint.is_some_and(|hint| hint.status == 429)
        || matches!(acme, Some(instant_acme::Error::Api(problem)) if problem.r#type.as_deref().is_some_and(|value| value.ends_with(":rateLimited")))
    {
        "rate_limited"
    } else if message.contains("AuthFailure")
        || message.contains("UnauthorizedOperation")
        || message.contains("SecretId")
        || message.contains("SecretKey")
        || matches!(acme, Some(instant_acme::Error::Api(problem)) if problem.status == Some(401) || problem.status == Some(403))
    {
        "configuration"
    } else {
        "temporary"
    };
    let base = if kind == "configuration" {
        initial.max(3600)
    } else {
        initial
    };
    let delay = base
        .saturating_mul(1u64 << count.saturating_sub(1).min(16))
        .min(86_400);
    // Positive jitter never shortens a CA-mandated wait.
    let jitter = rand::random::<u64>() % (delay / 5 + 1);
    (
        kind,
        delay
            .saturating_add(jitter)
            .min(86_400)
            .max(hint.map_or(0, |hint| hint.delay)),
    )
}

fn leaf_expiry(chain: &str) -> Result<u64> {
    let (_, pem) = x509_parser::pem::parse_x509_pem(chain.as_bytes())
        .map_err(|_| anyhow::anyhow!("解析证书 PEM 失败"))?;
    let leaf = pem.parse_x509()?;
    if leaf.validity().not_before.timestamp() > epoch_seconds() as i64 {
        bail!("证书尚未生效");
    }
    Ok(leaf.validity().not_after.timestamp().max(0) as u64)
}

impl HttpClient for AcmeHttp {
    fn request(
        &self,
        request: Request<BodyWrapper<Bytes>>,
    ) -> Pin<Box<dyn Future<Output = Result<BytesResponse, instant_acme::Error>> + Send>> {
        let client = self.0.clone();
        Box::pin(async move {
            let result = async {
                let (parts, body) = request.into_parts();
                let body = body.collect().await?.to_bytes();
                let response = client
                    .request(parts.method, parts.uri.to_string())
                    .headers(parts.headers)
                    .body(body)
                    .send()
                    .await?;
                if matches!(response.status().as_u16(), 429 | 503) {
                    let status = response.status().as_u16();
                    let delay = response
                        .headers()
                        .get("retry-after")
                        .and_then(|value| value.to_str().ok())
                        .and_then(|value| retry_after(value, epoch_seconds()))
                        .unwrap_or(0);
                    let detail = response
                        .json::<Value>()
                        .await
                        .ok()
                        .and_then(|body| body["detail"].as_str().map(str::to_owned))
                        .unwrap_or_default();
                    return Err(AcmeWait {
                        status,
                        delay,
                        detail,
                    }
                    .into());
                }
                let mut builder = Response::builder().status(response.status());
                *builder.headers_mut().unwrap() = response.headers().clone();
                Ok::<_, anyhow::Error>(builder.body(Full::new(response.bytes().await?))?.into())
            }
            .await;
            result.map_err(|error| instant_acme::Error::Other(error.into()))
        })
    }
}

#[cfg(test)]
#[path = "certificates_tests.rs"]
mod tests;
