use std::{
    borrow::Cow,
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use bytes::Bytes;
use icu_collator::{Collator, CollatorBorrowed, options::CollatorOptions};
use regress::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::watch;

use crate::{
    config::{self, CacheSettings, LockOptions, Phase},
    origin::{CACHE_STATUS, ProxyRequest, Reply, date_now, header_date, unix_now, unix_time},
    server::Site,
    store::Store,
};

static COLLATOR: LazyLock<CollatorBorrowed<'static>> = LazyLock::new(|| {
    Collator::try_new(icu_locale::locale!("en").into(), CollatorOptions::default())
        .expect("English collation data is compiled in")
});
static CACHE_CONTROL: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r#"([!#$%&'*+.^_`|~0-9A-Za-z-]+)(?:[ 	]*=[ 	]*("(?:[^"\\]|\\.)*"|[!#$%&'*+.^_`|~0-9A-Za-z-]+))?"#)
        .expect("static Cache-Control pattern")
});
static ETAG: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r#"(?:W/)?"[^"\r\n]*""#).expect("static entity tag pattern")
});

pub(crate) struct Cache {
    purge_path: String,
    purge_token: Option<String>,
    include_origin: bool,
    local: bool,
    distributed: Option<LockOptions>,
    lock_ttl: u64,
    pub disable_origin_on_outage: bool,
    rules: Vec<Rule>,
    flights: Mutex<HashMap<String, watch::Receiver<Option<Reply>>>>,
}

pub(crate) struct KeyOptions<'a> {
    pub origin: &'a str,
    pub user: Option<&'a str>,
    pub fingerprint: Option<&'a str>,
    pub settings: Option<&'a CacheSettings>,
}

pub(crate) struct Rule {
    pub pattern: String,
    regex: Regex,
    pub settings: CacheSettings,
}

impl Rule {
    pub fn accepts(&self, method: &Method) -> bool {
        self.settings.methods.as_ref().map_or_else(
            || matches!(*method, Method::GET | Method::HEAD | Method::POST),
            |methods| methods.iter().any(|allowed| allowed == method.as_str()),
        )
    }

    pub fn private(&self) -> bool {
        self.settings.private == Some(true)
    }
}

// These field names and header representations match the JavaScript RedisJSON document.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Document<'a> {
    status_code: u16,
    headers: Map<String, Value>,
    #[serde(borrow)]
    body: Cow<'a, str>,
    request_time: i64,
    response_time: i64,
    #[serde(default)]
    ttl: Option<i64>,
}

struct Entry {
    reply: Reply,
    request_time: i64,
    response_time: i64,
    ttl: Option<i64>,
}

struct Lease {
    key: String,
    token: String,
}

impl Lease {
    fn pair(&self) -> (&str, &str) {
        (&self.key, &self.token)
    }
}

impl Cache {
    pub fn new(
        settings: config::Cache,
        timeout: Option<i64>,
        disable_origin_on_outage: bool,
    ) -> Result<Self> {
        ensure!(
            settings.purge_path.starts_with('/'),
            "Cache purge path must start with /"
        );
        let rules = settings
            .cacheables
            .into_iter()
            .map(|rule| {
                let regex = Regex::new(&rule.url_pattern)
                    .map_err(|error| anyhow::anyhow!("{error}"))
                    .with_context(|| format!("Invalid cache URL pattern {}", rule.url_pattern))?;
                Ok(Rule {
                    pattern: rule.url_pattern,
                    regex,
                    settings: rule
                        .cache_settings
                        .overlay(&settings.default_cache_settings),
                })
            })
            .collect::<Result<_>>()?;
        let distributed = settings
            .distributed_requests_coalescing
            .then_some(settings.distributed_requests_coalescing_options)
            .flatten();
        let lock_ttl = distributed
            .as_ref()
            .map(|settings| settings.ttl)
            .filter(|ttl| *ttl > 0)
            .or_else(|| {
                timeout
                    .filter(|timeout| *timeout > 0)
                    .map(|timeout| timeout.saturating_mul(6) / 5)
            })
            .unwrap_or(10_000) as u64;
        Ok(Self {
            purge_path: settings.purge_path.trim_end_matches('/').to_owned(),
            purge_token: settings.purge_token.filter(|token| !token.is_empty()),
            include_origin: settings.include_origin_id_in_cache_key,
            local: settings.local_requests_coalescing,
            distributed,
            lock_ttl,
            disable_origin_on_outage,
            rules,
            flights: Mutex::default(),
        })
    }

    pub fn rule(&self, raw: &str) -> Option<&Rule> {
        self.rules
            .iter()
            .find(|rule| rule.regex.find(raw).is_some())
    }

    pub fn purge_path<'a>(&self, method: &Method, path: &'a str) -> Option<&'a str> {
        if method != Method::DELETE {
            return None;
        }
        path.strip_prefix(&self.purge_path).filter(|suffix| {
            suffix.is_empty() || suffix.starts_with('/') || suffix.starts_with('?')
        })
    }

    pub fn allow_purge(&self, headers: &HeaderMap) -> bool {
        self.purge_token.as_ref().is_none_or(|token| {
            headers.get("x-speedis-purge-token").is_some_and(|value| {
                let candidate = value.as_bytes();
                candidate.len() == token.len() && openssl::memcmp::eq(candidate, token.as_bytes())
            })
        })
    }

    pub fn key(
        &self,
        options: &KeyOptions<'_>,
        method: &str,
        path: &str,
        headers: &HeaderMap,
    ) -> String {
        let KeyOptions {
            origin,
            user,
            fingerprint,
            settings,
        } = *options;
        let mut key = String::with_capacity(origin.len() + method.len() + path.len() + 3);
        if self.include_origin {
            key.push_str(origin);
            key.push(':');
        }
        if let Some(user) = user {
            key.push_str(user);
            key.push(':');
        }
        key.push_str(method);
        key.push(':');
        if let Some(fingerprint) = fingerprint.filter(|value| !value.is_empty()) {
            key.push_str(fingerprint);
            key.push(':');
        }
        let path = query_key(path, settings);
        let path = path.strip_prefix('/').unwrap_or(&path);
        key.push_str(&path.replace('/', ":"));

        let mut fields: Vec<_> = headers
            .get_all(header::VARY)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .collect();
        fields.sort_unstable();
        for field in fields {
            if field == "*" {
                key.push_str(":*");
            } else if let Some(value) = headers.get(field).and_then(|value| value.to_str().ok()) {
                key.push(':');
                key.push_str(field);
                key.push(':');
                key.push_str(value);
            }
        }
        key
    }

    pub async fn purge(
        &self,
        store: &Store,
        options: &KeyOptions<'_>,
        path: &str,
        headers: &HeaderMap,
    ) -> Result<StatusCode> {
        let key = |method| self.key(options, method, path, headers);
        let get = key("GET");
        let count = if get.contains('*') {
            let prefix = options.origin.len() * usize::from(self.include_origin)
                + usize::from(self.include_origin);
            let prefix = prefix + options.user.map_or(0, |user| user.len() + 1);
            let key = key("*");
            // Treat origin and user identifiers as literals when matching a wildcard purge.
            let mut pattern = String::new();
            for char in key[..prefix].chars() {
                if matches!(char, '*' | '?' | '[' | ']' | '\\') {
                    pattern.push('\\');
                }
                pattern.push(char);
            }
            pattern.push_str(&key[prefix..]);
            store.scan_unlink(&pattern).await?
        } else {
            store.unlink(&[get, key("HEAD")]).await?
        };
        Ok(if count > 0 {
            StatusCode::NO_CONTENT
        } else {
            StatusCode::NOT_FOUND
        })
    }

    pub async fn serve(
        &self,
        site: &Arc<Site>,
        store: &Store,
        request: &ProxyRequest,
        key: &str,
        settings: &CacheSettings,
    ) -> Result<Reply> {
        let controls = directives(&request.headers);
        if let Some(reply) = self.redis_outage(site, store) {
            return Ok(reply);
        }
        let cached = read(site, store, key, &request.path).await;
        if let Some(age) = cached
            .as_ref()
            .and_then(|entry| entry.reusable_age(&controls))
            && let Some(entry) = cached
        {
            return Ok(conditional(
                site,
                request,
                cached_hit(entry, site, age, "CACHE_HIT"),
            ));
        }
        if controls.contains_key("only-if-cached") {
            let mut reply = Reply::empty(StatusCode::GATEWAY_TIMEOUT);
            reply.tag("CACHE_MISS", &site.hostname);
            return Ok(reply);
        }
        let can_share = self.local
            && !controls.contains_key("no-store")
            && (!request.headers.contains_key(header::AUTHORIZATION)
                || settings.private == Some(true))
            && !request.headers.contains_key(header::IF_NONE_MATCH)
            && !request.headers.contains_key(header::IF_MODIFIED_SINCE);
        let reply = if can_share {
            let (leader, mut receiver) = self.join(site, request, key, settings, cached);
            let reply = receiver
                .wait_for(Option::is_some)
                .await?
                .clone()
                .context("Coalesced fetch ended")?;
            if leader || shareable(&reply) {
                reply
            } else {
                let cached = read(site, store, key, &request.path).await;
                self.refresh(site, store, request, key, settings, cached)
                    .await
            }
        } else {
            self.refresh(site, store, request, key, settings, cached)
                .await
        };
        Ok(conditional(site, request, reply))
    }

    fn join(
        &self,
        site: &Arc<Site>,
        request: &ProxyRequest,
        key: &str,
        settings: &CacheSettings,
        cached: Option<Entry>,
    ) -> (bool, watch::Receiver<Option<Reply>>) {
        let mut flights = self.flights.lock().expect("cache coalescing state");
        if let Some(flight) = flights.get(key) {
            return (false, flight.clone());
        }
        let (sender, receiver) = watch::channel(None);
        flights.insert(key.to_owned(), receiver.clone());
        let key = key.to_owned();
        let site = site.clone();
        let request = request.clone();
        let settings = settings.clone();
        tokio::spawn(async move {
            if let (Some(cache), Some(store)) = (&site.cache, &site.store) {
                let reply = cache
                    .refresh(&site, store, &request, &key, &settings, cached)
                    .await;
                let mut flights = cache.flights.lock().expect("cache coalescing state");
                flights.remove(&key);
                sender.send_replace(Some(reply));
            }
        });
        (true, receiver)
    }

    async fn refresh(
        &self,
        site: &Site,
        store: &Store,
        request: &ProxyRequest,
        key: &str,
        settings: &CacheSettings,
        mut cached: Option<Entry>,
    ) -> Reply {
        let controls = directives(&request.headers);
        let mut lease = None;
        if let Some(options) = &self.distributed {
            let lock_key = format!("{key}.lock");
            let token = format!("{:032x}", rand::random::<u128>());
            for attempt in 0..options.retry_count.max(1) {
                match store.acquire(&lock_key, &token, self.lock_ttl).await {
                    Ok(true) => {
                        lease = Some(Lease {
                            key: lock_key,
                            token,
                        });
                        // A different instance may have completed between our initial
                        // cache read and lock acquisition.
                        cached = read(site, store, key, &request.path).await.or(cached);
                        if let Some(age) = cached
                            .as_ref()
                            .and_then(|entry| entry.reusable_age(&controls))
                            && let Some(entry) = cached
                        {
                            if let Some(lease) = &lease {
                                let _ = store.release(&lease.key, &lease.token).await;
                            }
                            return cached_hit(entry, site, age, "CACHE_HIT");
                        }
                        break;
                    }
                    Ok(false) => {}
                    Err(error) => {
                        tracing::warn!(%error, origin = site.id, "Redis cache lock acquisition failed");
                        if let Some(reply) = self.redis_outage(site, store) {
                            return reply;
                        }
                        if store.is_open() {
                            break;
                        }
                    }
                }
                if attempt + 1 < options.retry_count {
                    let jitter = rand::random_range(0..=options.retry_jitter);
                    tokio::time::sleep(Duration::from_millis(
                        options.retry_delay.saturating_add(jitter),
                    ))
                    .await;
                    cached = read(site, store, key, &request.path).await.or(cached);
                    if let Some(age) = cached
                        .as_ref()
                        .and_then(|entry| entry.reusable_age(&controls))
                        && let Some(entry) = cached
                    {
                        return cached_hit(entry, site, age, "CACHE_HIT");
                    }
                }
            }
            if lease.is_none() {
                let mut reply = Reply::error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    site.expose_errors,
                    "Cache lock acquisition failed",
                );
                reply.tag("CACHE_NO_LOCK", &site.hostname);
                return reply;
            }
        }

        let validation = cached.as_ref().and_then(Entry::validation);
        let request_time = unix_now();
        let result = site.fetch(request, validation).await;
        let expiry = lease.as_ref().map(Lease::pair);
        let reply = match result {
            Ok(reply) => {
                self.save(
                    site,
                    store,
                    request,
                    key,
                    settings,
                    cached,
                    &controls,
                    request_time,
                    reply,
                    expiry,
                )
                .await
            }
            Err(failure) => {
                let had_cached_entry = cached.is_some();
                if let Some(entry) = cached.filter(|entry| {
                    let directives = directives(&entry.reply.headers);
                    !directives.contains_key("must-revalidate")
                        && !directives.contains_key("proxy-revalidate")
                }) {
                    let age = entry.age();
                    cached_hit(entry, site, age, "CACHE_HIT_NOT_REVALIDATED_STALE")
                } else {
                    let mut reply = Reply::empty(failure.status);
                    if let Some(retry) = failure.retry_after {
                        reply.headers.insert(header::RETRY_AFTER, retry);
                    }
                    let status = if had_cached_entry {
                        "CACHE_HIT_NOT_REVALIDATED"
                    } else {
                        "CACHE_FAILED_MISS"
                    };
                    reply.tag(status, &site.hostname);
                    reply
                }
            }
        };
        if let Some(lease) = lease
            && let Err(error) = store.release(&lease.key, &lease.token).await
        {
            tracing::warn!(%error, origin = site.id, "Redis cache lock release failed");
        }
        reply
    }

    #[allow(clippy::too_many_arguments)]
    async fn save(
        &self,
        site: &Site,
        store: &Store,
        request: &ProxyRequest,
        key: &str,
        settings: &CacheSettings,
        cached: Option<Entry>,
        controls: &Directives,
        request_time: i64,
        mut reply: Reply,
        expiry: Option<(&str, &str)>,
    ) -> Reply {
        let response_time = unix_now();
        let response_controls = directives(&reply.headers);
        if (response_controls.contains_key("no-store")
            || unqualified(&response_controls, "private"))
            && let Err(error) = store.unlink_cache_entry(key, expiry).await
        {
            tracing::warn!(%error, origin = site.id, "Redis cache eviction failed");
        }

        let had_cached_response = cached.is_some();
        let status = if reply.status == StatusCode::NOT_MODIFIED
            && let Some(mut cached) = cached
        {
            for name in reply
                .headers
                .keys()
                .filter(|name| *name != header::CONTENT_LENGTH)
            {
                cached.reply.headers.remove(name);
                for value in reply.headers.get_all(name) {
                    cached.reply.headers.append(name.clone(), value.clone());
                }
            }
            cached.request_time = request_time;
            cached.response_time = response_time;
            reply = cached.reply.clone();
            if !controls.contains_key("no-store")
                && storable(
                    &cached.reply,
                    request,
                    settings,
                    &directives(&cached.reply.headers),
                )
            {
                write(site, store, key, &request.path, cached, expiry).await;
            }
            "CACHE_HIT_REVALIDATED_304"
        } else if had_cached_response {
            "CACHE_HIT_REVALIDATED"
        } else {
            "CACHE_MISS"
        };

        if status != "CACHE_HIT_REVALIDATED_304"
            && !controls.contains_key("no-store")
            && storable(&reply, request, settings, &response_controls)
        {
            let entry = Entry {
                reply: reply.clone(),
                request_time,
                response_time,
                ttl: settings.ttl,
            };
            write(site, store, key, &request.path, entry, expiry).await;
        }
        reply.tag(status, &site.hostname);
        reply
    }

    fn redis_outage(&self, site: &Site, store: &Store) -> Option<Reply> {
        if !(self.disable_origin_on_outage && store.is_open()) {
            return None;
        }
        let mut reply = Reply::error(
            StatusCode::SERVICE_UNAVAILABLE,
            site.expose_errors,
            "Redis is temporarily unavailable",
        );
        reply.tag("CACHE_REDIS_OUTAGE", &site.hostname);
        Some(reply)
    }
}

fn query_key<'a>(path: &'a str, settings: Option<&CacheSettings>) -> std::borrow::Cow<'a, str> {
    let Some((base, query)) = path.split_once('?').filter(|(_, query)| !query.is_empty()) else {
        return path.into();
    };
    let ignored = settings
        .and_then(|settings| settings.ignored_query_params.as_deref())
        .unwrap_or_default();
    let mut pairs: Vec<_> = url::form_urlencoded::parse(query.as_bytes())
        .filter(|(key, _)| !ignored.iter().any(|name| name == key))
        .collect();
    if pairs.is_empty() {
        return base.into();
    }
    let query = if settings.is_some_and(|settings| settings.sort_query_params == Some(true)) {
        pairs.sort_by(|(key, _), (other, _)| COLLATOR.compare(key, other));
        pairs
            .into_iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join("&")
    } else {
        url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs)
            .finish()
    };
    format!("{base}?{query}").into()
}

async fn read(site: &Site, store: &Store, key: &str, path: &str) -> Option<Entry> {
    let result = async {
        let Some(raw) = store.json_get(key).await? else {
            return Ok(None);
        };
        let mut entry = Entry::decode(raw)?;
        site.bff.apply(
            Phase::CacheResponse,
            path,
            Some(entry.reply.status),
            &mut entry.reply.headers,
            &mut entry.reply.body,
        )?;
        Ok::<_, anyhow::Error>(Some(entry))
    }
    .await;
    match result {
        Ok(entry) => entry,
        Err(error) => {
            tracing::warn!(%error, origin = site.id, "Redis cache read failed");
            None
        }
    }
}

async fn write(
    site: &Site,
    store: &Store,
    key: &str,
    path: &str,
    mut entry: Entry,
    lease: Option<(&str, &str)>,
) {
    let result = async {
        clean_qualified_headers(&mut entry.reply.headers);
        site.bff.apply(
            Phase::CacheRequest,
            path,
            Some(entry.reply.status),
            &mut entry.reply.headers,
            &mut entry.reply.body,
        )?;
        // Keep the wire format portable with dev. Binary resources can still be proxied.
        if let Ok(body) = std::str::from_utf8(&entry.reply.body) {
            store
                .write(
                    key,
                    entry.encode(body)?,
                    entry.ttl.unwrap_or_default(),
                    lease,
                )
                .await?;
        }
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(%error, origin = site.id, "Redis cache write failed");
    }
}

impl Entry {
    fn decode(raw: Vec<u8>) -> Result<Self> {
        let raw = Bytes::from(raw);
        let doc: Document<'_> = serde_json::from_slice(&raw)?;
        let body = match doc.body {
            Cow::Borrowed(body) => raw.slice_ref(body.as_bytes()),
            Cow::Owned(body) => Bytes::from(body),
        };
        let mut headers = HeaderMap::new();
        for (name, value) in doc.headers {
            let name = HeaderName::from_bytes(name.as_bytes())?;
            match value {
                Value::Array(items) => {
                    for item in items {
                        append_legacy_header(&mut headers, &name, item)?;
                    }
                }
                item => append_legacy_header(&mut headers, &name, item)?,
            }
        }
        Ok(Self {
            reply: Reply {
                status: StatusCode::from_u16(doc.status_code)?,
                headers,
                body,
            },
            request_time: doc.request_time,
            response_time: doc.response_time,
            ttl: doc.ttl,
        })
    }

    fn encode(&self, body: &str) -> Result<Vec<u8>> {
        let mut headers = Map::new();
        for name in self.reply.headers.keys() {
            let values: Vec<_> = self
                .reply
                .headers
                .get_all(name)
                .iter()
                .map(|value| {
                    Value::String(value.as_bytes().iter().copied().map(char::from).collect())
                })
                .collect();
            let value = if values.len() == 1 {
                values.into_iter().next().unwrap_or_default()
            } else {
                Value::Array(values)
            };
            headers.insert(name.as_str().to_owned(), value);
        }
        Ok(serde_json::to_vec(&Document {
            status_code: self.reply.status.as_u16(),
            body: body.into(),
            headers,
            request_time: self.request_time,
            response_time: self.response_time,
            ttl: self.ttl,
        })?)
    }

    fn age(&self) -> i64 {
        let age = self
            .reply
            .headers
            .get(header::AGE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or_default()
            .max(0);
        let date = header_date(&self.reply.headers, header::DATE)
            .map(unix_time)
            .unwrap_or(self.response_time);
        let apparent = self.response_time.saturating_sub(date);
        let delay = self.response_time.saturating_sub(self.request_time);
        let elapsed = unix_now().saturating_sub(self.response_time);
        apparent
            .max(age.saturating_add(delay))
            .saturating_add(elapsed)
            .max(0)
    }

    fn reusable_age(&self, request: &Directives) -> Option<i64> {
        let controls = directives(&self.reply.headers);
        if request.contains_key("no-cache")
            || unqualified(&controls, "no-cache")
            || self.reply.headers.contains_key(header::VARY)
        {
            return None;
        }
        let lifetime = seconds(&controls, "s-maxage")
            .or_else(|| seconds(&controls, "max-age"))
            .or_else(|| {
                let expires = unix_time(header_date(&self.reply.headers, header::EXPIRES)?);
                let date = unix_time(header_date(&self.reply.headers, header::DATE)?);
                Some(expires.saturating_sub(date))
            })
            .unwrap_or_default();
        let age = self.age();
        let remaining = lifetime.saturating_sub(age);
        let can_serve_stale = !controls.contains_key("must-revalidate")
            && !controls.contains_key("proxy-revalidate")
            && !controls.contains_key("s-maxage");
        if remaining < 0
            && can_serve_stale
            && (unqualified(request, "max-stale")
                || seconds(request, "max-stale")
                    .is_some_and(|max| remaining.saturating_neg() <= max))
        {
            return Some(age);
        }
        (remaining >= 0
            && seconds(request, "max-age").is_none_or(|max| age <= max)
            && seconds(request, "min-fresh").is_none_or(|min| remaining >= min))
        .then_some(age)
    }

    fn validation(&self) -> Option<(HeaderName, HeaderValue)> {
        let headers = &self.reply.headers;
        headers
            .get(header::ETAG)
            .map(|value| (header::IF_NONE_MATCH, value.clone()))
            .or_else(|| {
                headers
                    .get(header::LAST_MODIFIED)
                    .map(|value| (header::IF_MODIFIED_SINCE, value.clone()))
            })
    }
}

fn append_legacy_header(headers: &mut HeaderMap, name: &HeaderName, item: Value) -> Result<()> {
    let bytes = match item {
        Value::String(text) if text.is_ascii() => Bytes::from(text),
        Value::String(text) => text
            .chars()
            .map(|char| u8::try_from(u32::from(char)))
            .collect::<Result<Vec<_>, _>>()?
            .into(),
        Value::Number(_) | Value::Bool(_) => Bytes::from(item.to_string()),
        _ => return Ok(()),
    };
    headers.append(name.clone(), HeaderValue::from_maybe_shared(bytes)?);
    Ok(())
}

fn cached_hit(cached: Entry, site: &Site, age: i64, status: &str) -> Reply {
    let mut reply = cached.reply;
    reply.tag(status, &site.hostname);
    if let Ok(age) = HeaderValue::from_str(&age.to_string()) {
        reply.headers.insert(header::AGE, age);
    }
    reply
}

fn conditional(site: &Site, request: &ProxyRequest, mut reply: Reply) -> Reply {
    let safe = matches!(request.method, Method::GET | Method::HEAD);
    let mut result = None;
    if let Some(precondition) = request
        .headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
    {
        let precondition = precondition.trim();
        let tags: Vec<_> = ETAG
            .find_iter(precondition)
            .map(|tag| tag.as_str())
            .collect();
        let star = matches!(precondition, "*" | "\"*\"");
        if !star
            && (precondition.split(',').any(|tag| tag.trim() == "*") || tags.contains(&"\"*\""))
        {
            let mut invalid = Reply::error(
                StatusCode::BAD_REQUEST,
                site.expose_errors,
                "If-None-Match wildcard cannot appear in a list",
            );
            invalid.tag("CACHE_ERROR_400", &site.hostname);
            return invalid;
        }
        let status = reply
            .headers
            .get(CACHE_STATUS)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        let matching = (star
            && (status.starts_with("CACHE_HIT from")
                || status.starts_with("CACHE_HIT_REVALIDATED_304 from")))
            || reply
                .headers
                .get(header::ETAG)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|etag| tags.iter().any(|tag| weak(tag) == weak(etag)));
        if matching && reply.status.is_success() {
            result = Some(if safe {
                StatusCode::NOT_MODIFIED
            } else {
                StatusCode::PRECONDITION_FAILED
            });
        }
    } else if safe
        && reply.status.is_success()
        && let Some(request_date) = header_date(&request.headers, header::IF_MODIFIED_SINCE)
    {
        let last_modified = header_date(&reply.headers, header::LAST_MODIFIED)
            .or_else(|| header_date(&reply.headers, header::DATE))
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if last_modified != UNIX_EPOCH && last_modified <= request_date {
            result = Some(StatusCode::NOT_MODIFIED);
        }
    }
    if let Some(status) = result {
        let mut conditional = Reply::empty(status);
        if let Some(value) = reply.headers.remove(CACHE_STATUS) {
            conditional.headers.insert(CACHE_STATUS, value);
        }
        conditional.headers.insert(header::DATE, date_now());
        return conditional;
    }
    reply.headers.insert(header::DATE, date_now());
    reply
}

fn weak(tag: &str) -> &str {
    tag.strip_prefix("W/").unwrap_or(tag)
}

type Directives = HashMap<String, Option<String>>;

pub(crate) fn directives(headers: &HeaderMap) -> Directives {
    headers
        .get_all(header::CACHE_CONTROL)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| CACHE_CONTROL.captures_iter(value))
        .map(|value| {
            (
                value[1].to_ascii_lowercase(),
                value
                    .get(2)
                    .map(|value| value.as_str().trim_matches('"').to_owned()),
            )
        })
        .collect()
}

fn seconds(controls: &Directives, key: &str) -> Option<i64> {
    controls
        .get(key)?
        .as_ref()?
        .parse::<i64>()
        .ok()
        .filter(|value| *value >= 0)
}

fn unqualified(controls: &Directives, key: &str) -> bool {
    controls.get(key).is_some_and(Option::is_none)
}

fn clean_qualified_headers(headers: &mut HeaderMap) {
    let controls = directives(headers);
    for directive in ["no-cache", "private"] {
        if let Some(Some(value)) = controls.get(directive) {
            for field in value.split(',').map(str::trim) {
                headers.remove(field);
            }
        }
    }
}

fn shareable(reply: &Reply) -> bool {
    if reply.headers.contains_key(header::VARY) || reply.headers.contains_key(header::SET_COOKIE) {
        return false;
    }
    let controls = directives(&reply.headers);
    !controls.contains_key("no-store") && !unqualified(&controls, "private")
}

fn storable(
    reply: &Reply,
    request: &ProxyRequest,
    settings: &CacheSettings,
    controls: &Directives,
) -> bool {
    reply.status.as_u16() >= 200
        && !matches!(
            reply.status,
            StatusCode::PARTIAL_CONTENT | StatusCode::NOT_MODIFIED
        )
        && !controls.contains_key("no-store")
        && !unqualified(controls, "private")
        && !reply.headers.contains_key(header::VARY)
        && (settings.private == Some(true)
            || (!request.headers.contains_key(header::AUTHORIZATION)
                && !reply.headers.contains_key(header::AUTHORIZATION))
            || controls.contains_key("must-revalidate")
            || controls.contains_key("public")
            || controls.contains_key("s-maxage"))
        && (controls.contains_key("public")
            || reply.headers.contains_key(header::EXPIRES)
            || controls.contains_key("max-age")
            || controls.contains_key("s-maxage"))
}

#[cfg(test)]
mod tests {
    use super::Entry;

    #[test]
    fn unescaped_legacy_body_uses_redis_buffer() {
        let raw = br#"{"statusCode":200,"headers":{},"body":"warm payload","requestTime":0,"responseTime":0}"#.to_vec();
        let offset = std::str::from_utf8(&raw)
            .unwrap()
            .find("warm payload")
            .unwrap();
        let original_body = raw[offset..].as_ptr();
        let entry = Entry::decode(raw).unwrap();
        assert_eq!(entry.reply.body.as_ref(), b"warm payload");
        assert_eq!(entry.reply.body.as_ptr(), original_body);
    }

    #[test]
    fn escaped_legacy_body_and_multi_value_headers_decode() {
        let raw = br#"{"statusCode":200,"headers":{"x-legacy":["plain","\u00e9"]},"body":"{\"name\":\"test\"}","requestTime":0,"responseTime":0}"#.to_vec();
        let entry = Entry::decode(raw).unwrap();
        assert_eq!(entry.reply.body.as_ref(), br#"{"name":"test"}"#);
        let headers: Vec<_> = entry
            .reply
            .headers
            .get_all("x-legacy")
            .iter()
            .map(|value| value.as_bytes())
            .collect();
        assert_eq!(headers, [b"plain".as_slice(), &[0xe9]]);
    }
}
