use super::*;
use clap::Parser;
use rcgen::{CertificateParams, KeyPair};

#[test]
fn failure_backoff_is_bounded_and_respects_ca_wait() {
    let network = anyhow::anyhow!("network unavailable");
    let (_, first) = failure_retry(&network, 1, 300);
    let (_, third) = failure_retry(&network, 3, 300);
    assert!((300..=360).contains(&first));
    assert!((1200..=1440).contains(&third));
    assert_eq!(failure_retry(&network, u32::MAX, 300).1, 86_400);
    let configuration = anyhow::anyhow!("DNSPod AuthFailure.SecretIdNotFound");
    let (kind, delay) = failure_retry(&configuration, 1, 300);
    assert_eq!(kind, "configuration");
    assert!(delay >= 3600);
    let limited = anyhow::Error::from(instant_acme::Error::Other(Box::new(AcmeWait {
        status: 429,
        delay: 172_800,
        detail: "rate limited".into(),
    })));
    assert_eq!(
        failure_retry(&limited.context("new order"), 1, 300),
        ("rate_limited", 172_800)
    );
    assert_eq!(retry_after("300", 1000), Some(300));
    assert_eq!(
        retry_after("Tue, 08 Dec 2026 00:00:00 GMT", 0),
        Some(1796688000)
    );
    assert_eq!(retry_after("invalid", 0), None);
}

#[tokio::test]
async fn expired_tls_rejects_new_accept_and_valid_replacement_recovers() {
    use axum_server::accept::Accept;
    let _ = rustls::crypto::ring::default_provider().install_default();
    let root = std::env::temp_dir().join(format!("hub-tls-expiry-{}", rand::random::<u64>()));
    fs::create_dir_all(&root).unwrap();
    let mut config = Config::parse_from(["hub"]).normalize();
    config.certificates_config_file = root.join("certificates.json");
    config.tls_cert = root.join("cert.pem");
    config.tls_key = root.join("key.pem");
    let ddns =
        Arc::new(DdnsControl::load(root.join("dns.json"), root.join("dns-status.json")).unwrap());
    let service = CertificateService::load(&config, ddns).await.unwrap();
    let key = KeyPair::generate().unwrap();
    let bundle = Bundle {
        chain: CertificateParams::new(vec!["hub.example.com".into()])
            .unwrap()
            .self_signed(&key)
            .unwrap()
            .pem(),
        key: key.serialize_pem(),
    };
    service
        .deploy_local("hub.example.com", &bundle)
        .await
        .unwrap();
    assert!(service.tls_config().await.is_some());
    service.tls.write().await.as_mut().unwrap().1 = epoch_seconds();
    assert!(service.tls_config().await.is_none());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stream = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    assert!(
        ValidCertificateAcceptor(service.clone())
            .accept(stream, ())
            .await
            .is_err()
    );
    service
        .deploy_local("hub.example.com", &bundle)
        .await
        .unwrap();
    assert!(service.tls_config().await.is_some());
    let old_chain = fs::read(&config.tls_cert).unwrap();
    let expired = Bundle {
        chain: {
            let mut params = CertificateParams::new(vec!["hub.example.com".into()]).unwrap();
            params.not_before = rcgen::date_time_ymd(2020, 1, 1);
            params.not_after = rcgen::date_time_ymd(2021, 1, 1);
            params.self_signed(&key).unwrap().pem()
        },
        key: key.serialize_pem(),
    };
    assert!(
        service
            .deploy_local("hub.example.com", &expired)
            .await
            .is_err()
    );
    assert!(service.tls_config().await.is_some());
    assert_eq!(fs::read(&config.tls_cert).unwrap(), old_chain);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn allocation_contract_for_certificate_fixes() {
    if let Ok(note) = std::env::var("UT_ALLOCATION_NOTE") {
        let value: Value = serde_json::from_str(&note).unwrap();
        assert_eq!(value["status"], "not_applicable");
        println!("UT_ALLOCATION {note}");
    }
}
