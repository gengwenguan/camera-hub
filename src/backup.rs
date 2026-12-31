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
    "devicehash",
    "controllerhash",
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

fn redact_value(value: &mut Value, voice: bool) {
    match value {
        Value::Object(map) => {
            for (key, val) in map.iter_mut() {
                if is_secret_key(key) || (voice && matches!(key.as_str(), "url" | "body")) {
                    if !val.is_null() && val.as_str() != Some("") {
                        *val = Value::String(REDACTED_PLACEHOLDER.to_owned());
                    }
                } else {
                    redact_value(val, voice);
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                redact_value(item, voice);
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
    let _guard = atomic_file::lock_commits();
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
            redact_value(&mut parsed, name == "voice.json");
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

fn validate_document(name: &str, bytes: &[u8]) -> Result<()> {
    use serde_json::from_slice;
    match name {
        "settings.json" => {
            from_slice::<crate::settings::HubSettings>(bytes)?;
        }
        "qq.json" => {
            from_slice::<crate::qq::QqConfig>(bytes)?.normalize()?;
        }
        "aircon.json" => {
            from_slice::<crate::aircon::AirconDocument>(bytes)?.normalize()?;
        }
        "http-proxy.json" => {
            from_slice::<crate::http_proxy::HttpProxyDocument>(bytes)?.normalize()?;
        }
        "tv-control.json" => from_slice::<crate::tv_control::TvConfig>(bytes)?.validate()?,
        "ddns.json" => {
            from_slice::<camera_hub::ddns::DdnsConfig>(bytes)?.normalize()?;
        }
        "certificates.json" => {
            from_slice::<crate::certificates::CertificateConfig>(bytes)?.validate()?
        }
        "voice.json" => {
            from_slice::<crate::voice_config::VoiceConfig>(bytes)?.normalize()?;
        }
        "components.json" => {
            from_slice::<crate::component_manager::ComponentSettings>(bytes)?;
        }
        #[cfg(feature = "remote-control")]
        "remote-control.json" => {
            crate::remote_control::parse_rooms(bytes)?;
        }
        _ => bail!("unknown or disallowed backup file: {name}"),
    }
    Ok(())
}

// Only the importing process writes this private journal. A missing original
// is distinct from an empty file. Keeping the journal makes rollback retryable.
type Originals = BTreeMap<String, Option<String>>;

fn journal_path(config: &Config) -> PathBuf {
    config.settings_file.with_extension("restore-pending.json")
}

fn rollback(config: &Config, originals: &Originals) -> Result<()> {
    let paths: BTreeMap<_, _> = managed_files(config).into_iter().collect();
    for (name, content) in originals {
        let path = paths
            .get(name.as_str())
            .context("unknown file in restore journal")?;
        if let Some(content) = content {
            atomic_file::stage(path, content.as_bytes())?.install()?;
        } else if let Err(error) = fs::remove_file(path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error.into());
        }
    }
    fs::remove_file(journal_path(config))?;
    Ok(())
}

// Called before any service reads or migrates its configuration.
pub fn recover_interrupted_restore(config: &Config) -> Result<()> {
    let _guard = atomic_file::lock_commits();
    let bytes = match fs::read(journal_path(config)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    rollback(config, &serde_json::from_slice(&bytes)?)
        .context("recover interrupted configuration restore")
}

pub fn import_backup(config: &Config, bundle: &ConfigBackupBundle) -> Result<BackupImportReport> {
    if bundle.schema_version != BACKUP_SCHEMA_VERSION {
        bail!(
            "unsupported backup schema_version {}",
            bundle.schema_version
        );
    }
    let allowed: BTreeMap<&'static str, PathBuf> = managed_files(config).into_iter().collect();
    let mut staged = Vec::new();
    for (name, value) in &bundle.files {
        let path = allowed
            .get(name.as_str())
            .with_context(|| format!("unknown or disallowed backup file: {name}"))?;
        if contains_redacted(value) {
            bail!(
                "backup file {name} contains {REDACTED_PLACEHOLDER} placeholder; export with include_secrets=true before restoring"
            );
        }
        let bytes = serde_json::to_vec_pretty(value)?;
        validate_document(name, &bytes).with_context(|| format!("invalid backup file: {name}"))?;
        staged.push(atomic_file::stage(path, &bytes)?);
    }
    let restored_files = bundle.files.keys().cloned().collect();
    let skipped_files = allowed
        .keys()
        .filter(|name| !bundle.files.contains_key(**name))
        .map(|name| (*name).to_owned())
        .collect();
    let _guard = atomic_file::lock_commits();
    let journal = journal_path(config);
    if journal.try_exists()? {
        bail!("an interrupted restore is pending; restart the Hub to recover");
    }
    let mut originals = Originals::new();
    for name in bundle.files.keys() {
        let original = match fs::read_to_string(&allowed[name.as_str()]) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error).with_context(|| format!("read previous {name}")),
        };
        originals.insert(name.clone(), original);
    }
    if !staged.is_empty() {
        atomic_file::stage(&journal, &serde_json::to_vec(&originals)?)?.install()?;
        let result = staged
            .into_iter()
            .try_for_each(|file| file.install())
            .and_then(|()| Ok(fs::remove_file(&journal)?));
        if let Err(error) = result {
            rollback(config, &originals)
                .with_context(|| format!("restore failed ({error:#}); rollback incomplete"))?;
            return Err(error);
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

        atomic_file::write_json(
            &cfg.voice_config_file,
            &json!({"commands":[{
                "id":"sample","url":"https://example.invalid/action?test=private-marker",
                "body":"opaque private-marker"
            }]}),
        )
        .unwrap();
        #[cfg(feature = "remote-control")]
        atomic_file::write_json(
            &cfg.remote_control_file,
            &json!({"sample":{
                "deviceHash":[11,22,33], "controllerHash":[44,55,66]
            }}),
        )
        .unwrap();
        let sanitized = export_backup(&cfg, false).unwrap();
        let command = &sanitized.files["voice.json"]["commands"][0];
        assert_eq!(command["id"], "sample");
        assert_eq!(command["url"], REDACTED_PLACEHOLDER);
        assert_eq!(command["body"], REDACTED_PLACEHOLDER);
        #[cfg(feature = "remote-control")]
        assert_eq!(
            sanitized.files["remote-control.json"]["sample"]["deviceHash"],
            REDACTED_PLACEHOLDER
        );
        assert!(
            export_backup(&cfg, true).unwrap().files["voice.json"]["commands"][0]["url"]
                .as_str()
                .unwrap()
                .contains("private-marker")
        );
        assert!(!sanitized.secrets_included);
        assert_eq!(
            sanitized.files["qq.json"]["app_secret"],
            REDACTED_PLACEHOLDER
        );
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
        let mut settings = crate::settings::HubSettings::from_config(&src_cfg);
        settings.record_enabled = false;
        atomic_file::write_json(&src_cfg.settings_file, &settings).unwrap();
        atomic_file::write_json(
            &src_cfg.qq_config_file,
            &json!({"app_secret": "real-secret"}),
        )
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
    fn invalid_later_file_preserves_earlier_files_and_validates_service_rules() {
        let root = temp_root("validate");
        let cfg = test_config(&root);
        fs::write(&cfg.qq_config_file, "{}\n").unwrap();
        let mut bundle = export_backup(&cfg, true).unwrap();
        bundle
            .files
            .insert("qq.json".into(), json!({"revision": 6}));
        for (name, bad) in [
            ("settings.json", json!({"ai_enabled": "yes"})),
            ("tv-control.json", json!({"enabled":true,"host":""})),
        ] {
            bundle.files.insert(name.into(), bad);
            assert!(
                import_backup(&cfg, &bundle)
                    .unwrap_err()
                    .to_string()
                    .contains(name)
            );
            assert_eq!(fs::read_to_string(&cfg.qq_config_file).unwrap(), "{}\n");
            bundle.files.remove(name);
        }
        // The last destination is unwritable even though its JSON is valid.
        fs::create_dir(&cfg.tv_control_file).unwrap();
        bundle.files.insert("tv-control.json".into(), json!({}));
        assert!(import_backup(&cfg, &bundle).is_err());
        assert_eq!(fs::read_to_string(&cfg.qq_config_file).unwrap(), "{}\n");
        assert!(!journal_path(&cfg).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restart_rolls_back_interrupted_restore_including_previously_missing_files() {
        let root = temp_root("restart");
        let cfg = test_config(&root);
        let previous = "{\"revision\":3}\n";
        let originals = Originals::from([
            ("qq.json".into(), Some(previous.into())),
            ("voice.json".into(), None),
        ]);
        atomic_file::write_json(&journal_path(&cfg), &originals).unwrap();
        fs::write(&cfg.qq_config_file, "{}").unwrap();
        fs::write(&cfg.voice_config_file, "{}").unwrap();
        recover_interrupted_restore(&cfg).unwrap();
        recover_interrupted_restore(&cfg).unwrap();
        assert_eq!(fs::read_to_string(&cfg.qq_config_file).unwrap(), previous);
        assert!(!cfg.voice_config_file.exists());
        assert!(!journal_path(&cfg).exists());
        fs::remove_dir_all(root).unwrap();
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
        redact_value(&mut ddns, false);
        redact_value(&mut aircon, false);
        assert_eq!(ddns["secret_id"], REDACTED_PLACEHOLDER);
        assert_eq!(ddns["secret_key"], REDACTED_PLACEHOLDER);
        assert_eq!(ddns["domain"], "example.com");
        assert_eq!(aircon["integration_token"], REDACTED_PLACEHOLDER);
        assert_eq!(aircon["room"], "living");
    }
}
