use std::{env, fs, num::NonZeroUsize, path::PathBuf, sync::OnceLock};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;

use crate::store::Store;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Main {
    pub port: Option<u16>,
    pub metric_server_port: Option<u16>,
    pub max_number_of_workers: Option<usize>,
    pub local_origins_configs: Option<PathBuf>,
    pub origins_configs_keys: Vec<String>,
    pub fastify: ListenerOptions,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct ListenerOptions {
    pub body_limit: Option<usize>,
    pub https: Option<TlsOptions>,
    pub http2: bool,
    pub logger: Value,
    pub router_options: RouterOptions,
    pub connection_timeout: u64,
    pub request_timeout: u64,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct RouterOptions {
    pub case_sensitive: Option<bool>,
    pub ignore_duplicate_slashes: bool,
    pub ignore_trailing_slash: bool,
}

#[derive(Clone, Deserialize)]
pub(crate) struct TlsOptions {
    pub cert: String,
    pub key: String,
    #[serde(default, rename = "allowHTTP1")]
    pub allow_http1: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Origin {
    pub id: String,
    pub prefix: String,
    pub expose_errors: bool,
    pub metrics: bool,
    pub origin: Upstream,
    pub redis: Option<Redis>,
    pub cache: Option<Cache>,
    pub bff: Option<Bff>,
    pub cors: Option<Cors>,
    pub variants_tracker: Option<Variants>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Upstream {
    pub http1x_options: Option<Http1>,
    pub http2_options: Option<Http2>,
    pub agent_options: Option<Agent>,
    pub headers_to_forward: Vec<String>,
    pub headers_to_exclude: Vec<String>,
    pub origin_timeout: Option<i64>,
    pub origin_breaker: bool,
    pub origin_breaker_options: Option<Breaker>,
    pub authentication: Option<Authentication>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Http1 {
    pub protocol: String,
    pub host: String,
    pub hostname: Option<String>,
    pub port: u16,
    pub headers: Value,
    pub auth: Option<String>,
    pub local_address: Option<String>,
    pub socket_path: Option<PathBuf>,
    pub timeout: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Http2 {
    pub authority: String,
    #[serde(default)]
    pub options: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Agent {
    pub keep_alive: bool,
    pub max_free_sockets: usize,
    pub timeout: Option<u64>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Breaker {
    pub enabled: bool,
    pub reset_timeout: u64,
    pub error_threshold_percentage: f64,
    pub rolling_count_timeout: u64,
    pub rolling_count_buckets: usize,
    pub volume_threshold: u64,
    pub allow_warm_up: bool,
    pub capacity: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Redis {
    pub redis_options: Value,
    pub read_connections: NonZeroUsize,
    pub redis_timeout: Option<i64>,
    pub redis_breaker: bool,
    pub redis_breaker_options: Option<Breaker>,
    pub disable_origin_on_redis_outage: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Cache {
    pub enabled: bool,
    pub purge_path: String,
    pub purge_token: Option<String>,
    pub include_origin_id_in_cache_key: bool,
    pub local_requests_coalescing: bool,
    pub distributed_requests_coalescing: bool,
    pub distributed_requests_coalescing_options: Option<LockOptions>,
    pub default_cache_settings: CacheSettings,
    pub cacheables: Vec<Cacheable>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LockOptions {
    #[serde(rename = "lockTTL")]
    pub ttl: i64,
    pub retry_count: u32,
    pub retry_delay: u64,
    pub retry_jitter: u64,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct CacheSettings {
    pub methods: Option<Vec<String>>,
    pub private: Option<bool>,
    pub ttl: Option<i64>,
    pub sort_query_params: Option<bool>,
    pub ignored_query_params: Option<Vec<String>>,
}

impl CacheSettings {
    pub fn overlay(self, defaults: &Self) -> Self {
        Self {
            methods: self.methods.or_else(|| defaults.methods.clone()),
            private: self.private.or(defaults.private),
            ttl: self.ttl.or(defaults.ttl),
            sort_query_params: self.sort_query_params.or(defaults.sort_query_params),
            ignored_query_params: self
                .ignored_query_params
                .or_else(|| defaults.ignored_query_params.clone()),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Cacheable {
    pub url_pattern: String,
    #[serde(default)]
    pub cache_settings: CacheSettings,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Authentication {
    pub enabled: bool,
    pub scheme: String,
    pub realm: Option<String>,
    pub bearer: Option<Bearer>,
    pub id_transformation: Option<IdTransformation>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Bearer {
    pub claim: String,
    pub decryption_key: Option<String>,
    pub allow_unsigned: bool,
    pub verify_jwt_signature: bool,
    pub jwks_uri: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct IdTransformation {
    pub prefix: String,
    pub suffix: String,
    pub hash: Option<IdHash>,
}

#[derive(Deserialize)]
pub(crate) struct IdHash {
    pub enabled: bool,
    pub algorithm: String,
    pub hex: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Bff {
    pub enabled: bool,
    #[serde(default)]
    pub actions_libraries: serde_json::Map<String, Value>,
    #[serde(default)]
    pub transformations: Vec<Transformation>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Transformation {
    pub url_pattern: String,
    pub actions: Vec<Action>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
pub(crate) enum Phase {
    ClientRequest,
    ClientResponse,
    OriginRequest,
    OriginResponse,
    CacheRequest,
    CacheResponse,
    VariantsTracker,
    CacheKeyGeneration,
}

#[derive(Deserialize)]
pub(crate) struct Action {
    pub phase: Phase,
    pub uses: String,
    #[serde(default)]
    pub with: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Variants {
    pub enabled: bool,
    #[serde(default)]
    pub url_patterns: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Cors {
    pub enabled: bool,
    pub origin: Value,
    pub methods: Option<Vec<String>>,
    pub allowed_headers: Option<Vec<String>>,
    pub exposed_headers: Option<Vec<String>>,
    pub credentials: Option<bool>,
    pub max_age: Option<i64>,
    pub preflight_continue: Option<bool>,
    pub options_success_status: Option<u16>,
    pub preflight: Option<bool>,
    pub strict_preflight: Option<bool>,
}

struct Schema {
    doc: Value,
    validator: jsonschema::Validator,
}

impl Schema {
    fn new(source: &str) -> Result<Self> {
        let doc = serde_json::from_str(source)?;
        let validator =
            jsonschema::draft7::new(&doc).map_err(|error| anyhow::anyhow!("{error}"))?;
        Ok(Self { doc, validator })
    }

    fn parse<T: DeserializeOwned>(&self, mut doc: Value) -> Result<T> {
        if let Err(error) = self.validator.validate(&doc) {
            bail!("Invalid configuration at {}", error.instance_path);
        }
        defaults(&mut doc, &self.doc, &self.doc);
        Ok(serde_json::from_value(doc)?)
    }
}

// Only the schema's properties and items carry defaults. Conditional branches
// constrain validity and were evaluated against the supplied document above.
fn defaults(value: &mut Value, schema: &Value, root: &Value) {
    let definition = schema["$ref"]
        .as_str()
        .and_then(|reference| root.pointer(reference.strip_prefix('#')?))
        .unwrap_or(schema);
    if let (Some(object), Some(properties)) =
        (value.as_object_mut(), definition["properties"].as_object())
    {
        for (name, property) in properties {
            if let Some(default) = property.get("default") {
                object
                    .entry(name.clone())
                    .or_insert_with(|| default.clone());
            }
            if let Some(member) = object.get_mut(name) {
                defaults(member, property, root);
            }
        }
    }
    if let Some(items) = value.as_array_mut() {
        for item in items {
            defaults(item, &definition["items"], root);
        }
    }
}

pub(crate) fn path() -> PathBuf {
    env::var_os("SPEEDIS_CONFIG_FILE").map_or_else(|| "conf/speedis.json".into(), PathBuf::from)
}

fn read(path: &std::path::Path) -> Result<Value> {
    let raw = fs::read(path).with_context(|| format!("Reading {}", path.display()))?;
    serde_json::from_slice(&raw).with_context(|| format!("Parsing {}", path.display()))
}

fn configuration_store() -> Result<redis::Client> {
    if let Ok(url) = env::var("REDIS_URL") {
        return redis::Client::open(url).context("Invalid configuration store address");
    }
    let options = serde_json::json!({
        "socket": {
            "host": env::var("REDIS_HOST").ok(),
            "port": env::var("REDIS_PORT").ok().map(|value| value.parse::<u16>()).transpose()?,
        },
        "username": env::var("REDIS_USER").ok(),
        "password": env::var("REDIS_PASS").ok(),
        "database": env::var("REDIS_DB").ok().map(|value| value.parse::<u32>()).transpose()?,
    });
    crate::store::client(&options)
}

pub(crate) fn from_redis() -> bool {
    env::var_os("USE_REDIS_CONFIG").is_some_and(|value| !value.is_empty())
}

pub(crate) fn local_main() -> Result<Main> {
    let path = path();
    let value = if path.is_file() || env::var_os("SPEEDIS_CONFIG_FILE").is_some() {
        read(&path)?
    } else {
        serde_json::json!({})
    };
    parse_main(value)
}

fn parse_main(value: Value) -> Result<Main> {
    let schema = Schema::new(include_str!("../schemas/main.schema.json"))?;
    schema.parse(value).context("Loading main configuration")
}

pub(crate) fn parse_origin(value: Value) -> Result<Origin> {
    static SCHEMA: OnceLock<Schema> = OnceLock::new();
    let schema = SCHEMA.get_or_init(|| {
        Schema::new(include_str!("../schemas/origin.schema.json"))
            .expect("embedded origin schema must be valid")
    });
    schema.parse(value)
}

pub(crate) async fn load(local: Option<Main>) -> Result<(Main, Vec<Origin>)> {
    let (main, sources) = if let Some(main) = local {
        let dir = main
            .local_origins_configs
            .as_deref()
            .unwrap_or_else(|| std::path::Path::new("conf/origins"));
        let mut files = fs::read_dir(dir)
            .with_context(|| format!("Reading {}", dir.display()))?
            .collect::<std::io::Result<Vec<_>>>()?;
        files.sort_by_key(|file| file.file_name());
        let sources = files
            .into_iter()
            .filter_map(|file| {
                let path = file.path();
                (path.extension().is_some_and(|ext| ext == "json"))
                    .then(|| (path.display().to_string(), read(&path)))
            })
            .collect::<Vec<_>>();
        (main, sources)
    } else {
        let store =
            Store::connect(configuration_store()?, Some(5_000), None, NonZeroUsize::MIN).await?;
        let key =
            env::var("SPEEDIS_CONFIG_KEY").unwrap_or_else(|_| "speedis:config:main".to_owned());
        let value = store
            .json_get(&key)
            .await?
            .with_context(|| format!("Missing RedisJSON configuration key {key}"))?;
        let main = parse_main(serde_json::from_slice(&value)?)?;
        let mut sources = Vec::new();
        for key in &main.origins_configs_keys {
            let result = async {
                let value = store
                    .json_get(key)
                    .await?
                    .context("Missing RedisJSON origin configuration")?;
                Ok(serde_json::from_slice(&value)?)
            }
            .await;
            sources.push((key.clone(), result));
        }
        (main, sources)
    };
    let origins = sources
        .into_iter()
        .filter_map(|(source, result)| match result.and_then(parse_origin) {
            Ok(origin) => Some(origin),
            Err(error) => {
                eprintln!("Skipping invalid origin configuration {source}: {error}");
                None
            }
        })
        .collect();
    Ok((main, origins))
}
