//! External CSR registry. No device private key is accepted or retained here.
use crate::{atomic_file, auth::constant_time_eq, ddns_control::DdnsControl};
use anyhow::{Context, Result, bail};
use camera_hub::ddns::{DdnsRecordConfig, epoch_seconds};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, net::Ipv6Addr, path::PathBuf, sync::Mutex};
use x509_parser::{
    certification_request::X509CertificationRequest,
    extensions::{GeneralName, ParsedExtension},
    prelude::FromDer,
};

#[derive(Clone, Deserialize, Serialize)]
pub struct Installation {
    pub attempted_version: String,
    pub ok: bool,
    pub error_code: Option<String>,
}

#[derive(Deserialize)]
pub struct SyncRequest {
    pub protocol_version: u32,
    pub device_id: String,
    pub service_id: String,
    pub domain: String,
    pub ipv6_iid: String,
    pub csr_pem: String,
    pub registration_revision: Option<u64>,
    pub installed_version: Option<String>,
    pub last_installation: Option<Installation>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Certificate {
    pub chain_pem: String,
    pub version: String,
    pub not_after_epoch: u64,
    pub renew_at_epoch: u64,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Service {
    pub device_id: String,
    pub service_id: String,
    pub domain: String,
    pub ipv6_iid: String,
    pub csr_pem: String,
    pub spki_sha256: String,
    pub registration_revision: u64,
    pub disabled: bool,
    pub certificate: Option<Certificate>,
    pub installed_version: Option<String>,
    pub last_installation: Option<Installation>,
    pub last_seen_epoch: u64,
    pub order_url: Option<String>,
    pub order_directory: Option<String>,
    pub retry_at_epoch: u64,
    pub last_error: Option<String>,
    #[serde(default)]
    pub consecutive_failures: u32,
    #[serde(default)]
    pub error_kind: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Registry {
    token: String,
    hub_device_id: String,
    services: Vec<Service>,
}

pub struct DeviceServices {
    path: PathBuf,
    state: Mutex<Registry>,
}

impl DeviceServices {
    pub fn load(path: PathBuf) -> Result<Self> {
        let state = match fs::read(&path) {
            Ok(data) => serde_json::from_slice(&data).context("读取设备证书登记")?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Registry {
                token: random_id()?,
                hub_device_id: format!("hub-{}", random_id()?),
                services: Vec::new(),
            },
            Err(error) => return Err(error.into()),
        };
        atomic_file::write_json(&path, &state)?;
        Ok(Self {
            path,
            state: Mutex::new(state),
        })
    }

    pub fn authorized(&self, token: &str) -> bool {
        let state = self.state.lock().unwrap();
        constant_time_eq(
            &Sha256::digest(token.as_bytes()),
            &Sha256::digest(state.token.as_bytes()),
        )
    }

    pub fn reset_token(&self) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        let mut next = state.clone();
        next.token = random_id()?;
        atomic_file::write_json(&self.path, &next)?;
        *state = next;
        Ok(())
    }

    pub fn info(&self, dns: &DdnsControl) -> Value {
        let config = dns.config();
        let preview = network_preview(&config);
        json!({
            "protocol_version": 1,
            "base_domain": config.domain,
            "hub_device_id": self.state.lock().unwrap().hub_device_id,
            "hub_ipv6": preview.as_ref().map(|preview| &preview.stable_ipv6),
            "ipv6_prefix": preview.as_ref().map(|preview| &preview.prefix),
        })
    }

    pub fn overview(&self, dns: &DdnsControl, url: Option<String>) -> Value {
        let state = self.state.lock().unwrap();
        let services: Vec<Value> = state.services.iter().map(|service| json!({
            "device_id": service.device_id, "service_id": service.service_id,
            "domain": service.domain, "ipv6_iid": service.ipv6_iid,
            "registration_revision": service.registration_revision, "disabled": service.disabled,
            "certificate_version": service.certificate.as_ref().map(|cert| &cert.version),
            "not_after_epoch": service.certificate.as_ref().map(|cert| cert.not_after_epoch),
            "installed_version": service.installed_version, "last_installation": service.last_installation,
            "last_seen_epoch": service.last_seen_epoch, "last_error": service.last_error,
            "renew_at_epoch": service.certificate.as_ref().map(|cert| cert.renew_at_epoch),
            "retry_at_epoch": service.retry_at_epoch, "error_kind": service.error_kind,
        })).collect();
        json!({
            "hub_url": url, "token": state.token, "services": services,
            "base_domain": dns.config().domain,
            "ready": dns.config().enabled && dns.config().readiness_error().is_none(),
            "configuration_error": if !dns.config().enabled { Some("DDNS 未启用".to_owned()) } else { dns.config().readiness_error() },
        })
    }

    pub fn sync(
        &self,
        mut request: SyncRequest,
        dns: &DdnsControl,
        local_domain: &str,
    ) -> Result<(u16, Value)> {
        if request.protocol_version != 1 {
            bail!("unsupported_protocol");
        }
        validate_id(&request.device_id)?;
        validate_id(&request.service_id)?;
        // Match update_ddns/manage lock order so a base-domain change cannot race registration.
        let mut state = self.state.lock().unwrap();
        request.domain = request.domain.to_ascii_lowercase();
        let config = dns.config();
        record_name(&request.domain, &config.domain)?;
        request.ipv6_iid = normalized_iid(&request.ipv6_iid)?;
        let (_, spki) = validate_csr(&request.csr_pem, &request.domain)?;
        if !config.enabled || config.readiness_error().is_some() {
            bail!("hub_not_configured");
        }
        if request.domain == local_domain.to_ascii_lowercase() {
            let hub_iid = network_preview(&config)
                .and_then(|preview| preview.stable_ipv6.parse::<Ipv6Addr>().ok())
                .map(|value| format_iid(u128::from(value) as u64));
            if request.device_id != state.hub_device_id
                || hub_iid.as_ref() != Some(&request.ipv6_iid)
            {
                bail!("domain_conflict");
            }
        }
        let mut next = state.clone();
        let index = next.services.iter().position(|service| {
            service.device_id == request.device_id && service.service_id == request.service_id
        });
        if index.is_none()
            && next.services.iter().any(|service| {
                service.device_id == request.device_id && service.ipv6_iid != request.ipv6_iid
            })
        {
            bail!("domain_conflict");
        }
        if next.services.iter().any(|service| {
            service.domain == request.domain && service.device_id != request.device_id
        }) {
            bail!("domain_conflict");
        }
        let mut service = if let Some(index) = index {
            let current = &next.services[index];
            if current.disabled {
                bail!("service_disabled");
            }
            let changed = current.domain != request.domain
                || current.spki_sha256 != spki
                || current.ipv6_iid != request.ipv6_iid;
            if changed && request.registration_revision != Some(current.registration_revision) {
                return Ok((
                    409,
                    json!({
                        "error":"revision_conflict",
                        "registration_revision":current.registration_revision,
                        "domain":current.domain, "ipv6_iid":current.ipv6_iid,
                    }),
                ));
            }
            let mut service = current.clone();
            if changed {
                service.registration_revision = service
                    .registration_revision
                    .checked_add(1)
                    .context("revision_overflow")?;
                if current.domain != request.domain || current.spki_sha256 != spki {
                    service.certificate = None;
                    service.order_url = None;
                    service.order_directory = None;
                    service.retry_at_epoch = 0;
                    service.consecutive_failures = 0;
                    service.last_error = None;
                    service.error_kind = None;
                }
            }
            service
        } else {
            if request.registration_revision.is_some() {
                bail!("revision_conflict");
            }
            Service {
                device_id: request.device_id,
                service_id: request.service_id,
                domain: String::new(),
                ipv6_iid: String::new(),
                csr_pem: String::new(),
                spki_sha256: String::new(),
                registration_revision: 1,
                disabled: false,
                certificate: None,
                installed_version: None,
                last_installation: None,
                last_seen_epoch: 0,
                order_url: None,
                order_directory: None,
                retry_at_epoch: 0,
                last_error: None,
                consecutive_failures: 0,
                error_kind: None,
            }
        };
        service.domain = request.domain;
        service.ipv6_iid = request.ipv6_iid;
        service.csr_pem = request.csr_pem;
        service.spki_sha256 = spki;
        service.installed_version = request.installed_version;
        service.last_installation = request.last_installation;
        service.last_seen_epoch = epoch_seconds();
        // A physical device has one stable IID. Update all its references in one transaction.
        for other in &mut next.services {
            if other.device_id == service.device_id
                && other.service_id != service.service_id
                && other.ipv6_iid != service.ipv6_iid
            {
                other.ipv6_iid = service.ipv6_iid.clone();
                other.registration_revision = other
                    .registration_revision
                    .checked_add(1)
                    .context("revision_overflow")?;
            }
        }
        match index {
            Some(index) => next.services[index] = service.clone(),
            None => next.services.push(service.clone()),
        }
        // Reject a manual record conflict before persisting any registration or touching DNS.
        let desired = desired_records(&next.services, &config.domain)?;
        for target in &desired {
            if config.records.iter().any(|record| {
                record.name == target.name
                    && !config.managed_records.contains(&record.name)
                    && normalized_iid(&record.iid).ok().as_ref() != Some(&target.iid)
            }) {
                bail!("domain_conflict");
            }
        }
        atomic_file::write_json(&self.path, &next)?;
        *state = next;
        dns.sync_managed(desired)?;
        Ok(sync_response(&service, dns))
    }

    pub fn manage(
        &self,
        device: &str,
        service: &str,
        action: &str,
        dns: &DdnsControl,
    ) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        let mut next = state.clone();
        let index = next
            .services
            .iter()
            .position(|entry| entry.device_id == device && entry.service_id == service)
            .context("service_not_found")?;
        match action {
            "disable" => next.services[index].disabled = true,
            "enable" => {
                next.services[index].disabled = false;
                next.services[index].retry_at_epoch = 0;
                next.services[index].consecutive_failures = 0;
            }
            "delete" => {
                next.services.remove(index);
            }
            _ => bail!("invalid_action"),
        }
        atomic_file::write_json(&self.path, &next)?;
        *state = next;
        dns.sync_managed(desired_records(&state.services, &dns.config().domain)?)
    }

    pub fn reconcile_dns(&self, dns: &DdnsControl) -> Result<()> {
        let state = self.state.lock().unwrap();
        dns.sync_managed(desired_records(&state.services, &dns.config().domain)?)
    }

    pub fn update_ddns(
        &self,
        dns: &DdnsControl,
        update: camera_hub::ddns::DdnsConfigUpdate,
    ) -> Result<camera_hub::ddns::DdnsPublicConfig> {
        let state = self.state.lock().unwrap();
        if !state.services.is_empty()
            && update
                .domain
                .trim()
                .trim_end_matches('.')
                .to_ascii_lowercase()
                != dns.config().domain
        {
            bail!("请先删除设备登记再修改 DDNS 主域");
        }
        let result = dns.update(update)?;
        drop(state);
        self.reset_retries()?;
        Ok(result)
    }

    pub fn reset_retries(&self) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        let mut next = state.clone();
        for service in &mut next.services {
            service.retry_at_epoch = 0;
            service.consecutive_failures = 0;
        }
        atomic_file::write_json(&self.path, &next)?;
        *state = next;
        Ok(())
    }

    pub fn next_retry(&self) -> Option<u64> {
        self.state
            .lock()
            .unwrap()
            .services
            .iter()
            .filter(|service| !service.disabled && service.retry_at_epoch > epoch_seconds())
            .map(|service| service.retry_at_epoch)
            .min()
    }

    pub fn due(&self) -> Vec<Service> {
        self.state
            .lock()
            .unwrap()
            .services
            .iter()
            .filter(|service| {
                !service.disabled
                    && epoch_seconds() >= service.retry_at_epoch
                    && service
                        .certificate
                        .as_ref()
                        .is_none_or(|cert| epoch_seconds() >= cert.renew_at_epoch)
            })
            .cloned()
            .collect()
    }

    /// Ignore results from a removed or changed registration.
    pub fn update_job(&self, job: &Service) -> Result<bool> {
        let mut state = self.state.lock().unwrap();
        let mut next = state.clone();
        let Some(current) = next.services.iter_mut().find(|service| {
            service.device_id == job.device_id
                && service.service_id == job.service_id
                && service.registration_revision == job.registration_revision
                && service.spki_sha256 == job.spki_sha256
                && service.domain == job.domain
                && !service.disabled
        }) else {
            return Ok(false);
        };
        current.certificate = job.certificate.clone();
        current.order_url = job.order_url.clone();
        current.order_directory = job.order_directory.clone();
        current.retry_at_epoch = job.retry_at_epoch;
        current.last_error = job.last_error.clone();
        current.consecutive_failures = job.consecutive_failures;
        current.error_kind = job.error_kind.clone();
        atomic_file::write_json(&self.path, &next)?;
        *state = next;
        Ok(true)
    }

    pub fn owns(&self, domain: &str) -> bool {
        self.state
            .lock()
            .unwrap()
            .services
            .iter()
            .any(|service| service.domain == domain)
    }
}

fn network_preview(config: &camera_hub::ddns::DdnsConfig) -> Option<camera_hub::ddns::DdnsPreview> {
    camera_hub::ddns::preview_request(camera_hub::ddns::DdnsPreviewRequest {
        domain: config.domain.clone(),
        interface: config.interface.clone(),
        records: vec![DdnsRecordConfig {
            name: "@".into(),
            iid: "::1".into(),
        }],
    })
    .ok()
}

fn sync_response(service: &Service, dns: &DdnsControl) -> (u16, Value) {
    let now = epoch_seconds();
    let overview = dns.overview();
    let synced = overview.worker_online
        && overview.status.config_revision >= overview.config.revision
        && overview.status.state == "online";
    let address = overview
        .status
        .prefix
        .strip_suffix("/64")
        .and_then(|prefix| prefix.parse::<Ipv6Addr>().ok())
        .map(|prefix| {
            Ipv6Addr::from(u128::from(prefix) | u128::from(iid_value(&service.ipv6_iid).unwrap()))
                .to_string()
        });
    let cert = service
        .certificate
        .as_ref()
        .filter(|cert| cert.not_after_epoch > now);
    let certificate = cert
        .map(|cert| {
            let changed = service.installed_version.as_ref() != Some(&cert.version);
            let mut result = json!({
                "state": "ready", "version": cert.version, "changed": changed,
                "not_after_epoch": cert.not_after_epoch, "renew_at_epoch": cert.renew_at_epoch,
            });
            if changed {
                result["chain_pem"] = json!(cert.chain_pem);
            }
            result
        })
        .unwrap_or_else(|| json!({"state":"pending", "error":service.last_error}));
    let wait = service.retry_at_epoch.saturating_sub(now);
    let retry = if wait > 0 {
        wait.clamp(30, if cert.is_some() { 3600 } else { 86_400 })
    } else if cert.is_some() {
        3600
    } else {
        30
    };
    (
        if cert.is_some() { 200 } else { 202 },
        json!({
            "protocol_version":1, "registration_revision":service.registration_revision,
            "domain":service.domain, "dns":{"state":if synced {"synced"} else {"pending"}, "address":address},
            "certificate":certificate, "retry_after_seconds":retry,
            "management": {
                "state": if service.last_error.is_some() {"retrying"} else {"scheduled"},
                "error": service.last_error, "error_kind": service.error_kind,
                "retry_at_epoch": service.retry_at_epoch,
            },
        }),
    )
}

fn desired_records(services: &[Service], base: &str) -> Result<Vec<DdnsRecordConfig>> {
    let mut records: Vec<DdnsRecordConfig> = Vec::new();
    for service in services {
        let name = record_name(&service.domain, base)?.to_owned();
        if let Some(existing) = records.iter().find(|record| record.name == name) {
            if existing.iid != service.ipv6_iid {
                bail!("domain_conflict");
            }
        } else {
            records.push(DdnsRecordConfig {
                name,
                iid: service.ipv6_iid.clone(),
            });
        }
    }
    Ok(records)
}

pub fn record_name<'a>(domain: &'a str, base: &str) -> Result<&'a str> {
    let label = domain
        .strip_suffix(&format!(".{base}"))
        .context("invalid_domain")?;
    if label.is_empty()
        || label.len() > 63
        || label.starts_with('-')
        || label.ends_with('-')
        || !label
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        bail!("invalid_domain");
    }
    Ok(label)
}

fn validate_id(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 96
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        bail!("invalid_identity");
    }
    Ok(())
}

fn iid_value(value: &str) -> Result<u64> {
    let address: Ipv6Addr = if value.contains("::") {
        value.parse()?
    } else {
        format!("::{value}").parse()?
    };
    let value = u128::from(address);
    if value >> 64 != 0 || value == 0 {
        bail!("invalid_iid");
    }
    Ok(value as u64)
}
fn format_iid(value: u64) -> String {
    format!(
        "{:04x}:{:04x}:{:04x}:{:04x}",
        value >> 48,
        (value >> 32) & 65535,
        (value >> 16) & 65535,
        value & 65535
    )
}
pub fn normalized_iid(value: &str) -> Result<String> {
    Ok(format_iid(iid_value(value)?))
}
fn random_id() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).context("生成证书管理凭据")?;
    Ok(hex::encode(bytes))
}

pub fn validate_csr(pem: &str, domain: &str) -> Result<(Vec<u8>, String)> {
    if pem.len() > 16_384 {
        bail!("invalid_csr");
    }
    let (remaining, pem) =
        x509_parser::pem::parse_x509_pem(pem.as_bytes()).context("invalid_csr")?;
    if remaining.iter().any(|byte| !byte.is_ascii_whitespace())
        || !matches!(
            pem.label.as_str(),
            "CERTIFICATE REQUEST" | "NEW CERTIFICATE REQUEST"
        )
    {
        bail!("invalid_csr");
    }
    let (remaining, csr) =
        X509CertificationRequest::from_der(&pem.contents).context("invalid_csr")?;
    if !remaining.is_empty() {
        bail!("invalid_csr");
    }
    csr.verify_signature().context("invalid_csr_signature")?;
    let names: Vec<_> = csr
        .requested_extensions()
        .into_iter()
        .flatten()
        .filter_map(|ext| {
            if let ParsedExtension::SubjectAlternativeName(san) = ext {
                Some(&san.general_names)
            } else {
                None
            }
        })
        .flatten()
        .collect();
    if names.len() != 1
        || !matches!(names[0], GeneralName::DNSName(name) if name.eq_ignore_ascii_case(domain))
    {
        bail!("csr_domain_mismatch");
    }
    let hash = hex::encode(Sha256::digest(
        csr.certification_request_info.subject_pki.raw,
    ));
    Ok((pem.contents, hash))
}

pub fn validate_chain(chain: &str, domain: &str, spki: &str) -> Result<Certificate> {
    if chain.len() > 64 * 1024 {
        bail!("invalid_chain");
    }
    let pems = x509_parser::pem::Pem::iter_from_buffer(chain.as_bytes())
        .collect::<std::result::Result<Vec<_>, _>>()
        .context("invalid_chain")?;
    if pems.is_empty() || pems.iter().any(|pem| pem.label != "CERTIFICATE") {
        bail!("invalid_chain");
    }
    let leaf = pems[0].parse_x509().context("invalid_chain")?;
    if hex::encode(Sha256::digest(leaf.public_key().raw)) != spki {
        bail!("certificate_key_mismatch");
    }
    let san = leaf
        .subject_alternative_name()?
        .context("certificate_domain_mismatch")?;
    if !san.value.general_names.iter().any(|name| {
        matches!(name,
        GeneralName::DNSName(name) if name.eq_ignore_ascii_case(domain))
    }) {
        bail!("certificate_domain_mismatch");
    }
    let start = leaf.validity().not_before.timestamp();
    let end = leaf.validity().not_after.timestamp();
    if start > epoch_seconds() as i64 || end <= epoch_seconds() as i64 || end <= start {
        bail!("certificate_expired");
    }
    let mut digest = Sha256::new();
    for pem in &pems {
        pem.parse_x509().context("invalid_chain")?;
        digest.update((pem.contents.len() as u32).to_be_bytes());
        digest.update(&pem.contents);
    }
    Ok(Certificate {
        chain_pem: chain.into(),
        version: format!("sha256:{}", hex::encode(digest.finalize())),
        not_after_epoch: end as u64,
        renew_at_epoch: (end as u64).saturating_sub(((end - start) as u64 / 3).min(30 * 86_400)),
    })
}

#[cfg(test)]
#[path = "device_services_tests.rs"]
mod tests;
