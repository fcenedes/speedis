use std::{
    collections::HashSet,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use axum::{
    body::Body,
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::Response,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use serde_json::Value;
use url::Url;

use crate::{
    bff::Bff,
    breaker::{Breaker, Unavailable},
    config::{Phase, Upstream},
    metrics::Metrics,
};

pub(crate) const CACHE_STATUS: &str = "x-speedis-cache-status";

#[derive(Clone)]
pub(crate) struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl Reply {
    pub fn empty(status: StatusCode) -> Self {
        Self {
            status,
            headers: HeaderMap::new(),
            body: Bytes::new(),
        }
    }

    pub fn error(status: StatusCode, expose: bool, msg: &str) -> Self {
        let mut reply = Self::empty(status);
        reply.headers.insert(header::DATE, date_now());
        if expose {
            reply.body = serde_json::json!({ "msg": msg }).to_string().into();
            reply.headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
        }
        reply
    }

    pub fn tag(&mut self, status: &str, hostname: &str) {
        if let Ok(value) = HeaderValue::from_str(&format!("{status} from {hostname}")) {
            self.headers.insert(CACHE_STATUS, value);
        }
    }

    pub fn into_response(mut self, method: &Method) -> Response {
        strip_hop_headers(&mut self.headers);
        if self.status == StatusCode::NO_CONTENT || self.status == StatusCode::NOT_MODIFIED {
            self.headers.remove(header::CONTENT_LENGTH);
            self.body = Bytes::new();
        } else if method == Method::HEAD {
            self.body = Bytes::new();
        }
        let mut response = Response::new(Body::from(self.body));
        *response.status_mut() = self.status;
        *response.headers_mut() = self.headers;
        response
    }
}

#[derive(Clone)]
pub(crate) struct ProxyRequest {
    pub method: Method,
    pub path: String,
    pub headers: HeaderMap,
    pub body: Bytes,
}

pub(crate) struct Origin {
    client: reqwest::Client,
    authority: String,
    forward: HashSet<HeaderName>,
    exclude: HashSet<HeaderName>,
    forward_all: bool,
    exclude_all: bool,
    configured: HeaderMap,
    breaker: Option<Breaker>,
    http2: bool,
}

pub(crate) struct Failure {
    pub status: StatusCode,
    pub retry_after: Option<HeaderValue>,
}

impl Origin {
    pub fn new(options: &Upstream) -> Result<Self> {
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never());
        let mut configured = HeaderMap::new();
        let legacy_insecure = std::env::var("NODE_TLS_REJECT_UNAUTHORIZED").as_deref() == Ok("0");
        let mut connect_timeout = None;
        let mut timeout = options.origin_timeout.filter(|value| *value > 0);
        let http2 = options.http2_options.is_some();
        let authority = if let Some(h2) = &options.http2_options {
            let authority: Url = h2
                .authority
                .parse()
                .context("Invalid HTTP/2 origin authority")?;
            builder = builder.http2_prior_knowledge().danger_accept_invalid_certs(
                legacy_insecure || h2.options["rejectUnauthorized"].as_bool() == Some(false),
            );
            timeout = timeout.or(h2.options["timeout"].as_i64().filter(|value| *value > 0));
            if let Some(ca) = h2.options["ca"].as_str() {
                builder =
                    builder.add_root_certificate(reqwest::Certificate::from_pem(ca.as_bytes())?);
            }
            authority
        } else {
            let http = options
                .http1x_options
                .as_ref()
                .context("Missing HTTP/1 origin")?;
            builder = builder
                .http1_only()
                .danger_accept_invalid_certs(legacy_insecure);
            let host = http.hostname.as_deref().unwrap_or(&http.host);
            let mut authority: Url = format!("{}//localhost", http.protocol).parse()?;
            let host = if host.contains(':') && !host.starts_with('[') {
                format!("[{host}]")
            } else {
                host.to_owned()
            };
            authority
                .set_host(Some(&host))
                .context("Invalid HTTP/1 origin host")?;
            authority
                .set_port(Some(http.port))
                .map_err(|_| anyhow::anyhow!("Invalid HTTP/1 origin port"))?;
            for (name, value) in http.headers.as_object().into_iter().flatten() {
                insert_header(&mut configured, name, value)?;
            }
            if !configured.contains_key(header::AUTHORIZATION)
                && let Some(auth) = &http.auth
            {
                configured.insert(header::AUTHORIZATION, auth_header(auth)?);
            }
            if let Some(ip) = &http.local_address {
                builder = builder.local_address(ip.parse::<std::net::IpAddr>()?);
            }
            #[cfg(unix)]
            if let Some(path) = &http.socket_path {
                builder = builder.unix_socket(path.as_path());
            }
            #[cfg(not(unix))]
            ensure!(
                http.socket_path.is_none(),
                "Unix sockets are unavailable on this platform"
            );
            timeout = timeout.or(http.timeout.filter(|value| *value > 0));
            if let Some(agent) = &options.agent_options {
                builder = builder.pool_max_idle_per_host(if agent.keep_alive {
                    agent.max_free_sockets
                } else {
                    0
                });
                connect_timeout = agent.timeout.filter(|timeout| *timeout > 0);
            }
            authority
        };
        ensure!(
            matches!(authority.scheme(), "http" | "https")
                && authority.host().is_some()
                && authority.username().is_empty()
                && authority.password().is_none(),
            "Origin authority must use HTTP or HTTPS with a host and no user information"
        );
        if let Some(timeout) = timeout {
            builder = builder.timeout(Duration::from_millis(timeout as u64));
        } else if options.origin_breaker {
            builder = builder.timeout(Duration::from_secs(10));
        }
        if let Some(timeout) = connect_timeout {
            builder = builder.connect_timeout(Duration::from_millis(timeout));
        }

        let (forward_all, forward) = names(&options.headers_to_forward)?;
        let (exclude_all, exclude) = names(&options.headers_to_exclude)?;
        Ok(Self {
            client: builder.build()?,
            authority: authority[..url::Position::BeforePath].to_owned(),
            forward_all,
            exclude_all,
            forward,
            exclude,
            configured,
            http2,
            breaker: options
                .origin_breaker
                .then(|| Breaker::new(options.origin_breaker_options.clone()))
                .flatten(),
        })
    }

    pub async fn fetch(
        &self,
        request: &ProxyRequest,
        validation: Option<(HeaderName, HeaderValue)>,
        bff: &Bff,
        metrics: Option<(&Metrics, &str)>,
    ) -> Result<Reply, Failure> {
        let permit = match self.breaker.as_ref().map(Breaker::enter).transpose() {
            Ok(permit) => permit,
            Err(Unavailable::Open(until)) => {
                return Err(Failure {
                    status: StatusCode::SERVICE_UNAVAILABLE,
                    retry_after: HeaderValue::from_str(&httpdate::fmt_http_date(until)).ok(),
                });
            }
            Err(Unavailable::AtCapacity) => {
                return Err(Failure {
                    status: StatusCode::SERVICE_UNAVAILABLE,
                    retry_after: None,
                });
            }
        };
        let start = Instant::now();
        let result = self.call(request, validation, bff).await;
        if let Some(permit) = permit {
            permit.complete(result.is_ok());
        }
        let error_code = |error: &anyhow::Error| match error.downcast_ref::<reqwest::Error>() {
            Some(error) if error.is_timeout() => "ETIMEDOUT",
            Some(error) if error.is_connect() => "ECONNREFUSED",
            _ => "UNKNOWN",
        };
        if let Some((metrics, origin)) = metrics {
            metrics.upstream(
                origin,
                request.method.as_str(),
                start.elapsed(),
                match &result {
                    Ok(reply) => Ok(reply.status.as_str()),
                    Err(error) => Err(error_code(error)),
                },
            );
        }
        result.map_err(|error| {
            let code = error_code(&error);
            // Client errors can embed upstream URLs and query parameters.
            tracing::warn!(code, "Upstream request failed");
            Failure {
                status: if code == "ETIMEDOUT" {
                    StatusCode::GATEWAY_TIMEOUT
                } else {
                    StatusCode::INTERNAL_SERVER_ERROR
                },
                retry_after: None,
            }
        })
    }

    async fn call(
        &self,
        request: &ProxyRequest,
        validation: Option<(HeaderName, HeaderValue)>,
        bff: &Bff,
    ) -> Result<Reply> {
        let mut headers = HeaderMap::new();
        if !self.exclude_all {
            for (name, value) in &request.headers {
                if (self.forward_all || self.forward.contains(name)) && !self.exclude.contains(name)
                {
                    headers.append(name.clone(), value.clone());
                }
            }
        }
        for name in self.configured.keys() {
            headers.remove(name);
            for value in self.configured.get_all(name) {
                headers.append(name.clone(), value.clone());
            }
        }
        if let Some((name, value)) = validation {
            headers.insert(name, value);
        }
        let mut body = request.body.clone();
        bff.apply(
            Phase::OriginRequest,
            &request.path,
            None,
            &mut headers,
            &mut body,
        )?;
        strip_hop_headers(&mut headers);
        if let Some(auth) = headers.get_mut(header::AUTHORIZATION) {
            auth.set_sensitive(true);
        }
        if self.http2
            && let Some(cookie) = headers
                .get(header::COOKIE)
                .and_then(|value| value.to_str().ok())
        {
            let cookies: Vec<HeaderValue> = cookie
                .split(';')
                .map(str::trim)
                .filter_map(|value| value.parse().ok())
                .collect();
            headers.remove(header::COOKIE);
            for cookie in cookies {
                headers.append(header::COOKIE, cookie);
            }
        }
        let path = if request.path.starts_with('/') {
            request.path.clone()
        } else {
            format!("/{}", request.path)
        };
        let response = self
            .client
            .request(request.method.clone(), format!("{}{path}", self.authority))
            .headers(headers)
            .body(body)
            .send()
            .await?;
        let mut reply = Reply {
            status: response.status(),
            headers: response.headers().clone(),
            body: response.bytes().await?,
        };
        strip_hop_headers(&mut reply.headers);
        bff.apply(
            Phase::OriginResponse,
            &request.path,
            Some(reply.status),
            &mut reply.headers,
            &mut reply.body,
        )?;
        ensure_date(&mut reply.headers);
        Ok(reply)
    }
}

fn names(list: &[String]) -> Result<(bool, HashSet<HeaderName>)> {
    let all = list.iter().any(|name| name == "*");
    let names = list
        .iter()
        .filter(|name| *name != "*")
        .map(|name| HeaderName::from_bytes(name.as_bytes()))
        .collect::<Result<_, _>>()?;
    Ok((all, names))
}

fn auth_header(auth: &str) -> Result<HeaderValue> {
    let mut header = HeaderValue::from_str(&format!("Basic {}", STANDARD.encode(auth)))?;
    header.set_sensitive(true);
    Ok(header)
}

pub(crate) fn insert_header(headers: &mut HeaderMap, name: &str, value: &Value) -> Result<()> {
    let name = HeaderName::from_bytes(name.as_bytes())?;
    headers.remove(&name);
    let items = value
        .as_array()
        .map_or(std::slice::from_ref(value), Vec::as_slice);
    for item in items {
        let header = match item {
            Value::String(value) => HeaderValue::from_str(value)?,
            Value::Number(_) | Value::Bool(_) => HeaderValue::from_str(&item.to_string())?,
            _ => continue,
        };
        headers.append(name.clone(), header);
    }
    Ok(())
}

pub(crate) fn strip_hop_headers(headers: &mut HeaderMap) {
    if headers.contains_key(header::CONNECTION) {
        let names: Vec<_> = headers
            .get_all(header::CONNECTION)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .filter_map(|name| HeaderName::from_bytes(name.trim().as_bytes()).ok())
            .collect();
        for name in names {
            headers.remove(name);
        }
    }
    for name in [
        "connection",
        "proxy-connection",
        "keep-alive",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
        "http2-settings",
        "proxy-authenticate",
        "proxy-authentication-info",
        "proxy-authorization",
    ] {
        headers.remove(name);
    }
}

pub(crate) fn date_now() -> HeaderValue {
    HeaderValue::from_str(&httpdate::fmt_http_date(SystemTime::now())).expect("HTTP date is ASCII")
}

pub(crate) fn ensure_date(headers: &mut HeaderMap) {
    if header_date(headers, header::DATE).is_none() {
        headers.insert(header::DATE, date_now());
    }
}

pub(crate) fn header_date(headers: &HeaderMap, name: HeaderName) -> Option<SystemTime> {
    httpdate::parse_http_date(headers.get(name)?.to_str().ok()?).ok()
}

pub(crate) fn unix_time(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH).map_or_else(
        |error| -(error.duration().as_secs() as i64),
        |duration| duration.as_secs() as i64,
    )
}

pub(crate) fn unix_now() -> i64 {
    unix_time(SystemTime::now())
}
