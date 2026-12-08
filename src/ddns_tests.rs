use super::*;
use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Cloud {
    records: Vec<Value>,
    calls: Vec<(String, Value)>,
    fail: Option<(String, usize)>,
}

struct MockDns {
    endpoint: String,
    cloud: Arc<Mutex<Cloud>>,
    task: tokio::task::JoinHandle<()>,
}

impl MockDns {
    async fn new(records: Vec<Value>) -> Self {
        let cloud = Arc::new(Mutex::new(Cloud {
            records,
            ..Cloud::default()
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/", listener.local_addr().unwrap());
        let router = Router::new()
            .route("/", post(dnspod))
            .with_state(cloud.clone());
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            endpoint,
            cloud,
            task,
        }
    }

    fn fail(&self, action: &str, nth: usize) {
        self.cloud.lock().unwrap().fail = Some((action.to_owned(), nth));
    }

    fn actions(&self) -> Vec<String> {
        self.cloud
            .lock()
            .unwrap()
            .calls
            .iter()
            .map(|(action, _)| action.clone())
            .collect()
    }
}

impl Drop for MockDns {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn dnspod(
    State(cloud): State<Arc<Mutex<Cloud>>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Json<Value> {
    let action = headers["x-tc-action"].to_str().unwrap();
    let mut cloud = cloud.lock().unwrap();
    cloud.calls.push((action.to_owned(), payload.clone()));
    if let Some((failed_action, remaining)) = &mut cloud.fail
        && action == failed_action
    {
        *remaining -= 1;
        if *remaining == 0 {
            cloud.fail = None;
            return Json(
                json!({"Response":{"Error":{"Code":"InternalError","Message":"injected failure"}}}),
            );
        }
    }
    let response = match action {
        "DescribeRecordList" => json!({"RecordList": cloud.records.iter()
            .filter(|record| record["Domain"] == payload["Domain"]).collect::<Vec<_>>()}),
        "CreateRecord" => {
            if cloud.records.iter().any(|record| {
                record["Domain"] == payload["Domain"]
                    && record["Name"] == payload["SubDomain"]
                    && record["Type"] == payload["RecordType"]
                    && record["Line"] == payload["RecordLine"]
            }) {
                return Json(
                    json!({"Response":{"Error":{"Code":"InvalidParameter.RecordExists","Message":"duplicate"}}}),
                );
            }
            let id = cloud
                .records
                .iter()
                .filter_map(|record| record["RecordId"].as_u64())
                .max()
                .unwrap_or(0)
                + 1;
            cloud.records.push(json!({
                "Domain": payload["Domain"], "RecordId": id, "Name": payload["SubDomain"],
                "Type": payload["RecordType"], "Line": payload["RecordLine"],
                "Value": payload["Value"], "TTL": payload["TTL"],
            }));
            json!({"RecordId":id})
        }
        "ModifyRecord" => {
            let record = cloud
                .records
                .iter_mut()
                .find(|record| {
                    record["Domain"] == payload["Domain"]
                        && record["RecordId"] == payload["RecordId"]
                })
                .unwrap();
            record["Value"] = payload["Value"].clone();
            record["TTL"] = payload["TTL"].clone();
            json!({})
        }
        "DeleteRecord" => {
            cloud.records.retain(|record| {
                record["Domain"] != payload["Domain"] || record["RecordId"] != payload["RecordId"]
            });
            json!({})
        }
        _ => panic!("unexpected DNSPod action {action}"),
    };
    Json(json!({"Response":response}))
}

struct Files(PathBuf);

impl Files {
    fn new() -> Self {
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).unwrap();
        let root = std::env::temp_dir().join(format!(
            "camera-hub-ddns-lifecycle-{}-{}",
            std::process::id(),
            hex::encode(nonce),
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn config(&self) -> PathBuf {
        self.0.join("ddns.json")
    }
    fn state(&self) -> PathBuf {
        self.0.join("ddns.state")
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn record(id: u64, name: &str) -> Value {
    json!({"Domain":"example.test","RecordId":id,"Name":name,"Type":"AAAA","Line":"默认","Value":"2001:db8:1:2::99","TTL":60})
}

fn config(names: &[&str]) -> DdnsConfig {
    DdnsConfig {
        domain: "example.test".to_owned(),
        enabled: true,
        secret_id: "test-id".to_owned(),
        secret_key: "test-key".to_owned(),
        interface: "nonexistent".to_owned(),
        records: names
            .iter()
            .enumerate()
            .map(|(index, name)| DdnsRecordConfig {
                name: (*name).to_owned(),
                iid: format!("{:x}", index + 1),
            })
            .collect(),
        ..DdnsConfig::default()
    }
    .normalize()
    .unwrap()
}

fn update(current: &DdnsConfig, names: &[&str]) -> DdnsConfigUpdate {
    let mut update: DdnsConfigUpdate =
        serde_json::from_value(serde_json::to_value(current.public()).unwrap()).unwrap();
    update.records = config(names).records;
    update
}

async fn sync(
    config: &DdnsConfig,
    files: &Files,
    dns: &MockDns,
    force: bool,
) -> Result<DdnsSyncResult> {
    reconcile_with_address(
        config,
        &files.state(),
        force,
        &dns.endpoint,
        Some("2001:db8:1:2::1".parse().unwrap()),
    )
    .await
}

#[tokio::test]
async fn creates_updates_and_deletes_only_configured_default_aaaa() {
    let files = Files::new();
    let mut txt = record(4, "_acme-challenge.phone");
    txt["Type"] = json!("TXT");
    let mut a = record(5, "phone");
    a["Type"] = json!("A");
    let mut overseas = record(6, "phone");
    overseas["Line"] = json!("海外");
    let untouched = vec![
        record(2, "unmanaged"),
        record(3, "unmanaged"),
        txt,
        a,
        overseas,
    ];
    let mut records = untouched.clone();
    records.push(record(1, "phone"));
    let dns = MockDns::new(records).await;
    let current = config(&["phone", "tv"]);
    save_config(&files.config(), &current).unwrap();
    let result = sync(&current, &files, &dns, false).await.unwrap();
    assert_eq!((result.created, result.changed, result.deleted), (1, 2, 0));
    assert_eq!(
        dns.actions(),
        ["DescribeRecordList", "ModifyRecord", "CreateRecord"]
    );
    let mut store = DdnsConfigStore::load(files.config()).unwrap();
    store.update(update(&current, &["tv"])).unwrap();
    let next = load_config(&files.config()).unwrap();
    assert_eq!(next.pending_deletions.len(), 1);
    assert_eq!(sync(&next, &files, &dns, false).await.unwrap().deleted, 1);
    for record in &untouched {
        assert!(dns.cloud.lock().unwrap().records.contains(record));
    }
    // A completed deletion must not delete a later record made outside this Hub.
    dns.cloud.lock().unwrap().records.push(record(50, "phone"));
    assert_eq!(sync(&next, &files, &dns, true).await.unwrap().changed, 0);
    assert!(
        dns.cloud
            .lock()
            .unwrap()
            .records
            .contains(&record(50, "phone"))
    );
    store.update(update(&next, &["tv"])).unwrap();
    assert!(
        load_config(&files.config())
            .unwrap()
            .pending_deletions
            .is_empty()
    );
}

#[tokio::test]
async fn partial_failure_survives_restart_and_does_not_create_duplicates() {
    let files = Files::new();
    let current = config(&["old-a", "old-b"]);
    let next = current.apply_update(update(&current, &["new"])).unwrap();
    save_config(&files.config(), &next).unwrap();
    let dns = MockDns::new(vec![record(1, "old-a"), record(2, "old-b")]).await;
    dns.fail("DeleteRecord", 2);
    assert!(sync(&next, &files, &dns, false).await.is_err());
    assert_eq!(load_state(&files.state()).last_verified_revision, 0);
    let reloaded = load_config(&files.config()).unwrap();
    let result = sync(&reloaded, &files, &dns, false).await.unwrap();
    assert_eq!((result.created, result.deleted), (0, 1));
    assert_eq!(
        load_state(&files.state()).last_verified_revision,
        next.revision
    );
    let cloud = dns.cloud.lock().unwrap();
    assert_eq!(cloud.records.len(), 1);
    assert_eq!(cloud.records[0]["Name"], "new");
    assert_eq!(
        cloud
            .calls
            .iter()
            .filter(|(action, _)| action == "CreateRecord")
            .count(),
        1
    );
}

#[tokio::test]
async fn rename_keeps_old_record_when_creation_fails() {
    let files = Files::new();
    let current = config(&["old"]);
    let next = current.apply_update(update(&current, &["new"])).unwrap();
    let dns = MockDns::new(vec![record(1, "old")]).await;
    dns.fail("CreateRecord", 1);
    assert!(sync(&next, &files, &dns, true).await.is_err());
    assert_eq!(dns.actions(), ["DescribeRecordList", "CreateRecord"]);
    assert_eq!(dns.cloud.lock().unwrap().records, [record(1, "old")]);
    let result = sync(&next, &files, &dns, false).await.unwrap();
    assert_eq!((result.created, result.deleted), (1, 1));
}

#[tokio::test]
async fn duplicate_affected_record_blocks_all_writes() {
    let files = Files::new();
    let current = config(&["missing", "duplicate"]);
    let dns = MockDns::new(vec![record(1, "duplicate"), record(2, "duplicate")]).await;
    assert!(
        sync(&current, &files, &dns, true)
            .await
            .unwrap_err()
            .to_string()
            .contains("多条")
    );
    assert_eq!(dns.actions(), ["DescribeRecordList"]);
    let deletion = current
        .apply_update(update(&current, &["missing"]))
        .unwrap();
    assert!(sync(&deletion, &files, &dns, true).await.is_err());
    assert_eq!(dns.actions(), ["DescribeRecordList", "DescribeRecordList"]);
}

#[tokio::test]
async fn deletes_last_record_without_a_global_ipv6_and_accepts_missing_record() {
    let files = Files::new();
    let current = config(&["last", "already-absent"]);
    let next = current.apply_update(update(&current, &[])).unwrap();
    assert!(next.readiness_error().is_none());
    let dns = MockDns::new(vec![record(1, "last")]).await;
    let result = reconcile_with_endpoint(&next, &files.state(), false, &dns.endpoint)
        .await
        .unwrap();
    assert_eq!((result.created, result.deleted), (0, 1));
    assert!(result.stable_ipv6.is_empty());
    assert!(dns.cloud.lock().unwrap().records.is_empty());
}

#[tokio::test]
async fn query_failure_preserves_pending_deletions_and_success_state() {
    let files = Files::new();
    let current = config(&["old"]);
    let next = current.apply_update(update(&current, &["new"])).unwrap();
    save_config(&files.config(), &next).unwrap();
    let dns = MockDns::new(vec![record(1, "old")]).await;
    dns.fail("DescribeRecordList", 1);
    assert!(sync(&next, &files, &dns, false).await.is_err());
    assert_eq!(dns.actions(), ["DescribeRecordList"]);
    assert!(!files.state().exists());
    assert_eq!(
        load_config(&files.config())
            .unwrap()
            .pending_deletions
            .len(),
        1
    );
}

#[test]
fn readding_name_cancels_pending_deletion_and_disabled_saves_keep_intent() {
    let current = config(&["phone"]);
    let mut removal = update(&current, &[]);
    removal.enabled = false;
    let removed = current.apply_update(removal).unwrap();
    assert!(!removed.enabled);
    assert_eq!(removed.pending_deletions.len(), 1);
    let mut store_update = update(&removed, &[]);
    store_update.clear_secret = true;
    let cleared = removed.apply_update(store_update).unwrap();
    assert!(cleared.secret_key.is_empty());
    assert_eq!(cleared.pending_deletions.len(), 1);
    let restored = removed.apply_update(update(&removed, &["phone"])).unwrap();
    assert!(restored.pending_deletions.is_empty());
    let removed_again = restored.apply_update(update(&restored, &[])).unwrap();
    assert_eq!(
        removed_again.pending_deletions[0].revision,
        removed_again.revision
    );
    assert!(
        !serde_json::to_string(&removed_again.public())
            .unwrap()
            .contains("pending_deletions")
    );
}

#[tokio::test]
async fn domain_change_creates_in_new_zone_and_deletes_from_old_zone() {
    let files = Files::new();
    let current = config(&["phone"]);
    let mut changed = update(&current, &["phone"]);
    changed.domain = "new.example.test".to_owned();
    let next = current.apply_update(changed).unwrap();
    let dns = MockDns::new(vec![record(1, "phone")]).await;
    let result = sync(&next, &files, &dns, true).await.unwrap();
    assert_eq!((result.created, result.deleted), (1, 1));
    let cloud = dns.cloud.lock().unwrap();
    assert_eq!(cloud.records.len(), 1);
    assert_eq!(cloud.records[0]["Domain"], "new.example.test");
}
