use super::*;
use std::collections::BTreeSet;

const SCHEMA: &str = include_str!("../../docs/remote-control-openapi.yaml");
const GUIDE: &str = include_str!("../../docs/remote-control-ai-guide.md");
const ROOM_PREFIX: &str = "/rooms/{roomId}";

pub(super) struct Contract(Value);

impl Contract {
    pub(super) fn load() -> Result<Self> {
        let document: Value = serde_yaml_ng::from_str(SCHEMA).context("parse relay OpenAPI")?;
        ensure!(document["paths"].is_object(), "relay OpenAPI paths missing");
        for (path, item) in document["paths"].as_object().unwrap() {
            if let Some(capability) = item.get("x-relay-capability") {
                ensure!(
                    path.starts_with(&format!("{ROOM_PREFIX}/"))
                        && matches!(
                            capability.as_str(),
                            Some("always" | "tap" | "swipe" | "global" | "snapshot" | "video" | "audio" | "video-clock" | "media-moq" | "media-datagram" | "drag-datagram" | "evaluation")
                        ),
                    "invalid relay capability on {path}"
                );
            }
        }
        Ok(Self(document))
    }

    fn for_room(&self, status: &Value) -> Value {
        let mut document = self.0.clone();
        document["info"]["title"] = "Camera Hub 房间 AI 控制接口".into();
        document["servers"] = json!([{
            "url": status["apiBase"],
            "description": "相对于获取本文档时使用的 Hub HTTPS 源站；所有请求携带房间 Bearer 令牌"
        }]);
        let paths = self.0["paths"]
            .as_object()
            .unwrap()
            .iter()
            .filter_map(|(path, item)| {
                let enabled = match item["x-relay-capability"].as_str()? {
                    "always" => true,
                    "tap" => status["tapSupported"] == true,
                    "swipe" => status["swipeSupported"] == true,
                    "global" => status["globalActionsSupported"] == true,
                    "snapshot" => status["snapshotSupported"] == true,
                    "video" => status["videoSupported"] == true && status["evaluation"] != true,
                    "video-clock" => status["videoClockSupported"] == true,
                    "evaluation" => status["evaluation"] == true,
                    "media-moq" => status["mediaMoqSupported"] == true && status["evaluation"] != true,
                    "media-datagram" => status["mediaDatagramSupported"] == true,
                    "drag-datagram" => status["dragDatagramSupported"] == true,
                    "audio" => status["audioSupported"] == true && status["evaluation"] != true,
                    _ => false,
                };
                if !enabled {
                    return None;
                }
                let mut item = item.clone();
                item.as_object_mut().unwrap().remove("parameters");
                Some((path.strip_prefix(ROOM_PREFIX).unwrap().to_owned(), item))
            })
            .collect::<serde_json::Map<_, _>>();
        document["paths"] = Value::Object(paths);
        // Keep only schemas/responses actually reachable from the selected paths.
        // The administrator operations and their cookie scheme never reach this document.
        let mut refs = BTreeSet::new();
        collect_refs(&document["paths"], &mut refs);
        let mut components = json!({
            "securitySchemes": {"roomController": self.0["components"]["securitySchemes"]["roomController"]}
        });
        let mut pending = refs.iter().cloned().collect::<Vec<_>>();
        while let Some(reference) = pending.pop() {
            let Some(target) = self.0.pointer(reference.trim_start_matches('#')) else {
                continue;
            };
            let parts = reference.split('/').collect::<Vec<_>>();
            if parts.len() != 4 || parts[1] != "components" {
                continue;
            }
            components[parts[2]][parts[3]] = target.clone();
            let mut children = BTreeSet::new();
            collect_refs(target, &mut children);
            for child in children {
                if refs.insert(child.clone()) {
                    pending.push(child);
                }
            }
        }
        document["components"] = components;
        let mut context = status.clone();
        context["observedAt"] = chrono::Utc::now().to_rfc3339().into();
        context["permissionState"] = "unknown".into();
        context["deviceVersion"] = Value::Null;
        context["capabilityMeaning"] =
            "本次设备连接声明的协议能力；系统权限与采集是否可用以实际请求结果为准。".into();
        document["x-room-context"] = context;
        document
    }
}

fn collect_refs(value: &Value, refs: &mut BTreeSet<String>) {
    match value {
        Value::Object(object) => {
            if let Some(reference) = object.get("$ref").and_then(Value::as_str) {
                refs.insert(reference.to_owned());
            }
            for child in object.values() {
                collect_refs(child, refs);
            }
        }
        Value::Array(array) => {
            for child in array {
                collect_refs(child, refs);
            }
        }
        _ => {}
    }
}

fn room_document(
    service: &RemoteControlService,
    id: &str,
    headers: &HeaderMap,
) -> Result<Value, ApiError> {
    let status = {
        let registry = service.registry.lock().unwrap();
        let room = authorized_room(&registry.rooms, id, headers)?;
        json!(room.status(id))
    };
    Ok(service.contract.for_room(&status))
}

fn render(document: &Value) -> String {
    let context = &document["x-room-context"];
    let state = if context["connected"] == true {
        "设备已连接。下表按本次连接声明的能力生成，执行前仍需检查状态与实际请求结果。"
    } else {
        "设备离线。接入说明仍可读取；截图、动作和媒体接口暂不列出。上线后重新获取本指南及 OpenAPI。"
    };
    let operations = document["paths"]
        .as_object()
        .unwrap()
        .iter()
        .flat_map(|(path, item)| {
            ["get", "post"].into_iter().filter_map(move |method| {
                let operation = item.get(method)?;
                Some(format!(
                    "| {} | `{path}` | `{}` |\n",
                    method.to_uppercase(),
                    operation["operationId"].as_str().unwrap_or("")
                ))
            })
        })
        .collect::<String>();
    GUIDE
        .replace("{{API_BASE}}", context["apiBase"].as_str().unwrap())
        .replace("{{OPERATIONS}}", &operations)
        .replace("{{STATE}}", state)
        .replace(
            "{{CONTEXT}}",
            &serde_json::to_string_pretty(context).unwrap(),
        )
}

pub(super) async fn markdown(
    State(service): State<Arc<RemoteControlService>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let document = room_document(&service, &id, &headers)?;
    Ok((
        [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
        render(&document),
    ))
}

pub(super) async fn yaml(
    State(service): State<Arc<RemoteControlService>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let document = room_document(&service, &id, &headers)?;
    let body = serde_yaml_ng::to_string(&document)
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "contract_render_failed"))?;
    Ok((
        [(header::CONTENT_TYPE, "application/yaml; charset=utf-8")],
        body,
    ))
}

pub(super) async fn json(
    State(service): State<Arc<RemoteControlService>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(room_document(&service, &id, &headers)?))
}
