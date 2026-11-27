//! Sample origin used by Docker Compose and the benchmark harness.

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use anyhow::Result;
use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::{Query, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get, post},
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD},
};
use prometheus::{Encoder, HistogramOpts, HistogramVec, IntCounter, Registry, TextEncoder};
use serde_json::{Value, json};

static USERS: LazyLock<Bytes> = LazyLock::new(|| {
    let users: Value = serde_json::from_str(include_str!("../../mocks/users.json"))
        .expect("embedded mock user fixture is JSON");
    users.to_string().into()
});

struct Metrics {
    registry: Registry,
    requests: IntCounter,
    responses: IntCounter,
    durations: HistogramVec,
}

impl Metrics {
    fn new() -> prometheus::Result<Self> {
        let registry = Registry::new();
        let requests = IntCounter::new("http_requests_total", "Requests to the mock origin")?;
        let responses = IntCounter::new("http_responses_total", "Responses from the mock origin")?;
        let durations = HistogramVec::new(
            HistogramOpts::new(
                "http_responses_duration",
                "Response durations in milliseconds",
            ),
            &["statusCode"],
        )?;
        registry.register(Box::new(requests.clone()))?;
        registry.register(Box::new(responses.clone()))?;
        registry.register(Box::new(durations.clone()))?;
        Ok(Self {
            registry,
            requests,
            responses,
            durations,
        })
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let port = std::env::var("SPEEDIS_MOCK_PORT")
        .ok()
        .map(|port| port.parse())
        .transpose()?
        .unwrap_or(3030);
    let ip = std::env::var("SPEEDIS_MOCK_BIND")
        .unwrap_or_else(|_| "::".to_owned())
        .parse()?;
    let addr = SocketAddr::new(ip, port);
    let metrics = Arc::new(Metrics::new()?);
    let app = Router::new()
        .route("/metrics", get(scrape))
        .route("/mocks/public/items/{id}", any(handle))
        .route("/mocks/public/status/{status}/{id}", any(handle))
        .route("/mocks/public/users/{*path}", any(handle))
        .route("/mocks/public/soap/{*path}", post(handle))
        .route("/mocks/private/items/{id}", any(handle))
        .route("/mocks/private/status/{status}/{id}", any(handle))
        .with_state(metrics);
    if std::env::var("SPEEDIS_MOCK_HTTP").as_deref() == Ok("1") {
        axum::serve(tokio::net::TcpListener::bind(addr).await?, app).await?;
    } else {
        let cert = std::env::var("SPEEDIS_MOCK_CERT")
            .unwrap_or_else(|_| "mocks/certs/mocks.crt".to_owned());
        let key = std::env::var("SPEEDIS_MOCK_KEY")
            .unwrap_or_else(|_| "mocks/certs/mocks.key".to_owned());
        let tls = axum_server::tls_rustls::RustlsConfig::from_pem_file(cert, key).await?;
        axum_server::bind_rustls(addr, tls)
            .serve(app.into_make_service())
            .await?;
    }
    Ok(())
}

async fn scrape(State(metrics): State<Arc<Metrics>>) -> Response {
    let encoder = TextEncoder::new();
    let mut bytes = Vec::new();
    match encoder.encode(&metrics.registry.gather(), &mut bytes) {
        Ok(()) => (
            [(
                header::CONTENT_TYPE,
                "text/plain; version=0.0.4; charset=utf-8",
            )],
            bytes,
        )
            .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn handle(
    State(metrics): State<Arc<Metrics>>,
    Query(query): Query<HashMap<String, String>>,
    request: Request,
) -> Response {
    let start = Instant::now();
    metrics.requests.inc();
    let (parts, body) = request.into_parts();
    let mut path = parts.uri.path().split('/').skip(2);
    let private = path.next() == Some("private");
    let kind = path.next().unwrap_or_default();
    let first = path.next().unwrap_or_default();
    let id = if kind == "status" {
        path.next().unwrap_or_default()
    } else {
        first
    };
    let user = if private {
        match mock_identity(&parts.headers) {
            Some(user) => Some(user),
            None => {
                return finish(
                    &metrics,
                    start,
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({
                            "error": "invalid_authorization",
                            "error_description": "A valid Basic or Bearer identity is required"
                        })),
                    )
                        .into_response(),
                    &parts.method,
                );
            }
        }
    } else {
        None
    };

    if let Some(delay) = query
        .get("delay")
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|delay| *delay > 0)
    {
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }

    let echo = |response: &mut Response| {
        if let Some(value) = query.get("cc").and_then(|value| value.parse().ok()) {
            response.headers_mut().insert(header::CACHE_CONTROL, value);
        }
        if let Some(value) = query.get("vary").and_then(|value| value.parse().ok()) {
            response.headers_mut().insert(header::VARY, value);
        }
        if matches!(kind, "items" | "status")
            && let Ok(value) = format!("W/\"{id}\"").parse()
        {
            response.headers_mut().insert(header::ETAG, value);
        }
        for name in [
            "x-mocks-custom-header-1",
            "x-mocks-custom-header-2",
            "x-mocks-custom-header-3",
        ] {
            response
                .headers_mut()
                .insert(name, HeaderValue::from_static(name));
        }
        for (name, value) in &parts.headers {
            if let Some(name) = name.as_str().strip_prefix("x-mocks-")
                && let Ok(name) = HeaderName::from_bytes(name.as_bytes())
            {
                response.headers_mut().insert(name, value.clone());
            }
        }
        if let Ok(date) = httpdate::fmt_http_date(std::time::SystemTime::now()).parse() {
            response.headers_mut().insert(header::LAST_MODIFIED, date);
        }
    };

    let mut response = match kind {
        "items" => {
            let mut item = json!({ "id": id, "name": format!("Item {id}") });
            include_user(&mut item, user);
            Json(item).into_response()
        }
        "status" => {
            let status = first
                .parse::<u16>()
                .ok()
                .filter(|status| (200..=599).contains(status))
                .and_then(|status| StatusCode::from_u16(status).ok());
            match status {
                Some(status) => {
                    let code = status.as_u16();
                    let mut body = match code {
                        200..=299 => json!({"id": id, "statusCode": code, "message": format!("Success response with status {code}")}),
                        400..=499 => json!({"error": format!("error_{code}"), "error_description": format!("Client error with status {code}"), "statusCode": code}),
                        500..=599 => json!({"error": format!("error_{code}"), "error_description": format!("Server error with status {code}"), "statusCode": code}),
                        _ => json!({"statusCode": code, "message": format!("Response with status {code}")}),
                    };
                    include_user(&mut body, user);
                    (status, Json(body)).into_response()
                }
                None => (StatusCode::BAD_REQUEST, Json(json!({
                    "error": "invalid_status_code", "error_description": "Status code must be between 200 and 599"
                }))).into_response(),
            }
        }
        "users" => ([(header::CONTENT_TYPE, "application/json")], USERS.clone()).into_response(),
        "soap" => match to_bytes(body, 1_048_576).await {
            Ok(body) if !body.is_empty() => {
                let content_type = parts
                    .headers
                    .get(header::CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.split(';').next())
                    .unwrap_or("text/xml")
                    .trim();
                ([(header::CONTENT_TYPE, content_type)], body).into_response()
            }
            Ok(_) => (
                StatusCode::BAD_REQUEST,
                [(header::CONTENT_TYPE, "application/xml")],
                "<error>Empty body</error>",
            )
                .into_response(),
            Err(_) => StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        },
        _ => StatusCode::NOT_FOUND.into_response(),
    };
    echo(&mut response);
    finish(&metrics, start, response, &parts.method)
}

fn include_user(value: &mut Value, user: Option<(&'static str, String)>) {
    if let Some((scheme, id)) = user {
        value["user_id"] = Value::String(id);
        value["auth_scheme"] = Value::String(scheme.to_owned());
    }
}

fn mock_identity(headers: &HeaderMap) -> Option<(&'static str, String)> {
    let (scheme, credentials) = headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .split_once(' ')?;
    match scheme {
        "Basic" => {
            let bytes = STANDARD
                .decode(credentials)
                .or_else(|_| STANDARD_NO_PAD.decode(credentials))
                .ok()?;
            let text = std::str::from_utf8(&bytes).ok()?;
            let name = text.split(':').next().filter(|name| !name.is_empty())?;
            Some(("Basic", name.to_owned()))
        }
        "Bearer" => {
            let parts: Vec<_> = credentials.split('.').collect();
            if parts.len() != 3 {
                return None;
            }
            let payload: Value =
                serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).ok()?).ok()?;
            Some(("Bearer", payload["sub"].as_str()?.to_owned()))
        }
        _ => None,
    }
}

fn finish(metrics: &Metrics, start: Instant, mut response: Response, method: &Method) -> Response {
    metrics.responses.inc();
    metrics
        .durations
        .with_label_values(&[response.status().as_str()])
        .observe(start.elapsed().as_secs_f64() * 1000.);
    if method == Method::HEAD
        || matches!(
            response.status(),
            StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED
        )
    {
        *response.body_mut() = Body::empty();
    }
    response
}
