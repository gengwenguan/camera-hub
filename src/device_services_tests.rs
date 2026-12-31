use super::*;
use rcgen::{CertificateParams, KeyPair};

#[test]
fn renewal_error_keeps_valid_certificate_and_persists_retry() {
    let fixture = Fixture::new(false);
    let key = KeyPair::generate().unwrap();
    fixture.sync(request("camera", &key)).unwrap();
    let mut job = fixture.devices.due().pop().unwrap();
    let chain = CertificateParams::new(vec![job.domain.clone()])
        .unwrap()
        .self_signed(&key)
        .unwrap()
        .pem();
    job.certificate = Some(validate_chain(&chain, &job.domain, &job.spki_sha256).unwrap());
    job.retry_at_epoch = epoch_seconds() + 7200;
    job.consecutive_failures = 4;
    job.error_kind = Some("temporary".into());
    job.last_error = Some("DNS verification unavailable".into());
    fixture.devices.update_job(&job).unwrap();
    let (code, body) = fixture.sync(request("camera", &key)).unwrap();
    assert_eq!(code, 200);
    assert_eq!(body["certificate"]["state"], "ready");
    assert_eq!(body["management"]["error"], job.last_error.clone().unwrap());
    assert_eq!(body["retry_after_seconds"], 3600);
    assert!(fixture.devices.due().is_empty());
    let restored = DeviceServices::load(fixture.root.join("registry.json")).unwrap();
    assert_eq!(
        restored.state.lock().unwrap().services[0].consecutive_failures,
        4
    );
    job.certificate.as_mut().unwrap().not_after_epoch = epoch_seconds();
    job.certificate.as_mut().unwrap().renew_at_epoch = epoch_seconds();
    fixture.devices.update_job(&job).unwrap();
    let (code, body) = fixture.sync(request("camera", &key)).unwrap();
    assert_eq!(code, 202);
    assert_eq!(body["certificate"]["state"], "pending");
    assert!((7198..=7200).contains(&body["retry_after_seconds"].as_u64().unwrap()));
    fixture.devices.reset_retries().unwrap();
    assert_eq!(fixture.devices.due().len(), 1);
}

struct Fixture {
    root: PathBuf,
    devices: DeviceServices,
    dns: DdnsControl,
}
impl Fixture {
    fn new(manual: bool) -> Self {
        let root = std::env::temp_dir().join(format!("hub-device-tests-{}", random_id().unwrap()));
        fs::create_dir_all(&root).unwrap();
        let mut config = camera_hub::ddns::DdnsConfig::default();
        config.enabled = true;
        config.domain = "example.com".into();
        config.secret_id = "test-id".into();
        config.secret_key = "test-key".into();
        config.records = if manual {
            vec![DdnsRecordConfig {
                name: "phone".into(),
                iid: "0000:0000:0000:0101".into(),
            }]
        } else {
            Vec::new()
        };
        camera_hub::ddns::save_config(&root.join("dns.json"), &config).unwrap();
        let dns = DdnsControl::load(root.join("dns.json"), root.join("dns-status.json")).unwrap();
        let devices = DeviceServices::load(root.join("registry.json")).unwrap();
        Self { root, devices, dns }
    }
    fn sync(&self, request: SyncRequest) -> Result<(u16, Value)> {
        self.devices.sync(request, &self.dns, "hub.example.com")
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn request(service: &str, key: &KeyPair) -> SyncRequest {
    let params = CertificateParams::new(vec!["phone.example.com".into()]).unwrap();
    SyncRequest {
        protocol_version: 1,
        device_id: "phone-id".into(),
        service_id: service.into(),
        domain: "phone.example.com".into(),
        ipv6_iid: "0000:0000:0000:0101".into(),
        csr_pem: params.serialize_request(key).unwrap().pem().unwrap(),
        registration_revision: None,
        installed_version: None,
        last_installation: None,
    }
}

#[test]
fn device_csr_domain_and_signature_are_verified_before_dns() {
    let fixture = Fixture::new(false);
    let key = KeyPair::generate().unwrap();
    let before = fs::read(fixture.root.join("dns.json")).unwrap();
    let mut wrong = request("camera", &key);
    wrong.domain = "other.example.com".into();
    assert!(fixture.sync(wrong).is_err());
    let mut bad = request("camera", &key);
    let (mut der, _) = validate_csr(&bad.csr_pem, &bad.domain).unwrap();
    let last = der.len() - 1;
    der[last] ^= 1;
    use base64::Engine;
    bad.csr_pem = format!(
        "-----BEGIN CERTIFICATE REQUEST-----\n{}\n-----END CERTIFICATE REQUEST-----\n",
        base64::engine::general_purpose::STANDARD.encode(der)
    );
    assert!(fixture.sync(bad).is_err());
    assert!(fixture.devices.due().is_empty());
    assert_eq!(before, fs::read(fixture.root.join("dns.json")).unwrap());
}

#[test]
fn device_csr_rejects_extra_san_and_invalid_domain_or_iid() {
    let key = KeyPair::generate().unwrap();
    let params =
        CertificateParams::new(vec!["phone.example.com".into(), "other.example.com".into()])
            .unwrap();
    assert!(
        validate_csr(
            &params.serialize_request(&key).unwrap().pem().unwrap(),
            "phone.example.com"
        )
        .is_err()
    );
    for domain in [
        "evil.com",
        "phone.example.com.evil.com",
        "*.example.com",
        "a.b.example.com",
        "-a.example.com",
    ] {
        assert!(record_name(domain, "example.com").is_err());
    }
    for iid in ["2001:db8::1", "::", "nonsense"] {
        assert!(normalized_iid(iid).is_err());
    }
    assert_eq!(normalized_iid("::101").unwrap(), "0000:0000:0000:0101");
}

#[test]
fn device_certificate_checks_key_and_canonical_version() {
    let key = KeyPair::generate().unwrap();
    let other = KeyPair::generate().unwrap();
    let params = CertificateParams::new(vec!["phone.example.com".into()]).unwrap();
    let chain = params.self_signed(&key).unwrap().pem();
    let (_, hash) = validate_csr(&request("camera", &key).csr_pem, "phone.example.com").unwrap();
    let (_, other_hash) =
        validate_csr(&request("camera", &other).csr_pem, "phone.example.com").unwrap();
    let first = validate_chain(&chain, "phone.example.com", &hash).unwrap();
    let second = validate_chain(&chain.replace('\n', "\r\n"), "phone.example.com", &hash).unwrap();
    assert_eq!(first.version, second.version);
    assert!(validate_chain(&chain, "other.example.com", &hash).is_err());
    assert!(validate_chain(&chain, "phone.example.com", &other_hash).is_err());
}

#[test]
fn device_sync_is_idempotent_and_install_report_keeps_cached_certificate() {
    let fixture = Fixture::new(false);
    let key = KeyPair::generate().unwrap();
    assert_eq!(fixture.sync(request("camera", &key)).unwrap().0, 202);
    let revision = fixture.dns.config().revision;
    assert_eq!(fixture.sync(request("camera", &key)).unwrap().0, 202);
    assert_eq!(fixture.devices.due().len(), 1);
    assert_eq!(fixture.dns.config().revision, revision);
    let mut job = fixture.devices.due().pop().unwrap();
    let params = CertificateParams::new(vec![job.domain.clone()]).unwrap();
    job.certificate = Some(
        validate_chain(
            &params.self_signed(&key).unwrap().pem(),
            &job.domain,
            &job.spki_sha256,
        )
        .unwrap(),
    );
    fixture.devices.update_job(&job).unwrap();
    let (status, body) = fixture.sync(request("camera", &key)).unwrap();
    assert_eq!(status, 200);
    assert!(body["certificate"]["chain_pem"].is_string());
    let mut installed = request("camera", &key);
    installed.installed_version = job.certificate.as_ref().map(|cert| cert.version.clone());
    installed.last_installation = Some(Installation {
        attempted_version: installed.installed_version.clone().unwrap(),
        ok: true,
        error_code: None,
    });
    let (_, body) = fixture.sync(installed).unwrap();
    assert_eq!(body["certificate"]["changed"], false);
    assert!(body["certificate"].get("chain_pem").is_none());
    assert!(fixture.devices.due().is_empty());
}

#[test]
fn device_revision_and_stale_job_protect_new_registration() {
    let fixture = Fixture::new(false);
    let key = KeyPair::generate().unwrap();
    fixture.sync(request("camera", &key)).unwrap();
    let stale = fixture.devices.due().pop().unwrap();
    let mut cached = stale.clone();
    cached.certificate = Some(
        validate_chain(
            &CertificateParams::new(vec![cached.domain.clone()])
                .unwrap()
                .self_signed(&key)
                .unwrap()
                .pem(),
            &cached.domain,
            &cached.spki_sha256,
        )
        .unwrap(),
    );
    fixture.devices.update_job(&cached).unwrap();
    let mut changed = request("camera", &key);
    changed.ipv6_iid = "::102".into();
    let (status, conflict) = fixture.sync(changed).unwrap();
    assert_eq!(status, 409);
    assert_eq!(
        conflict,
        json!({
            "error":"revision_conflict", "registration_revision":1,
            "domain":"phone.example.com","ipv6_iid":"0000:0000:0000:0101",
        })
    );
    let mut changed = request("camera", &key);
    changed.ipv6_iid = "::102".into();
    changed.registration_revision = Some(1);
    let (_, body) = fixture.sync(changed).unwrap();
    assert_eq!(body["registration_revision"], 2);
    assert!(!fixture.devices.update_job(&stale).unwrap());
    let loaded = DeviceServices::load(fixture.root.join("registry.json")).unwrap();
    assert!(loaded.due().is_empty());
    let state = loaded.state.lock().unwrap();
    assert_eq!(state.services[0].ipv6_iid, "0000:0000:0000:0102");
    assert_eq!(
        state.services[0].certificate.as_ref().unwrap().version,
        cached.certificate.as_ref().unwrap().version
    );
}

#[test]
fn device_shared_dns_survives_delete_and_manual_records_are_preserved() {
    for manual in [false, true] {
        let fixture = Fixture::new(manual);
        let key = KeyPair::generate().unwrap();
        fixture.sync(request("camera", &key)).unwrap();
        fixture.sync(request("ai-control", &key)).unwrap();
        fixture
            .devices
            .manage("phone-id", "camera", "delete", &fixture.dns)
            .unwrap();
        assert_eq!(fixture.dns.config().records.len(), 1);
        fixture
            .devices
            .manage("phone-id", "ai-control", "delete", &fixture.dns)
            .unwrap();
        assert_eq!(fixture.dns.config().records.len(), usize::from(manual));
    }
}

#[test]
fn canonical_der_version_hash_matches_cross_repo_golden_vector() {
    use sha2::{Digest, Sha256};
    let der: &[u8] = &[0x30, 0x03, 0x01, 0x02, 0x03];
    let mut digest = Sha256::new();
    digest.update((der.len() as u32).to_be_bytes());
    digest.update(der);
    assert_eq!(
        format!("sha256:{}", hex::encode(digest.finalize())),
        "sha256:d4fc3efc1a09cba694b25f01205c34e9d4c3565e7737056170c8fefb472f168f"
    );
}

#[test]
fn device_conflict_and_disable_cannot_overwrite_existing_service() {
    let fixture = Fixture::new(false);
    let key = KeyPair::generate().unwrap();
    fixture.sync(request("camera", &key)).unwrap();
    let mut other = request("ai-control", &key);
    other.device_id = "other-device".into();
    assert_eq!(
        fixture.sync(other).unwrap_err().to_string(),
        "domain_conflict"
    );
    fixture
        .devices
        .manage("phone-id", "camera", "disable", &fixture.dns)
        .unwrap();
    assert_eq!(
        fixture
            .sync(request("camera", &key))
            .unwrap_err()
            .to_string(),
        "service_disabled"
    );
    assert!(fixture.devices.due().is_empty());
}

#[test]
fn device_token_survives_restart_and_only_explicit_reset_changes_it() {
    let fixture = Fixture::new(false);
    let token = fixture.devices.state.lock().unwrap().token.clone();
    assert!(fixture.devices.authorized(&token));
    assert!(!fixture.devices.authorized(""));
    assert!(!fixture.devices.authorized("proxy-or-qq-token"));
    let loaded = DeviceServices::load(fixture.root.join("registry.json")).unwrap();
    assert!(loaded.authorized(&token));
    loaded.reset_token().unwrap();
    assert!(!loaded.authorized(&token));
}

#[test]
fn device_iid_change_updates_all_shared_services_atomically() {
    let fixture = Fixture::new(false);
    let key = KeyPair::generate().unwrap();
    fixture.sync(request("camera", &key)).unwrap();
    fixture.sync(request("control", &key)).unwrap();
    let mut changed = request("camera", &key);
    changed.registration_revision = Some(1);
    changed.ipv6_iid = "::102".into();
    assert_eq!(fixture.sync(changed).unwrap().0, 202);
    let state = fixture.devices.state.lock().unwrap();
    assert_eq!(state.services.len(), 2);
    for service in &state.services {
        assert_eq!(service.ipv6_iid, "0000:0000:0000:0102");
        assert_eq!(service.registration_revision, 2);
    }
    drop(state);
    let mut stale = request("control", &key);
    stale.registration_revision = Some(1);
    assert_eq!(fixture.sync(stale).unwrap().0, 409);
    assert_eq!(
        normalized_iid(&fixture.dns.config().records[0].iid).unwrap(),
        "0000:0000:0000:0102"
    );
}

#[test]
fn device_manual_reference_prevents_base_domain_change() {
    let fixture = Fixture::new(true);
    let key = KeyPair::generate().unwrap();
    fixture.sync(request("camera", &key)).unwrap();
    assert!(fixture.dns.config().managed_records.is_empty());
    let config = fixture.dns.config();
    let mut update = camera_hub::ddns::DdnsConfigUpdate {
        revision: config.revision,
        enabled: config.enabled,
        domain: "other.example.com".into(),
        secret_id: config.secret_id.clone(),
        secret_key: config.secret_key.clone(),
        interface: config.interface.clone(),
        ttl: config.ttl,
        interval_seconds: config.interval_seconds,
        force_seconds: config.force_seconds,
        records: config.records.clone(),
        ..Default::default()
    };
    assert!(
        fixture
            .devices
            .update_ddns(&fixture.dns, update.clone())
            .is_err()
    );
    assert_eq!(fixture.dns.config().domain, "example.com");
    fixture
        .devices
        .manage("phone-id", "camera", "delete", &fixture.dns)
        .unwrap();
    update.revision = fixture.dns.config().revision;
    fixture.devices.update_ddns(&fixture.dns, update).unwrap();
    assert_eq!(fixture.dns.config().domain, "other.example.com");
}

#[test]
fn device_allocation_contract_annotations() {
    if let Ok(note) = std::env::var("UT_ALLOCATION_NOTE") {
        let value: Value = serde_json::from_str(&note).unwrap();
        assert_eq!(value["status"], "not_applicable");
        println!("UT_ALLOCATION {note}");
    }
}
