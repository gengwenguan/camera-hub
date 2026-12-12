use super::*;
use axum::http::HeaderValue;
use moq_net_v22::broadcast;

pub(super) const TRACK: &str = "screenshots";
pub(super) const MAX_JPEG: u64 = 2 * 1024 * 1024;
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(5);
const BAD_FRAME: ApiError = ApiError(StatusCode::BAD_GATEWAY, "invalid_snapshot");
const CHANGED: ApiError = ApiError(StatusCode::CONFLICT, "device_connection_changed");

/// The command sequence is also the key of the immutable JPEG group to FETCH.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Reply {
    pub seq: u64,
    instance_id: String,
    http_status: u16,
    body: Value,
}

pub(super) type Request = oneshot::Sender<Reply>;

pub(super) struct Snapshots {
    pub device: broadcast::Consumer,
    pub requests: mpsc::Sender<Request>,
    pub slot: Semaphore,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct FrameRef {
    instance_id: String,
    frame_id: String,
    screen_epoch: String,
}

pub(super) async fn latest(
    State(service): State<Arc<RemoteControlService>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    method: axum::http::Method,
) -> Result<Response, ApiError> {
    let (link, mut closing) = {
        let registry = service.registry.lock().unwrap();
        let room = authorized_room(&registry.rooms, &id, &headers)?;
        let link = room.link.as_ref().ok_or(OFFLINE)?;
        (link.clone(), link.close.subscribe())
    };
    let snapshots = link.snapshots.as_ref().ok_or(ApiError(
        StatusCode::NOT_IMPLEMENTED,
        "snapshot_not_supported",
    ))?;
    // Axum also dispatches HEAD to GET handlers. A probe must not take a screenshot.
    if method == axum::http::Method::HEAD {
        return Ok(([(header::CONTENT_TYPE, "image/jpeg")], ()).into_response());
    }
    let _slot = snapshots
        .slot
        .try_acquire()
        .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS, "snapshot_busy"))?;
    let response = tokio::select! {
        biased;
        _ = closing.changed() => return Err(CHANGED),
        result = tokio::time::timeout(SNAPSHOT_TIMEOUT, capture(snapshots, &link.instance)) => {
            result.map_err(|_| ApiError(StatusCode::GATEWAY_TIMEOUT, "snapshot_timeout"))?
        }
    };
    // Revocation or replacement can race even an immediately cached FETCH.
    let registry = service.registry.lock().unwrap();
    if registry
        .rooms
        .get(&id)
        .and_then(|r| r.link.as_ref())
        .is_none_or(|current| !Arc::ptr_eq(current, &link))
    {
        return Err(CHANGED);
    }
    response
}

async fn capture(snapshots: &Snapshots, instance: &str) -> Result<Response, ApiError> {
    let (reply, received) = oneshot::channel();
    snapshots
        .requests
        .try_send(reply)
        .map_err(|error| match error {
            mpsc::error::TrySendError::Closed(_) => CHANGED,
            mpsc::error::TrySendError::Full(_) => {
                ApiError(StatusCode::TOO_MANY_REQUESTS, "snapshot_busy")
            }
        })?;
    let reply = received.await.map_err(|_| CHANGED)?;
    let status = StatusCode::from_u16(reply.http_status).map_err(|_| BAD_FRAME)?;
    if reply.instance_id != instance || !reply.body.is_object() {
        return Err(BAD_FRAME);
    }
    if status.is_client_error() || status.is_server_error() {
        return Ok((status, Json(reply.body)).into_response());
    }
    let size = reply
        .body
        .pointer("/image/bytes")
        .and_then(Value::as_u64)
        .filter(|n| (4..=MAX_JPEG).contains(n))
        .ok_or(BAD_FRAME)?;
    let meta: FrameRef = serde_json::from_value(reply.body).map_err(|_| BAD_FRAME)?;
    if status != StatusCode::OK
        || meta.instance_id != instance
        || !decimal_id(&meta.frame_id)
        || !decimal_id(&meta.screen_epoch)
    {
        return Err(BAD_FRAME);
    }

    let track = snapshots.device.track(TRACK).map_err(|_| BAD_FRAME)?;
    let mut group = track
        .fetch_group(reply.seq, None)
        .await
        .map_err(|_| BAD_FRAME)?;
    let mut frame = group
        .next_frame()
        .await
        .map_err(|_| BAD_FRAME)?
        .ok_or(BAD_FRAME)?;
    if group.start != reply.seq || frame.size != size {
        return Err(BAD_FRAME);
    }
    let jpeg = frame.read_all().await.map_err(|_| BAD_FRAME)?;
    if !jpeg.starts_with(&[0xff, 0xd8]) || !jpeg.ends_with(&[0xff, 0xd9]) {
        return Err(BAD_FRAME);
    }
    let metadata = serde_json::to_string(&meta).map_err(|_| BAD_FRAME)?;
    let mut response = (
        [
            (header::CONTENT_TYPE, "image/jpeg"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        jpeg,
    )
        .into_response();
    for (key, value) in [
        ("x-frame-id", meta.frame_id.as_str()),
        ("x-screen-epoch", meta.screen_epoch.as_str()),
        ("x-frame-metadata", metadata.as_str()),
    ] {
        response
            .headers_mut()
            .insert(key, HeaderValue::from_str(value).map_err(|_| BAD_FRAME)?);
    }
    Ok(response)
}

fn decimal_id(value: &str) -> bool {
    (1..=19).contains(&value.len())
        && value.bytes().all(|b| b.is_ascii_digit())
        && value.parse::<i64>().is_ok()
}
