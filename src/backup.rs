//! Unified configuration backup export/import across all managed Hub state JSON files.
use crate::atomic_file;
use crate::config::Config;
use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

pub const BACKUP_SCHEMA_VERSION: u32 = 1;
pub const REDACTED_PLACEHOLDER: &str = "<redacted>";

const SECRET_KEYS: &[&str] = &[
    "app_secret",
    "push_token",
    "push_token_sha256",
    "token",
    "token_sha256",
    "password",
    "api_key",
    "secret",
    "secret_id",
    "secret_key",
    "integration_token",
    "device_link_tokens",
    "moq_auth_token",
    "relay_token",
    "view_token",
    "device_token",
    "controller_token",
    "access_key_secret",
];

const NON_SECRET_KEYS: &[&str] = &["public_key", "key_path", "key_id", "primary_key"];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConfigBackupBundle {
    pub schema_version: u32,
    pub exported_at: String,
    pub secrets_included: bool,
    pub files: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupImportReport {
    pub restored_files: Vec<String>,
    pub skipped_files: Vec<String>,
    pub restart_required: bool,
}

fn managed_files(config: &Config) -> Vec<(&'static str, PathBuf)> {
    #[allow(unused_mut)]
    let mut list = vec![
        ("settings.json", config.settings_file.clone()),
        ("qq.json", config.qq_config_file.clone()),
        ("aircon.json", config.aircon_config_file.clone()),
        ("http-proxy.json", config.http_proxy_config_file.clone()),
        ("tv-control.json", config.tv_control_file.clone()),
        ("ddns.json", config.ddns_config_file.clone()),
        ("certificates.json", config.certificates_config_file.clone()),
        ("voice.json", config.voice_config_file.clone()),
        ("components.json", config.components_file.clone()),
    ];
    #[cfg(feature = "remote-control")]
    list.push(("remote-control.json", config.remote_control_file.clone()));
    list
}

fn is_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if NON_SECRET_KEYS.iter().any(|safe| lower == *safe) {
        return false;
    }
    SECRET_KEYS.iter().any(|secret| lower == *secret)
        || lower.ends_with("_secret")
        || lower.ends_with("_token")
        || lower.ends_with("_password")
        || lower.ends_with("_key")
}

fn redact_value(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, val) in map.iter_mut() {
                if is_secret_key(key) {
                    if let Value::String(text) = val
                        && !text.is_empty()
                    {
                        *val = Value::String(REDACTED_PLACEHOLDER.to_owned());
                    }
                } else {
                    redact_value(val);
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                redact_value(item);
            }
        }
        _ => {}
    }
}

fn contains_redacted(value: &Value) -> bool {
    match value {
        Value::String(text) => text == REDACTED_PLACEHOLDER,
        Value::Array(items) => items.iter().any(contains_redacted),
        Value::Object(map) => map.values().any(contains_redacted),
        _ => false,
    }
}

pub fn export_backup(config: &Config, include_secrets: bool) -> Result<ConfigBackupBundle> {
    let mut files = BTreeMap::new();
    for (name, path) in managed_files(config) {
        if !path.is_file() {
            continue;
        }
        let content = fs::read_to_string(&path)
            .with_context(|| format!("read config backup file {}", path.display()))?;
        let mut parsed: Value = serde_json::from_str(&content)
            .with_context(|| format!("parse config backup file {}", path.display()))?;
        if !include_secrets {
            redact_value(&mut parsed);
        }
        files.insert(name.to_owned(), parsed);
    }
    Ok(ConfigBackupBundle {
        schema_version: BACKUP_SCHEMA_VERSION,
        exported_at: Utc::now().to_rfc3339(),
        secrets_included: include_secrets,
        files,
    })
}

pub fn import_backup(config: &Config, bundle: &ConfigBackupBundle) -> Result<BackupImportReport> {
    if bundle.schema_version != BACKUP_SCHEMA_VERSION {
        bail!("unsupported backup schema_version {}", bundle.schema_version);
    }
    let allowed: BTreeMap<&'static str, PathBuf> = managed_files(config).into_iter().collect();
    for (name, value) in &bundle.files {
        if !allowed.contains_key(name.as_str()) {
            bail!("unknown or disallowed backup file: {name}");
        }
        if contains_redacted(value) {
            bail!("backup file {name} contains {REDACTED_PLACEHOLDER} placeholder; export with include_secrets=true before restoring");
        }
    }
    let mut restored_files = Vec::new();
    let mut skipped_files = Vec::new();
    for (name, path) in allowed {
        if let Some(value) = bundle.files.get(name) {
            atomic_file::write_json(&path, value)?;
            restored_files.push(name.to_owned());
        } else {
            skipped_files.push(name.to_owned());
        }
    }
    Ok(BackupImportReport {
        restored_files,
        skipped_files,
        restart_required: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use serde_json::json;

    fn test_config(root: &std::path::Path) -> Config {
        let mut cfg = Config::parse_from(["camera-hub"]);
        cfg.settings_file = root.join("settings.json");
        cfg.qq_config_file = root.join("qq.json");
        cfg.aircon_config_file = root.join("aircon.json");
        cfg.http_proxy_config_file = root.join("http-proxy.json");
        cfg.tv_control_file = root.join("tv-control.json");
        cfg.ddns_config_file = root.join("ddns.json");
        cfg.certificates_config_file = root.join("certificates.json");
        cfg.voice_config_file = root.join("voice.json");
        cfg.components_file = root.join("components.json");
        #[cfg(feature = "remote-control")]
        {
            cfg.remote_control_file = root.join("remote-control.json");
        }
        cfg
    }

    fn temp_root(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "camera-hub-backup-test-{label}-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sanitized_export_redacts_secrets_and_import_rejects_it() {
        let dir = temp_root("redact");
        let cfg = test_config(&dir);
        atomic_file::write_json(&cfg.settings_file, &json!({"record_enabled": true})).unwrap();
        atomic_file::write_json(
            &cfg.qq_config_file,
            &json!({"enabled": true, "app_secret": "s3cr3t", "nested": {"push_token": "tok"}}),
        )
        .unwrap();

        let sanitized = export_backup(&cfg, false).unwrap();
        assert!(!sanitized.secrets_included);
        assert_eq!(sanitized.files["qq.json"]["app_secret"], REDACTED_PLACEHOLDER);
        assert_eq!(
            sanitized.files["qq.json"]["nested"]["push_token"],
            REDACTED_PLACEHOLDER
        );
        assert_eq!(sanitized.files["settings.json"]["record_enabled"], true);

        let err = import_backup(&cfg, &sanitized).unwrap_err();
        assert!(err.to_string().contains(REDACTED_PLACEHOLDER));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn full_export_and_import_round_trip_and_rejects_unknown_file() {
        let src = temp_root("src");
        let dst = temp_root("dst");
        let src_cfg = test_config(&src);
        let dst_cfg = test_config(&dst);
        atomic_file::write_json(&src_cfg.settings_file, &json!({"record_enabled": false})).unwrap();
        atomic_file::write_json(&src_cfg.qq_config_file, &json!({"app_secret": "real-secret"}))
            .unwrap();

        let bundle = export_backup(&src_cfg, true).unwrap();
        assert!(bundle.secrets_included);
        let report = import_backup(&dst_cfg, &bundle).unwrap();
        assert!(report.restart_required);
        assert!(report.restored_files.contains(&"settings.json".to_owned()));
        assert!(report.restored_files.contains(&"qq.json".to_owned()));
        assert_eq!(
            serde_json::from_str::<Value>(&fs::read_to_string(&dst_cfg.qq_config_file).unwrap())
                .unwrap()["app_secret"],
            "real-secret"
        );

        let mut bad = bundle.clone();
        bad.files.insert("../evil.json".to_owned(), json!({}));
        assert!(import_backup(&dst_cfg, &bad).is_err());

        let _ = fs::remove_dir_all(src);
        let _ = fs::remove_dir_all(dst);
    }

    #[test]
    fn redacts_ddns_and_aircon_secrets() {
        let mut ddns = json!({
            "secret_id": "AKID-real",
            "secret_key": "SK-real",
            "domain": "example.com"
        });
        let mut aircon = json!({
            "integration_token": "aircon-tok-123",
            "room": "living"
        });
        redact_value(&mut ddns);
        redact_value(&mut aircon);
        assert_eq!(ddns["secret_id"], REDACTED_PLACEHOLDER);
        assert_eq!(ddns["secret_key"], REDACTED_PLACEHOLDER);
        assert_eq!(ddns["domain"], "example.com");
        assert_eq!(aircon["integration_token"], REDACTED_PLACEHOLDER);
        assert_eq!(aircon["room"], "living");
    }
}
