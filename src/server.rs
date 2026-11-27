use std::{
    net::SocketAddr,
    num::NonZeroUsize,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::Response,
    routing::get,
};
use regress::Regex;
use serde_json::Value;

use crate::{
    auth::{Auth, digest},
    bff::Bff,
    cache::{Cache, KeyOptions, Rule},
    config::{self, Phase},
    metrics::Metrics,
    origin::{CACHE_STATUS, Failure, Origin, ProxyRequest, Reply, ensure_date},
    store::{self, Store},
};

pub(crate) struct Site {
    pub id: String,
    pub hostname: Arc<str>,
    prefix: String,
    pub expose_errors: bool,
    metrics: Option<Arc<Metrics>>,
    origin: Origin,
    auth: Option<Auth>,
    pub bff: Bff,
    pub store: Option<Store>,
    pub cache: Option<Cache>,
    cors: Option<Cors>,
    variants: Vec<Regex>,
}

struct App {
    sites: Vec<Arc<Site>>,
    options: config::RouterOptions,
    body_limit: usize,
    body_timeout: Duration,
}

impl Site {
    async fn new(
        settings: config::Origin,
        metrics: &Arc<Metrics>,
        hostname: &Arc<str>,
    ) -> Result<Self> {
        ensure!(
            settings.prefix.starts_with('/') || settings.prefix.is_empty(),
            "Origin prefix must start with /"
        );
        let origin = Origin::new(&settings.origin)?;
        let auth = settings.origin.authentication.map(Auth::new).transpose()?;
        let bff = Bff::new(settings.bff)?;
        let cache = settings
            .cache
            .filter(|cache| cache.enabled)
            .map(|cache| {
                let disable = settings
                    .redis
                    .as_ref()
                    .is_some_and(|redis| redis.disable_origin_on_redis_outage);
                Cache::new(cache, settings.origin.origin_timeout, disable)
            })
            .transpose()?;
        let cors = settings
            .cors
            .filter(|cors| cors.enabled && cors.origin != Value::Bool(false))
            .map(Cors::new)
            .transpose()?;
        let variants = settings
            .variants_tracker
            .filter(|variants| variants.enabled)
            .map(|variants| {
                variants
                    .url_patterns
                    .into_iter()
                    .map(|pattern| {
                        Regex::new(&pattern).map_err(|error| {
                            anyhow::anyhow!("Invalid variant URL pattern {pattern}: {error}")
                        })
                    })
                    .collect::<Result<Vec<_>>>()
            })
            .transpose()?
            .unwrap_or_default();
        ensure!(
            cache.is_none() || settings.redis.is_some(),
            "A cache-enabled origin needs a Redis connection"
        );
        let store = match settings.redis {
            Some(redis) => {
                let client = store::client(&redis.redis_options)?;
                let breaker = redis
                    .redis_breaker
                    .then_some(redis.redis_breaker_options)
                    .flatten();
                let read_connections = if cache.is_some() {
                    redis.read_connections
                } else {
                    NonZeroUsize::MIN
                };
                Some(
                    Store::connect(client, redis.redis_timeout, breaker, read_connections)
                        .await
                        .context("Connecting to origin Redis")?,
                )
            }
            None => None,
        };
        Ok(Self {
            id: settings.id,
            hostname: hostname.clone(),
            prefix: settings.prefix.trim_end_matches('/').to_owned(),
            expose_errors: settings.expose_errors,
            metrics: settings.metrics.then(|| metrics.clone()),
            origin,
            auth,
            bff,
            store,
            cache,
            cors,
            variants,
        })
    }

    pub async fn fetch(
        &self,
        request: &ProxyRequest,
        validator: Option<(HeaderName, HeaderValue)>,
    ) -> Result<Reply, Failure> {
        self.origin
            .fetch(
                request,
                validator,
                &self.bff,
                self.metrics
                    .as_deref()
                    .map(|metrics| (metrics, self.id.as_str())),
            )
            .await
    }

    fn metric_response(
        &self,
        start: Instant,
        target: &str,
        response: &Response,
        rule: Option<&Rule>,
    ) {
        if let Some(metrics) = &self.metrics {
            let cache_status = if target == "cache" {
                response
                    .headers()
                    .get(CACHE_STATUS)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.split_once(" from "))
                    .map(|(status, _)| status)
                    .unwrap_or("Unknown")
            } else {
                "Unknown"
            };
            metrics.response(
                [&self.id, target, response.status().as_str(), cache_status],
                rule.map(|rule| rule.pattern.as_str())
                    .filter(|_| target == "cache"),
                start.elapsed(),
            );
        }
    }

    async fn handle(
        self: &Arc<Self>,
        mut request: ProxyRequest,
        raw: &str,
        rule: Option<&Rule>,
        purge: Option<&str>,
    ) -> Result<Reply> {
        let can_cache = rule.is_some_and(|rule| rule.accepts(&request.method));
        let is_private = rule.is_some_and(Rule::private);
        let mut user = None;
        let settings = rule.map(|rule| &rule.settings);
        if let Some(cache) = &self.cache {
            if purge.is_some() {
                if !cache.allow_purge(&request.headers) {
                    return Ok(Reply::error(
                        StatusCode::UNAUTHORIZED,
                        self.expose_errors,
                        "Invalid or missing purge token",
                    ));
                }
                if is_private {
                    let Some(id) = request
                        .headers
                        .get("x-speedis-purge-userid")
                        .and_then(|value| value.to_str().ok())
                        .filter(|value| !value.is_empty())
                    else {
                        return Ok(Reply::empty(StatusCode::NOT_FOUND));
                    };
                    user = Some(match &self.auth {
                        Some(auth) => auth.transform(id)?,
                        None => id.to_owned(),
                    });
                }
            } else if can_cache && is_private {
                let id = match &self.auth {
                    Some(auth) => auth.user(&request.headers).await.ok(),
                    None => None,
                };
                let Some(id) = id else {
                    let mut reply = Reply::error(
                        StatusCode::UNAUTHORIZED,
                        self.expose_errors,
                        "Unable to determine private cache identity",
                    );
                    if let Some(auth) = &self.auth
                        && let Ok(challenge) = auth.challenge().parse()
                    {
                        reply.headers.insert(header::WWW_AUTHENTICATE, challenge);
                    }
                    return Ok(reply);
                };
                user = Some(id);
            }
        }
        self.bff.apply(
            Phase::ClientRequest,
            &request.path,
            None,
            &mut request.headers,
            &mut request.body,
        )?;
        let mut key = None;
        let mut reply = if let (Some(cache), Some(store)) = (&self.cache, &self.store) {
            let fingerprint = self.bff.apply(
                Phase::CacheKeyGeneration,
                &request.path,
                None,
                &mut request.headers,
                &mut request.body,
            )?;
            let key_options = KeyOptions {
                origin: &self.id,
                user: user.as_deref(),
                fingerprint: fingerprint.as_deref(),
                settings,
            };
            if let Some(purge) = purge {
                let status = cache
                    .purge(store, &key_options, purge, &request.headers)
                    .await?;
                return Ok(Reply::empty(status));
            }
            if can_cache || !self.variants.is_empty() {
                key = Some(cache.key(
                    &key_options,
                    request.method.as_str(),
                    &request.path,
                    &request.headers,
                ));
            }
            if let (true, Some(key), Some(settings)) = (can_cache, key.as_deref(), settings) {
                cache.serve(self, store, &request, key, settings).await?
            } else {
                self.proxy(&request).await
            }
        } else {
            self.proxy(&request).await
        };
        ensure_date(&mut reply.headers);
        self.bff.apply(
            Phase::ClientResponse,
            &request.path,
            Some(reply.status),
            &mut reply.headers,
            &mut reply.body,
        )?;
        if !reply.body.is_empty()
            && self
                .variants
                .iter()
                .any(|pattern| pattern.find(raw).is_some())
        {
            self.track(&request.path, key.as_deref(), &mut reply)?;
        }
        Ok(reply)
    }

    async fn proxy(&self, request: &ProxyRequest) -> Reply {
        match self.fetch(request, None).await {
            Ok(mut reply) => {
                reply.tag("CACHE_NOT_ENABLED", &self.hostname);
                reply
            }
            Err(failure) => {
                let mut reply = Reply::error(
                    failure.status,
                    self.expose_errors,
                    "Upstream request failed",
                );
                if let Some(retry) = failure.retry_after {
                    reply.headers.insert(header::RETRY_AFTER, retry);
                }
                reply
            }
        }
    }

    fn track(&self, path: &str, key: Option<&str>, reply: &mut Reply) -> Result<()> {
        let mut data = reply.clone();
        self.bff.apply(
            Phase::VariantsTracker,
            path,
            Some(data.status),
            &mut data.headers,
            &mut data.body,
        )?;
        if data
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.to_ascii_lowercase().contains("application/json"))
            && let Ok(mut json) = serde_json::from_slice::<Value>(&data.body)
        {
            normalize(&mut json);
            data.body = serde_json::to_vec(&json)?.into();
        }
        let variant = digest("md5", "hex", &data.body)?;
        reply
            .headers
            .insert(header::ETAG, format!("W/\"{variant}\"").parse()?);
        if let Some(store) = self.store.clone() {
            let key = format!("vary:{}", key.unwrap_or("null"));
            tokio::spawn(async move {
                if let Err(error) = store.increment_variant(&key, &variant).await {
                    tracing::warn!(%error, "Unable to increment the variant counter");
                }
            });
        }
        Ok(())
    }
}

fn normalize(value: &mut Value) {
    match value {
        Value::Array(array) => array.iter_mut().for_each(normalize),
        Value::Object(object) => {
            let mut entries: Vec<_> = std::mem::take(object).into_iter().collect();
            entries.sort_by(|(left, _), (right, _)| {
                match (array_index(left), array_index(right)) {
                    (Some(left), Some(right)) => left.cmp(&right),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => left.encode_utf16().cmp(right.encode_utf16()),
                }
            });
            for (key, mut item) in entries {
                normalize(&mut item);
                object.insert(key, item);
            }
        }
        _ => {}
    }
}

fn array_index(key: &str) -> Option<u32> {
    let value = key.parse::<u32>().ok()?;
    (value < u32::MAX && key == value.to_string()).then_some(value)
}

pub(crate) async fn app(
    origins: Vec<config::Origin>,
    listener: &mut config::ListenerOptions,
    metrics: &Arc<Metrics>,
) -> Result<Router> {
    let hostname = hostname::get()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "unknown".to_owned());
    let hostname: Arc<str> = hostname.into();
    let mut sites = Vec::new();
    for origin in origins {
        let id = origin.id.clone();
        let site = Site::new(origin, metrics, &hostname)
            .await
            .with_context(|| format!("Initializing origin {id}"))?;
        ensure!(
            !sites.iter().any(|existing: &Arc<Site>| {
                if listener.router_options.case_sensitive == Some(false) {
                    existing.prefix.eq_ignore_ascii_case(&site.prefix)
                } else {
                    existing.prefix == site.prefix
                }
            }),
            "Duplicate origin prefix {}",
            site.prefix
        );
        tracing::info!(origin = site.id, "Loaded origin configuration");
        sites.push(Arc::new(site));
    }
    sites.sort_by_key(|site| std::cmp::Reverse(site.prefix.len()));
    let state = Arc::new(App {
        sites,
        options: std::mem::take(&mut listener.router_options),
        body_limit: listener.body_limit.unwrap_or(1_048_576),
        body_timeout: Duration::from_millis(listener.request_timeout),
    });
    Ok(Router::new().fallback(handle).with_state(state))
}

async fn handle(State(app): State<Arc<App>>, request: Request) -> Response {
    let start = Instant::now();
    let (parts, body) = request.into_parts();
    let raw = parts
        .uri
        .path_and_query()
        .map_or("/", axum::http::uri::PathAndQuery::as_str);
    let original_path = parts.uri.path();
    let normalized;
    let mut path = original_path;
    if app.options.ignore_duplicate_slashes && path.contains("//") {
        normalized = format!(
            "/{}",
            path.split('/')
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("/")
        );
        path = &normalized;
    }
    if app.options.ignore_trailing_slash && path.len() > 1 {
        path = path.trim_end_matches('/');
    }
    let Some(site) = app.sites.iter().find(|site| {
        let Some(prefix) = path.get(..site.prefix.len()) else {
            return false;
        };
        (if app.options.case_sensitive == Some(false) {
            prefix.eq_ignore_ascii_case(&site.prefix)
        } else {
            prefix == site.prefix
        }) && matches!(path.as_bytes().get(site.prefix.len()), None | Some(b'/'))
    }) else {
        return Reply::error(StatusCode::NOT_FOUND, true, "Route not found")
            .into_response(&parts.method);
    };
    let path = &path[site.prefix.len()..];
    let mut upstream_path = if path.is_empty() {
        "/".to_owned()
    } else {
        path.to_owned()
    };
    if let Some(query) = parts.uri.query() {
        upstream_path.push('?');
        upstream_path.push_str(query);
    }
    let purge = site
        .cache
        .as_ref()
        .and_then(|cache| cache.purge_path(&parts.method, &upstream_path));
    let rule = site.cache.as_ref().and_then(|cache| cache.rule(raw));
    let target = if purge.is_some() {
        "purge"
    } else if rule.is_some_and(|rule| rule.accepts(&parts.method)) {
        "cache"
    } else {
        "proxy"
    };
    if let Some(metrics) = &site.metrics {
        metrics.request(&site.id, target, parts.method.as_str());
    }
    let cors = site
        .cors
        .as_ref()
        .map(|cors| cors.for_request(&parts.method, &parts.headers));
    let reply = if let Some(status) = cors.as_ref().and_then(|cors| cors.status) {
        Reply::empty(status)
    } else {
        let method = parts.method.clone();
        let read = to_bytes(body, app.body_limit);
        let bytes = if app.body_timeout.is_zero() {
            read.await.map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)
        } else {
            match tokio::time::timeout(app.body_timeout, read).await {
                Ok(bytes) => bytes.map_err(|_| StatusCode::PAYLOAD_TOO_LARGE),
                Err(_) => Err(StatusCode::REQUEST_TIMEOUT),
            }
        };
        match bytes {
            Ok(body) => {
                let request = ProxyRequest {
                    method,
                    path: upstream_path.clone(),
                    headers: parts.headers,
                    body,
                };
                site.handle(request, raw, rule, purge)
                    .await
                    .unwrap_or_else(|error| {
                        tracing::warn!(%error, origin = site.id, "Speedis request failed");
                        let mut reply = Reply::error(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            site.expose_errors,
                            "Speedis request failed",
                        );
                        if target == "cache" {
                            reply.tag("CACHE_ERROR_500", &site.hostname);
                        }
                        reply
                    })
            }
            Err(status) => Reply::error(status, site.expose_errors, "Unable to read request body"),
        }
    };
    let mut response = reply.into_response(&parts.method);
    if let Some(cors) = cors {
        for (name, value) in cors.headers {
            if let Some(name) = name {
                if name == header::VARY {
                    response.headers_mut().append(name, value);
                } else {
                    response.headers_mut().insert(name, value);
                }
            }
        }
    }
    site.metric_response(start, target, &response, rule);
    response
}

struct Cors {
    origin: CorsOrigin,
    credentials: bool,
    exposed: Option<HeaderValue>,
    methods: HeaderValue,
    allowed: Option<HeaderValue>,
    max_age: Option<HeaderValue>,
    preflight: bool,
    strict: bool,
    continue_: bool,
    success: StatusCode,
}

enum CorsOrigin {
    Fixed(HeaderValue),
    Reflect,
    List(Vec<HeaderValue>),
}

struct CorsResponse {
    headers: HeaderMap,
    status: Option<StatusCode>,
}

impl Cors {
    fn new(settings: config::Cors) -> Result<Self> {
        let origin = match settings.origin {
            Value::String(origin) => CorsOrigin::Fixed(origin.parse()?),
            Value::Array(origins) => CorsOrigin::List(
                origins
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::parse)
                    .collect::<Result<_, _>>()?,
            ),
            _ => CorsOrigin::Reflect,
        };
        let list = |values: Option<Vec<String>>| -> Result<Option<HeaderValue>> {
            Ok(values.map(|values| values.join(", ").parse()).transpose()?)
        };
        Ok(Self {
            origin,
            credentials: settings.credentials.unwrap_or_default(),
            exposed: list(settings.exposed_headers)?,
            methods: list(settings.methods)?.unwrap_or(HeaderValue::from_static("GET,HEAD,POST")),
            allowed: list(settings.allowed_headers)?,
            max_age: settings
                .max_age
                .map(|value| value.to_string().parse())
                .transpose()?,
            preflight: settings.preflight.unwrap_or(true),
            strict: settings.strict_preflight.unwrap_or(true),
            continue_: settings.preflight_continue.unwrap_or_default(),
            success: StatusCode::from_u16(settings.options_success_status.unwrap_or(204))?,
        })
    }

    fn for_request(&self, method: &Method, request: &HeaderMap) -> CorsResponse {
        let mut headers = HeaderMap::new();
        let preflight = *method == Method::OPTIONS && self.preflight;
        let origin = request.get(header::ORIGIN);
        let requested = request.get(header::ACCESS_CONTROL_REQUEST_METHOD);
        if preflight && self.strict && (origin.is_none() || requested.is_none()) {
            return CorsResponse {
                headers,
                status: Some(StatusCode::BAD_REQUEST),
            };
        }
        let allowed = match &self.origin {
            CorsOrigin::Fixed(value) => Some(value),
            CorsOrigin::Reflect => origin,
            CorsOrigin::List(values) => origin.filter(|origin| values.contains(origin)),
        };
        if !matches!(&self.origin, CorsOrigin::Fixed(value) if value == "*") {
            headers.append(header::VARY, HeaderValue::from_static("Origin"));
        }
        if let Some(origin) = allowed {
            headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
        }
        if self.credentials {
            headers.insert(
                header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
                HeaderValue::from_static("true"),
            );
        }
        if let Some(exposed) = &self.exposed {
            headers.insert(header::ACCESS_CONTROL_EXPOSE_HEADERS, exposed.clone());
        }
        if preflight {
            headers.insert(header::ACCESS_CONTROL_ALLOW_METHODS, self.methods.clone());
            if self.allowed.is_none() {
                headers.append(
                    header::VARY,
                    HeaderValue::from_static("Access-Control-Request-Headers"),
                );
            }
            if let Some(allowed) = self
                .allowed
                .as_ref()
                .or_else(|| request.get(header::ACCESS_CONTROL_REQUEST_HEADERS))
            {
                headers.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, allowed.clone());
            }
            if let Some(max_age) = &self.max_age {
                headers.insert(header::ACCESS_CONTROL_MAX_AGE, max_age.clone());
            }
        }
        CorsResponse {
            headers,
            status: (preflight && !self.continue_).then_some(self.success),
        }
    }
}

pub(crate) async fn serve(main: config::Main, origins: Vec<config::Origin>) -> Result<()> {
    let mut main = main;
    let metrics = Arc::new(Metrics::new()?);
    let server = app(origins, &mut main.fastify, &metrics).await?;
    let bind = std::env::var("SPEEDIS_BIND")
        .unwrap_or_else(|_| "::".to_owned())
        .parse()?;
    let traffic_addr = SocketAddr::new(bind, main.port.unwrap_or(3001));
    let metrics_addr = SocketAddr::new(bind, main.metric_server_port.unwrap_or(3003));
    let traffic = axum_server::Handle::new();
    let monitor = axum_server::Handle::new();
    let metrics_router = Router::new().route(
        "/metrics",
        get({
            let traffic = traffic.clone();
            move || async move {
                metrics
                    .render(traffic.connection_count())
                    .unwrap_or_else(|error| {
                        tracing::warn!(%error, "Unable to encode metrics");
                        Response::builder()
                            .status(StatusCode::INTERNAL_SERVER_ERROR)
                            .body(Body::empty())
                            .expect("valid metrics response")
                    })
            }
        }),
    );

    let shutdown = tokio::spawn({
        let traffic = traffic.clone();
        let monitor = monitor.clone();
        async move {
            shutdown_signal().await;
            let grace = Some(Duration::from_secs(10));
            traffic.graceful_shutdown(grace);
            monitor.graceful_shutdown(grace);
        }
    });
    let metrics = axum_server::bind(metrics_addr)
        .handle(monitor)
        .http1_only()
        .serve(metrics_router.into_make_service());
    let result = tokio::try_join!(
        metrics,
        serve_traffic(traffic_addr, traffic, main.fastify, server)
    );
    shutdown.abort();
    result?;
    Ok(())
}

async fn serve_traffic(
    addr: SocketAddr,
    handle: axum_server::Handle<SocketAddr>,
    listener: config::ListenerOptions,
    app: Router,
) -> std::io::Result<()> {
    let timeout = Duration::from_millis(listener.connection_timeout);
    if let Some(tls) = listener.https {
        let config = axum_server::tls_rustls::RustlsConfig::from_pem(
            tls.cert.into_bytes(),
            tls.key.into_bytes(),
        )
        .await?;
        let mut settings = (*config.get_inner()).clone();
        settings.alpn_protocols = if !listener.http2 {
            vec![b"http/1.1".to_vec()]
        } else if tls.allow_http1 {
            vec![b"h2".to_vec(), b"http/1.1".to_vec()]
        } else {
            vec![b"h2".to_vec()]
        };
        let config = axum_server::tls_rustls::RustlsConfig::from_config(Arc::new(settings));
        let mut server = axum_server::bind_rustls(addr, config).handle(handle);
        if !listener.http2 {
            server = server.http1_only();
        } else if !tls.allow_http1 {
            server = server.http2_only();
        }
        if !timeout.is_zero() {
            server.http_builder().http1().header_read_timeout(timeout);
        }
        tracing::info!(%addr, "Starting HTTPS listener");
        server.serve(app.into_make_service()).await
    } else {
        let mut server = axum_server::bind(addr).handle(handle);
        if !listener.http2 {
            server = server.http1_only();
        }
        if !timeout.is_zero() {
            server.http_builder().http1().header_read_timeout(timeout);
        }
        tracing::info!(%addr, "Starting HTTP listener");
        server.serve(app.into_make_service()).await
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    if let Ok(mut signal) =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = signal.recv() => {}
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}
