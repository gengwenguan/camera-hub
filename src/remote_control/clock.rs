use super::*;

pub(super) const INTERVAL: Duration = Duration::from_secs(2);
const TIMEOUT: Duration = Duration::from_secs(1);
pub(super) const SKIPPED: ApiError = ApiError(StatusCode::TOO_MANY_REQUESTS, "clock_busy");
const CHANGED: ApiError = ApiError(StatusCode::CONFLICT, "device_connection_changed");
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

pub(super) struct Probes {
    pub requests: mpsc::Sender<Request>,
    pub slot: Semaphore,
}

pub(super) type Request = oneshot::Sender<Result<Sample, ApiError>>;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Sample {
    instance_id: String,
    receive_time_us: String,
    send_time_us: String,
}

impl Sample {
    pub(super) fn from_reply(reply: &Value, seq: u64, instance: &str) -> Option<Self> {
        if reply["id"].as_str()? != seq.to_string() || reply["instanceId"].as_str()? != instance {
            return None;
        }
        let receive = reply["receiveTimeUs"].as_str()?;
        let send = reply["sendTimeUs"].as_str()?;
        let parse = |text: &str| {
            text.parse::<u64>()
                .ok()
                .filter(|value| *value <= MAX_SAFE_INTEGER && value.to_string() == text)
        };
        if parse(send)? < parse(receive)? {
            return None;
        }
        Some(Self {
            instance_id: instance.into(),
            receive_time_us: receive.into(),
            send_time_us: send.into(),
        })
    }
}

pub(super) async fn probe(
    State(service): State<Arc<RemoteControlService>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Sample>, ApiError> {
    let (link, mut closing) = {
        let registry = service.registry.lock().unwrap();
        let room = authorized_room(&registry.rooms, &id, &headers)?;
        let link = room.link.as_ref().ok_or(OFFLINE)?;
        (link.clone(), link.close.subscribe())
    };
    let probes = link
        .clock
        .as_ref()
        .ok_or(ApiError(StatusCode::NOT_IMPLEMENTED, "clock_not_supported"))?;
    if link.slot.available_permits() == 0 {
        return Err(SKIPPED);
    }
    let _slot = probes.slot.try_acquire().map_err(|_| SKIPPED)?;
    let (reply, response) = oneshot::channel();
    probes.requests.try_send(reply).map_err(|err| match err {
        mpsc::error::TrySendError::Full(_) => SKIPPED,
        mpsc::error::TrySendError::Closed(_) => CHANGED,
    })?;
    tokio::select! {
        biased;
        _ = closing.wait_for(|closed| *closed) => Err(CHANGED),
        reply = tokio::time::timeout(TIMEOUT, response) => reply
            .map_err(|_| ApiError(StatusCode::GATEWAY_TIMEOUT, "clock_timeout"))?
            .map_err(|_| CHANGED)?
            .map(Json),
    }
}
