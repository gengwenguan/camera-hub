use axum::http::HeaderValue;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::response::{Html, IntoResponse, Response};

const INDEX: &str = include_str!("../web/index.html");
const APP: &str = include_str!("../web/app.js");
const FLV_PLAYER: &str = include_str!("../web/generated/flv-player.js");
const MOQ_PLAYER: &str = include_str!("../web/generated/moq-player.js");
const EVALUATION: &str = include_str!("../web/generated/evaluation.js");
const STYLE: &str = include_str!("../web/style.css");
const ICON_SVG: &str = include_str!("../web/favicon.svg");
const VOICE_STUDIO: &str = include_str!("../web/voice-studio.html");
const VOICE_STUDIO_APP: &str = include_str!("../web/voice-studio.js");
const VOICE_STUDIO_STYLE: &str = include_str!("../web/voice-studio.css");
const PHONE_CONTROL: &str = include_str!("../web/phone-control.html");
const PHONE_CONTROL_APP: &str = include_str!("../web/phone-control.js");
const PHONE_CONTROL_STYLE: &str = include_str!("../web/phone-control.css");
const PHONE_STREAM: &str = include_str!("../web/phone-stream.js");
const RELAY_MOQ: &str = include_str!("../web/generated/relay-moq.js");

pub async fn phone_control() -> impl IntoResponse {
    ([(CACHE_CONTROL, "no-store")], Html(PHONE_CONTROL))
}

pub async fn phone_control_app() -> Response {
    static_response("application/javascript; charset=utf-8", PHONE_CONTROL_APP)
}

pub async fn phone_evaluation() -> impl IntoResponse {
    ([(CACHE_CONTROL, "no-store")], Html(include_str!("../web/phone-evaluation.html")))
}
pub async fn phone_evaluation_app() -> Response {
    static_response("application/javascript; charset=utf-8", include_str!("../web/phone-evaluation.js"))
}

pub async fn phone_control_style() -> Response {
    static_response("text/css; charset=utf-8", PHONE_CONTROL_STYLE)
}

pub async fn phone_stream() -> Response {
    static_response("application/javascript; charset=utf-8", PHONE_STREAM)
}

pub async fn relay_moq() -> Response {
    static_response("application/javascript; charset=utf-8", RELAY_MOQ)
}

pub async fn index() -> impl IntoResponse {
    (
        [(CACHE_CONTROL, HeaderValue::from_static("no-cache"))],
        Html(INDEX),
    )
}

pub async fn app() -> Response {
    static_response("application/javascript; charset=utf-8", APP)
}

pub async fn flv_player() -> Response {
    static_response("application/javascript; charset=utf-8", FLV_PLAYER)
}

pub async fn moq_player() -> Response {
    static_response("application/javascript; charset=utf-8", MOQ_PLAYER)
}

pub async fn evaluation() -> Response {
    static_response("application/javascript; charset=utf-8", EVALUATION)
}

pub async fn style() -> Response {
    static_response("text/css; charset=utf-8", STYLE)
}

pub async fn favicon() -> Response {
    static_response("image/svg+xml", ICON_SVG)
}

pub async fn voice_studio() -> impl IntoResponse {
    (
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Html(VOICE_STUDIO),
    )
}

pub async fn voice_studio_app() -> Response {
    static_response("application/javascript; charset=utf-8", VOICE_STUDIO_APP)
}

pub async fn voice_studio_style() -> Response {
    static_response("text/css; charset=utf-8", VOICE_STUDIO_STYLE)
}

fn static_response(content_type: &'static str, body: &'static str) -> Response {
    (
        [
            (CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (CACHE_CONTROL, HeaderValue::from_static("no-cache")),
        ],
        body,
    )
        .into_response()
}
