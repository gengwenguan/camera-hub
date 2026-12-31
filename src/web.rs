use axum::http::header::{
    ACCEPT_ENCODING, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_TYPE, ETAG, IF_NONE_MATCH, VARY,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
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
const PHONE_CONTROL_MANIFEST: &str = include_str!("../web/phone-control.webmanifest");
const PHONE_STREAM: &str = include_str!("../web/phone-stream.js");
const RELAY_MOQ: &[u8] = include_bytes!("../web/generated/relay-moq.js");
const RELAY_MOQ_GZIP: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/relay-moq.js.gz"));
const RELAY_MOQ_ETAG: &str = env!("RELAY_MOQ_ETAG");

pub async fn phone_control() -> impl IntoResponse {
    ([(CACHE_CONTROL, "no-store")], Html(PHONE_CONTROL))
}

pub async fn phone_control_app() -> Response {
    static_response("application/javascript; charset=utf-8", PHONE_CONTROL_APP)
}

pub async fn phone_control_style() -> Response {
    static_response("text/css; charset=utf-8", PHONE_CONTROL_STYLE)
}

pub async fn phone_control_manifest() -> Response {
    static_response(
        "application/manifest+json; charset=utf-8",
        PHONE_CONTROL_MANIFEST,
    )
}

pub async fn phone_stream() -> Response {
    static_response("application/javascript; charset=utf-8", PHONE_STREAM)
}

pub async fn relay_moq(headers: HeaderMap) -> Response {
    let Some(gzip) = prefer_gzip(&headers) else {
        return (StatusCode::NOT_ACCEPTABLE, [(VARY, "Accept-Encoding")]).into_response();
    };
    let cache = [
        (CACHE_CONTROL, "public, no-cache"),
        (ETAG, RELAY_MOQ_ETAG),
        (VARY, "Accept-Encoding"),
    ];
    // The two encodings share a weak validator for the same JavaScript source.
    if header_values(&headers, IF_NONE_MATCH).any(|value| {
        value.trim() == "*"
            || value
                .split(',')
                .map(str::trim)
                .any(|tag| tag == RELAY_MOQ_ETAG || tag == RELAY_MOQ_ETAG.trim_start_matches("W/"))
    }) {
        return (StatusCode::NOT_MODIFIED, cache).into_response();
    }
    let body = if gzip { RELAY_MOQ_GZIP } else { RELAY_MOQ };
    let mut response = (
        cache,
        [(CONTENT_TYPE, "application/javascript; charset=utf-8")],
        body,
    )
        .into_response();
    if gzip {
        response
            .headers_mut()
            .insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    response
}

fn header_values(headers: &HeaderMap, name: HeaderName) -> impl Iterator<Item = &str> {
    headers
        .get_all(name)
        .into_iter()
        .filter_map(|v| v.to_str().ok())
}

// Select between the two embedded representations. Identity is the fallback
// unless the client excludes it explicitly or with *;q=0.
fn prefer_gzip(headers: &HeaderMap) -> Option<bool> {
    let (mut gzip, mut identity, mut wildcard) = (None, None, None);
    for item in header_values(headers, ACCEPT_ENCODING)
        .flat_map(|v| v.split(','))
        .map(str::trim)
    {
        let (name, weight) = match item.split_once(';') {
            Some((name, param)) => {
                let q = param
                    .trim()
                    .split_once('=')
                    .filter(|(key, _)| key.trim().eq_ignore_ascii_case("q"))
                    .and_then(|(_, value)| value.trim().parse::<f32>().ok())
                    .filter(|n| (0.0..=1.0).contains(n))
                    .unwrap_or(0.0);
                (name.trim(), q)
            }
            None => (item, 1.0),
        };
        if name.eq_ignore_ascii_case("gzip") {
            gzip = Some(weight);
        } else if name.eq_ignore_ascii_case("identity") {
            identity = Some(weight);
        } else if name == "*" {
            wildcard = Some(weight);
        }
    }
    let gzip = gzip.or(wildcard).unwrap_or(0.0);
    if gzip > 0.0 && identity.is_none_or(|q| gzip >= q) {
        Some(true)
    } else {
        let identity_ok = identity.map_or(wildcard != Some(0.0), |q| q > 0.0);
        identity_ok.then_some(false)
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use flate2::read::GzDecoder;
    use std::io::Read;

    #[tokio::test]
    async fn relay_module_is_byte_identical_after_gzip_and_revalidates_by_content() {
        let mut headers = HeaderMap::new();
        headers.insert(
            ACCEPT_ENCODING,
            HeaderValue::from_static("gzip, deflate, br"),
        );
        let compressed = relay_moq(headers.clone()).await;
        assert_eq!(compressed.status(), StatusCode::OK);
        assert_eq!(compressed.headers()[CONTENT_ENCODING], "gzip");
        assert_eq!(compressed.headers()[VARY], "Accept-Encoding");
        let tag = compressed.headers()[ETAG].clone();
        let wire = to_bytes(compressed.into_body(), RELAY_MOQ.len())
            .await
            .unwrap();
        let mut decoded = Vec::new();
        GzDecoder::new(wire.as_ref())
            .read_to_end(&mut decoded)
            .unwrap();
        assert_eq!(decoded.as_slice(), RELAY_MOQ);

        headers.insert(IF_NONE_MATCH, tag.clone());
        let cached = relay_moq(headers.clone()).await;
        assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(cached.headers()[ETAG], tag);
        assert_eq!(cached.headers()[VARY], "Accept-Encoding");
        assert!(to_bytes(cached.into_body(), 0).await.unwrap().is_empty());

        headers.insert(
            IF_NONE_MATCH,
            HeaderValue::from_static("W/\"previous,*,module\""),
        );
        headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("br, gzip;q=0"));
        let updated = relay_moq(headers).await;
        assert_eq!(updated.status(), StatusCode::OK);
        assert!(!updated.headers().contains_key(CONTENT_ENCODING));
        assert_eq!(
            to_bytes(updated.into_body(), RELAY_MOQ.len())
                .await
                .unwrap(),
            RELAY_MOQ
        );
    }

    #[test]
    fn module_honors_encoding_preferences_and_exclusions() {
        assert_eq!(prefer_gzip(&HeaderMap::new()), Some(false));
        for (offer, expected) in [
            ("br, GZip", Some(true)),
            ("gzip;q=0.2, identity;q=0.8", Some(false)),
            ("*;q=1, gzip;q=0", Some(false)),
            ("identity;q=0, *;q=0.5", Some(true)),
            ("gzip;q=0, identity;q=0", None),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(ACCEPT_ENCODING, HeaderValue::from_static(offer));
            assert_eq!(prefer_gzip(&headers), expected, "{offer}");
        }
    }
}
