# Speedis configuration reference

Speedis validates its [main JSON configuration](../schemas/main.schema.json) and [per-origin configuration](../schemas/origin.schema.json) at startup. The main file controls the listeners and Tokio runtime. Each origin defines an upstream and its cache, BFF and CORS settings.

The Rust service accepts the existing Speedis JSON files and RedisJSON cache documents. Older Node-specific options can still pass schema validation for compatibility with files shared across branches. The settings used by Speedis are listed below.

Both layers can be loaded either from local JSON files or remotely from a Redis database. Selection is driven by environment variables (see [Environment variables](#environment-variables-for-redis-connection)).

Built-in BFF actions keep their existing names. JSON selectors use RFC 9535 JSONPath, and custom JavaScript actions require a Rust implementation. Cache entries store UTF-8 response bodies in the legacy RedisJSON layout. Speedis forwards non-UTF-8 bodies byte for byte.

## Table of contents

- [Loading configuration](#loading-configuration)
  - [Environment variables for Redis connection](#environment-variables-for-redis-connection)
  - [Loading configurations into Redis](#loading-configurations-into-redis)
- [Main configuration (`speedis.json`)](#main-configuration-speedisjson)
  - [Fastify options](#fastify-options)
- [Origin configuration](#origin-configuration)
  - [Origin configuration object](#origin-configuration-object)
    - [`http1xOptions`](#http1xoptions)
    - [`http2Options`](#http2options)
    - [`agentOptions`](#agentoptions)
    - [Circuit-breaker options](#circuit-breaker-options)
    - [Origin authentication](#origin-authentication)
  - [BFF configuration object](#backend-for-frontend-bff-configuration-object)
  - [Variant Tracker](#variant-tracker)
  - [Cache configuration object](#cache-configuration-object)
  - [Redis configuration object](#redis-configuration-object)
  - [CORS configuration object](#cors-configuration-object)

---

## Loading configuration

If the `USE_REDIS_CONFIG` environment variable is **not** set, Speedis tries to read the main configuration from the local file `./conf/speedis.json`.

If the `USE_REDIS_CONFIG` environment variable **is** set (any truthy value), Speedis connects to Redis to fetch the main configuration from a JSON stored at the key defined by `SPEEDIS_CONFIG_KEY` (default `speedis:config:main`).

If the default local main file is absent, Speedis uses built-in defaults. An invalid main file, a missing explicit main file, or a missing Redis main key aborts startup. Invalid per-origin JSON documents are logged and skipped.

### Environment variables for Redis connection

When `USE_REDIS_CONFIG` is enabled, Speedis needs a few environment variables to know how to reach the Redis instance that holds its configuration (and which key inside it to read). The full list — `USE_REDIS_CONFIG`, `SPEEDIS_CONFIG_KEY`, `REDIS_URL`, `REDIS_HOST` / `REDIS_PORT` / `REDIS_DB` / `REDIS_USER` / `REDIS_PASS` — is documented in a single place: see [EnvironmentVariables.md](./EnvironmentVariables.md).

> **Reminder:** those variables only configure the **configuration store**. The Redis instance used as the cache backend is configured per-origin under [`redis.redisOptions`](#redis-configuration-object) and is fully independent.

#### Loading configurations into Redis

The repository includes a helper script that uploads the local `conf/` tree into Redis using the key layout expected by Speedis:

| Source file | Redis key |
|---|---|
| `conf/speedis.json` | `speedis:config:main` |
| `conf/origins/<name>.json` | `speedis:config:origins:<name>` |

The origin key is derived from the filename (without the `.json` extension), not from the `id` field inside the JSON — so file naming matters when configuring `originsConfigsKeys`.

Usage:
```bash
# From inside Docker Compose / Kubernetes (default REDIS_URL=redis://redis:6379)
./conf/loadConfigsToRedis.sh

# From the host machine pointing at a local Redis
REDIS_URL=redis://localhost:6379 ./conf/loadConfigsToRedis.sh
```

The script iterates over every `*.json` file in `conf/origins/`, so adding a new origin only requires dropping its file there and re-running the script.

---

## Main configuration (`speedis.json`)

The following table describes every supported field of the main configuration object. Unless stated otherwise the field is optional. Fields with a default in the **Default** column are provided by the bundled schemas.

| Field | Type | Mandatory | Default | Description |
|-------|------|-----------|---------|-------------|
| `maxNumberOfWorkers` | Integer | No | Available CPU parallelism | Upper bound on Tokio worker threads. |
| `port` | Number | No | `3001` | TCP port the main HTTP/HTTPS service listens on (bound on `::`, i.e. all interfaces, IPv4 + IPv6). |
| `fastify` | Object | No | — | Existing JSON field for [Axum listener options](#fastify-options). |
| `metricServerPort` | Integer | No | `3003` | TCP port for the separate Prometheus metrics endpoint. |
| `metricServerLogLevel` | String | No | `"info"` | Legacy configuration field. The Rust process uses the same log filter for both listeners. |
| `localOriginsConfigs` | String \| `null` | No | `null` | Directory where per-origin JSON files live when `USE_REDIS_CONFIG` is **not** set. `null` resolves to `conf/origins/` under the working directory; a relative path is resolved against the working directory; absolute paths are used as-is. Ignored when origin configs are loaded from Redis. |
| `originsConfigsKeys` | [String] | Yes when `USE_REDIS_CONFIG` is set | `[]` | List of Redis keys, each one holding a JSON document with a single origin configuration. Speedis loads them in array order. |

> **Validation note:** the schema sets `additionalProperties: false`. Any unknown field at the top level aborts startup with a validation error.

### Fastify options

The Rust listener uses these fields from the existing `fastify` object.

| Field | Default | Behavior |
|---|---|---|
| `http2` | `false` | Enables HTTP/2. |
| `https` | `null` | Accepts inline PEM strings in `key` and `cert`. Set `allowHTTP1: true` to negotiate HTTP/1.1 alongside HTTP/2 over TLS. |
| `connectionTimeout` | `0` | HTTP/1 request header read timeout in milliseconds. Zero uses Hyper's default. |
| `requestTimeout` | `0` | Request body read timeout in milliseconds. Zero disables the body timeout. |
| `bodyLimit` | `1048576` | Maximum request body size in bytes. |
| `logger.level` | `info` | Default log filter. Set `RUST_LOG` to override it. |
| `routerOptions` | — | Supports `caseSensitive`, `ignoreDuplicateSlashes`, and `ignoreTrailingSlash`. |

Example TLS configuration with both HTTP versions enabled.

```json
  "fastify": {
      "http2": true,
      "https": {
        "allowHTTP1": true,
        "key":  "-----BEGIN PRIVATE KEY-----\nMIIE ... 74A==\n-----END PRIVATE KEY-----\n",
        "cert": "-----BEGIN CERTIFICATE-----\nMIID ... 5jo\n-----END CERTIFICATE-----\n"
      }
  },
```

The certificates for Speedis can be generated using the following command.
```sh
./conf/generate_certificate.sh
```

You can then generate the fastify.https.key and fastify.https.cert attributes with the command:
```sh
./conf/dump_certificate.sh
```

Here’s an example of an HTTP2 request:
```sh
curl -kv --http2 --resolve speedis.localhost:3001:127.0.0.1 'https://speedis.localhost:3001/cache/mocks/public/items/real-betis?delay=300&cc=public,max-age=10'
```

---

## Origin configuration

Each origin is described by an independent JSON document, located either in `conf/origins/<name>.json` (when loading from disk) or in a Redis key listed by `main.originsConfigsKeys` (when `USE_REDIS_CONFIG` is set). Speedis dispatches incoming traffic to the longest matching origin prefix.

The schema for an origin sets `additionalProperties: false`; any field not listed below aborts the load of that specific origin (Speedis logs the error and continues with the rest).

### Top-level fields

| Field | Type | Mandatory | Default | Description |
|-------|------|-----------|---------|-------------|
| `id` | String | Yes | — | Stable identifier of the origin. Used in logs, metrics (`origin` label) and — unless disabled via `cache.includeOriginIdInCacheKey: false` — as the first segment of the Redis cache key. |
| `prefix` | String | Yes | — | URL path prefix used to route incoming requests to this origin (e.g. `/cache`). When the request reaches the origin, this prefix is stripped from the path. |
| `logLevel` | String | No | `"info"` | Legacy field. The Rust process uses the global tracing filter. |
| `exposeErrors` | Boolean | No | `false` | When `true`, Speedis includes a descriptive `msg` field in the JSON response body of internal error responses (e.g. 500 / 503 / 504). Leave it as `false` in production to avoid leaking internal details. |
| `metrics` | Boolean | No | `true` | Enables Prometheus metrics (`speedis_http_requests_total`, `speedis_http_responses_total`, `speedis_http_responses_duration`, `speedis_tcp_connections`) for this origin. |
| `origin` | Object | Yes | — | [Upstream connection and authentication settings](#origin-configuration-object). |
| `cors` | Object | No | — | Per-origin [CORS policy](#cors-configuration-object). |
| `bff` | Object | No | — | [Backend-For-Frontend transformations](#backend-for-frontend-bff-configuration-object) applied at various phases of the request lifecycle. |
| `variantsTracker` | Object | No | — | [Variant Tracker](#variant-tracker) settings — counts how many distinct response shapes a URL produces. |
| `cache` | Object | No | — | [Cache configuration object](#cache-configuration-object). |
| `redis` | Object | Conditional | — | [Redis configuration object](#redis-configuration-object). **Required** whenever `cache` or `variantsTracker` is present and enabled (validated by a root-level conditional rule in the schema). |

### Origin configuration object

This object describes how Speedis talks to the upstream server. The schema enforces a few mutually-exclusive constraints:

- Exactly **one** of `http1xOptions` or `http2Options` must be present (validated with `oneOf`).
- `agentOptions` is only valid when `http1xOptions` is used (HTTP/2 manages its own sessions).
- When `originBreaker` is `true`, `originBreakerOptions` is required.

| Field | Type | Mandatory | Default | Description |
|-------|------|-----------|---------|-------------|
| `http1xOptions` | Object | Conditional | — | Connection options for an [HTTP/1 upstream](#http1xoptions). |
| `http2Options` | Object | Conditional | — | Connection options for an [HTTP/2 upstream](#http2options). |
| `agentOptions` | Object | No (HTTP/1 only) | — | [Connection pooling options](#agentoptions). |
| `headersToForward` | [String] | No | `["*"]` | Whitelist of incoming client headers to forward upstream. Special value `"*"` forwards every client header. |
| `headersToExclude` | [String] | No | `[]` | Blacklist applied **after** the whitelist. Special value `"*"` excludes every header (overrides `headersToForward`). |
| `originTimeout` | Integer | No | — | Maximum time in **milliseconds** allowed for a single request to the origin. When the timeout fires, Speedis aborts the request and the error is reported as `ETIMEDOUT` (mapped to HTTP `504`). |
| `originBreaker` | Boolean | No | `false` | Enables the upstream circuit breaker. |
| `originBreakerOptions` | Object | Yes when `originBreaker` is `true` | — | Tuning options for the circuit breaker. See [Circuit-breaker options](#circuit-breaker-options). |
| `authentication` | Object | Yes when any `cacheable` is `private` | — | Describes how Speedis extracts a stable user identifier from incoming requests in order to build per-user cache keys. See [Origin authentication](#origin-authentication). |

#### `http1xOptions`

The HTTP/1 client uses `protocol` (`http:` by default), `host` (`localhost`), `port` (80), and optional `hostname` to override `host`. Configure `headers` to override forwarded headers, `auth` for upstream Basic credentials, `socketPath` for a Unix socket, or `localAddress` for the outgoing address. `timeout` supplies a request timeout in milliseconds if `originTimeout` is unset. The inbound request determines the method and path.

#### `http2Options`

Set `authority` to the upstream authority, such as `https://mocks:3030` or `http://example.local:8080` for h2c. Supported `options` include `ca` (inline PEM), `rejectUnauthorized`, and `timeout` (milliseconds, overridden by `originTimeout`).

#### `agentOptions`

For HTTP/1, `keepAlive` enables reuse of idle upstream connections and `maxFreeSockets` caps them per origin (256 by default). `timeout` bounds connection setup in milliseconds.

#### Circuit-breaker options

`originBreakerOptions` and `redisBreakerOptions` use the same settings.

| Field | Default | Behavior |
|---|---|---|
| `enabled` | `true` | Enables the configured breaker. |
| `resetTimeout` | `30000` | Time in milliseconds before a half-open probe. |
| `rollingCountTimeout` | `10000` | Failure tracking window in milliseconds. |
| `rollingCountBuckets` | `10` | Number of buckets in the rolling window. |
| `capacity` | `9007199254740991` | Maximum concurrent calls. |
| `errorThresholdPercentage` | `50` | Failure percentage above which the circuit opens. |
| `volumeThreshold` | `0` | Minimum calls before evaluating the threshold. |
| `allowWarmUp` | `false` | Defer evaluation through the first rolling window. |

An open origin breaker returns HTTP 503 with `Retry-After` when Speedis cannot serve a cached response.

#### Origin authentication

When cache entries are configured as `private` (per-user caching), the user identifier becomes part of the cache key. Speedis performs **passive** authentication: it never runs a login flow, it only extracts the user identifier from credentials that the caller (typically an upstream API gateway) has already validated. Supported schemes follow [RFC 7235](https://www.rfc-editor.org/rfc/rfc7235.html) / [IANA registry](https://www.iana.org/assignments/http-authschemes/http-authschemes.xhtml).

When the extraction fails for a request targeting a `private` resource, Speedis responds with `401 Unauthorized` and a `WWW-Authenticate` header constructed from `scheme` and `realm`.

| Field | Type | Mandatory | Default | Description |
|-------|------|-----------|---------|-------------|
| `enabled` | Boolean | No | `true` | Enables passive identity extraction for private rules. |
| `scheme` | String | No | `"Basic"` | Authentication scheme expected in the `Authorization` header. Supported values: `"Basic"`, `"Bearer"`. |
| `realm` | String | No | — | Used in the `WWW-Authenticate` header to tell clients which protected area they failed to access. |
| `bearer` | Object | Yes when `scheme` is `"Bearer"` | — | Bearer-token validation options. See below. |
| `idTransformation` | Object | No | — | How to transform the extracted user identifier before using it in cache keys. See below. |

##### `bearer` — Bearer token validation options

Used only when `scheme` is `"Bearer"`. Speedis supports both **JWS** (signed JWTs, 3 parts) and **JWE** (encrypted JWTs, 5 parts). For JWE the token is decrypted first using `decryptionKey` and then validated as a JWS.

| Field | Type | Mandatory | Default | Description |
|-------|------|-----------|---------|-------------|
| `claim` | String | No | `"sub"` | JWT claim whose value is used as the user identifier. If the claim is missing the request is rejected with 401. |
| `decryptionKey` | String | No | — | Key used to decrypt JWE tokens. **Required when the token is a JWE.** Use a base64url-encoded symmetric key for `dir`, `A*KW`, or `A*GCMKW`. |
| `allowUnsigned` | Boolean | No | `false` | When `true`, JWTs with `alg: "none"` are accepted (their payload is decoded as plain JSON). Use with extreme care. |
| `verifyJwtSignature` | Boolean | No | `true` | When `true`, signatures are verified against `jwksUri` using the configured public keys. Supported algorithms: `RS256`, `RS384`, `RS512`, `ES256`, `ES384`, `ES512`. |
| `jwksUri` | String | Yes when `verifyJwtSignature` is `true` | — | URL of the JSON Web Key Set used to verify signatures. Loaded once at startup via `jose.createRemoteJWKSet`. |

##### `idTransformation` — User-ID transformation options

Caching the raw user identifier is rarely desirable (it can expose PII in Redis dumps). This block lets you hash and/or decorate the identifier before it becomes part of the cache key.

| Field | Type | Mandatory | Default | Description |
|-------|------|-----------|---------|-------------|
| `prefix` | String | No | `""` | Prefix prepended to the (optionally hashed) identifier. |
| `suffix` | String | No | `""` | Suffix appended to the (optionally hashed) identifier. |
| `hash.enabled` | Boolean | No | `true` | Hash the identifier before assembling the cache key. |
| `hash.algorithm` | String | No | `"md5"` | OpenSSL digest name such as `sha256`. |
| `hash.hex` | Boolean | No | `true` | `true` produces a hexadecimal digest; `false` produces a Base64 digest. |

**Order of operations:** `prefix + (hash.enabled ? hash(userId) : userId) + suffix`. When hashing is disabled, `prefix`/`suffix` decorate the raw identifier directly.

##### Purging private entries

Purge requests do **not** carry user credentials (they're issued by trusted server-side callers). To purge a private cache entry, the caller sets the header `X-Speedis-Purge-UserID: <raw-user-id>`. Speedis applies the same `idTransformation` pipeline so the regenerated key matches the stored entry. When the header is missing, the purge falls through and returns `404`. See [`cache.purgeToken`](#cache-fields) for the shared-secret that protects this endpoint.

### Backend-For-Frontend (BFF) configuration object

Speedis can apply transformations to incoming requests and outgoing responses at multiple phases of their lifecycle. The architecture follows a Backend-For-Frontend (BFF) pattern: each origin can present its data in shapes optimized for specific clients without changing the upstream server.

> **`no-transform` semantics:** when the object being transformed carries a `Cache-Control: no-transform` directive, Speedis skips its BFF phases **except** `CacheKeyGeneration` and `VariantsTracker` (those two never produce visible mutations on the wire).

| Field | Type | Mandatory | Default | Description |
|-------|------|-----------|---------|-------------|
| `enabled` | Boolean | No | `true` | Enables BFF action processing for this origin. |
| `actionsLibraries` | Object | No | — | Legacy plugin configuration. Custom actions require a Rust implementation before migrating an origin that uses this field. |
| `transformations` | [Object] | Yes when `enabled !== false` | — | Ordered list of transformation rules. See below. |

#### Transformations configuration

Speedis allows transformations to be applied to requests and responses it handles at different phases of their lifecycle.

##### How Transformations Are Applied

**Important**: All transformations whose `urlPattern` matches the request URL are applied **in the order they appear** in the `transformations` array.

- **Multiple matches**: If a URL matches multiple patterns, all matching transformations are applied sequentially
- **Order matters**: Define specific patterns first, generic patterns last
- **Last wins**: If multiple transformations modify the same property (e.g., a header), the last transformation wins
- **Global transformations**: Use pattern `".*"` at the end to apply transformations to all URLs

**Example**: For URL `/api/users/123`:
```json
"transformations": [
  {"urlPattern": "/api/users/.*", "actions": [...]},  // ✅ Matches - Applied first
  {"urlPattern": "/api/.*", "actions": [...]},        // ✅ Matches - Applied second
  {"urlPattern": ".*", "actions": [...]}              // ✅ Matches - Applied last
]
```
All three transformations are applied in order.

##### Transformation Phases

|Phase|Description|
|-|-|
|`ClientRequest`|Apply transformations to the request received by Speedis from the client.|
|`ClientResponse`|Apply transformations to the response sent by Speedis to the client.|
|`OriginRequest`|Apply transformations to the request sent by Speedis to the origin server.|
|`OriginResponse`|Apply transformations to the response received by Speedis from the origin server.|
|`CacheRequest`|Apply transformations to the cache entry **before** Speedis stores it in Redis. Lets you strip or rewrite fields that should not be persisted (e.g. internal headers).|
|`CacheResponse`|Apply transformations to the cache entry **immediately after** Speedis retrieves it from Redis, before any freshness/validation logic runs.|
|`VariantsTracker`|Apply transformations to the response before calculating its fingerprinting. Theses transformations don't affect to the response sent to the client.|
|`CacheKeyGeneration`|Apply transformations to the incoming request to compute the `bodyFingerprint` — a string derived from the request body that is included as part of the cache key. This enables caching of requests (e.g., POST-based SOAP or GraphQL) where the request body determines the response. Actions in this phase operate on the request object and must set `request.bodyFingerprint`.|

Below is an example of the transformation configuration.
```json
    "transformations": [
        {
            "urlPattern": ".*",
            "actions": [
                {
                    "phase": "OriginRequest",
                    "uses":  "headers:setHeaders",
                    "with": {
                        "x-header": "example of transformation"
                    }         
                }
            ]  
        } 
    ]
```
Note how the action name is composed of two parts separated by the `:` character.
The first part names the built-in library and the second part names the action.
This allows using the same action name in different libraries, avoiding collisions.

Speedis includes four built-in action libraries: `headers`, `json`, `xmlsax` and `xmlxpath`. Each one bundles a set of functions you can reference from a transformation via the `uses` field.

For the full catalog — every built-in action, its parameters and its phase compatibility — see [BffActions.md](./BffActions.md). The list of built-in libraries themselves (source files and purpose) is reproduced at the top of that document.

### Variant Tracker

The Variant Tracker observes the responses Speedis sends for selected URLs and counts how many distinct response shapes they produce, computing an MD5 fingerprint of the body for each variant and incrementing a sorted-set counter in Redis (`vary:<cacheKey>`). It also emits a weak `ETag` header (`W/"<fingerprint>"`) on tracked responses. This is useful to spot endpoints that fragment the cache (one entry per call) without you noticing.

> The Variant Tracker reuses Redis to store its counters, so the `redis` block is mandatory whenever this module is enabled.

| Field | Type | Mandatory | Default | Description |
|-------|------|-----------|---------|-------------|
| `enabled` | Boolean | No | `true` | Enables variant tracking for the configured patterns. |
| `urlPatterns` | [String] | Yes when `enabled !== false` | — | Regular expressions; only requests whose URL matches at least one of them are tracked. |

Within a tracked response you can run BFF transformations under the `VariantsTracker` phase to **normalize** the body before fingerprinting (e.g. drop volatile fields). Those transformations don't affect the response sent to the client; they only shape the input to the MD5 hash.

### Cache configuration object

> **Known limitation:** Speedis currently does **not** cache responses that include a `Vary` header. Such responses are forwarded to the client but never stored. Subsequent requests for the same resource will always be forwarded to the origin. Content negotiation based on request headers (`Accept-Encoding`, `Accept-Language`, `User-Agent`, etc.) is therefore not supported by the cache. See [RFC 9111 §4.1](https://www.rfc-editor.org/rfc/rfc9111.html#name-calculating-cache-keys-with) for the spec behavior.

#### Cache fields

| Field | Type | Mandatory | Default | Description |
|-------|------|-----------|---------|-------------|
| `enabled` | Boolean | No | `true` | Enables caching and purging for this origin. |
| `purgePath` | String | No | `"/purge"` | URL path prefix that turns a `DELETE` request into a cache purge. The effective endpoint is `<origin.prefix><purgePath>...` (e.g. with `prefix: "/cache"` and the default, `DELETE /cache/purge/...`). Wildcard `purge/*` removes entries matched under the origin namespace. Exact purges remove the GET and HEAD entries. |
| `purgeToken` | String | No | — | Shared secret. When set, purge requests must include the header `X-Speedis-Purge-Token: <value>`; otherwise the request is rejected with `401 Unauthorized`. Leaving this field empty leaves the purge endpoint open — only safe when access is restricted upstream (private network, reverse proxy ACL, etc.). |
| `includeOriginIdInCacheKey` | Boolean | No | `true` | When `true`, the origin's `id` becomes the first segment of every cache key. Setting it to `false` makes cache entries shareable across origins that point to the same underlying resource (advanced; you must guarantee global key uniqueness yourself). |
| `defaultCacheSettings` | Object | No | See [defaults](#default-cache-settings-configuration-object) | Default per-URL cache behavior. Merged with each cacheable entry. |
| `localRequestsCoalescing` | Boolean | No | `true` | Within a single Speedis process, requests for the same key wait for the first in-flight request to complete instead of all hitting the origin. |
| `distributedRequestsCoalescing` | Boolean | No | `false` | Adds a Redis-based distributed lock so coalescing also works across Speedis processes and instances. |
| `distributedRequestsCoalescingOptions` | Object | Yes when `distributedRequestsCoalescing` is `true` | — | Lock TTL and retry settings; see [Lock configuration object](#lock-configuration-object). |
| `cacheables` | [Object] | Yes | — | At least one entry. List of URL patterns considered for caching; see [Cacheable configuration object](#cacheable-configuration-object). |

#### Cache key structure

Cache keys are assembled as a colon-joined string with the following segments (in order, omitting segments that don't apply):

1. `opts.id` (only when `includeOriginIdInCacheKey: true`)
2. `userId` (only when the matched cacheable is `private`; already transformed via `idTransformation`)
3. The HTTP method (so `HEAD` and `GET` get separate entries — see [RFC 9111 §3.4](https://www.rfc-editor.org/rfc/rfc9111.html#name-head))
4. `bodyFingerprint` (only when a `CacheKeyGeneration` BFF action sets it, e.g. for SOAP/GraphQL)
5. The URL path and query string with `/` replaced by `:` (after optionally sorting and stripping query params per `sortQueryParams` / `ignoredQueryParams`)

A response with a `Vary` header bypasses storage. The legacy key format can append names and values from a request's `Vary` header.

#### Default cache settings configuration object

`defaultCacheSettings` controls the per-URL cache behavior that applies to every cacheable that doesn't override a given field.

**How defaults are resolved:**

- When you **omit** the `defaultCacheSettings` field entirely, the schema supplies the full baseline: `{ methods: ["GET", "HEAD", "POST"], private: false, ttl: -1, sortQueryParams: true, ignoredQueryParams: [] }`.
- When you **provide** `defaultCacheSettings`, only the keys you spell out are set; the rest stay `undefined` and inherit from each cacheable's `cacheSettings`.
- **Exception:** `methods` has a runtime safety net. If after merging defaults with a cacheable's overrides `methods` is still missing, Speedis silently falls back to `["GET", "HEAD", "POST"]` so the request-method check never throws.

| Field | Type | Mandatory | Default (when whole block omitted) | Description |
|-------|------|-----------|------------------------------------|-------------|
| `methods` | [String] | No | `["GET", "HEAD", "POST"]` | HTTP methods eligible for caching. Allowed values: `GET`, `HEAD`, `POST`, `PUT`, `PATCH`, `DELETE`, `OPTIONS`, `TRACE`. RFC 9111 §3 permits caching non-safe methods (e.g. `POST` for SOAP/GraphQL) when explicit freshness info is provided. |
| `private` | Boolean | No | `false` | When `true`, the response is cached per authenticated user (requires `origin.authentication`). |
| `ttl` | Integer | No | `-1` | Default Redis TTL **in seconds** for cache entries. A nonpositive value leaves the key without an explicit Redis expiry. HTTP headers still determine freshness. |
| `sortQueryParams` | Boolean | No | `true` | When `true`, query-string parameters are sorted alphabetically before being incorporated into the cache key (turns `?a=1&b=2` and `?b=2&a=1` into the same key). |
| `ignoredQueryParams` | [String] | No | `[]` | Query parameters to strip before building the cache key (typical use-case: marketing/tracking params like `utm_source`, `delay`). |

#### Lock configuration object

Used by `distributedRequestsCoalescing` to coordinate which Speedis instance is responsible for refilling a stale cache entry. Speedis acquires a per-key Redis lease. Distributed cache writes and lock release check the lease token.

| Field | Type | Mandatory | Default | Description |
|-------|------|-----------|---------|-------------|
| `lockTTL` | Integer | Yes | — | Time-to-live for the lock in **milliseconds**. If the holder doesn't release it, Redis evicts it automatically when the TTL expires (so a worker that crashes mid-refresh doesn't deadlock the cache). |
| `retryCount` | Integer | Yes | — | How many times other workers retry to acquire the lock before giving up with HTTP `503 CACHE_NO_LOCK`. |
| `retryDelay` | Integer | Yes | — | Base wait between retries in milliseconds. |
| `retryJitter` | Integer | Yes | — | Random jitter (`0..retryJitter` ms) added to each `retryDelay` to spread contention. |

#### Cacheable configuration object

Each entry in `cacheables` matches a subset of URLs and (optionally) overrides the default cache behavior.

| Field | Type | Mandatory | Default | Description |
|-------|------|-----------|---------|-------------|
| `urlPattern` | String | Yes | — | Regular expression compiled with ECMAScript syntax and tested against the request's raw URL (including query string). The first matching entry wins; order is preserved from the JSON array. |
| `cacheSettings` | Object | No | Inherits from `defaultCacheSettings` | Override cache behavior for this URL pattern. Fields not provided are inherited (see [Cache settings object](#cache-settings-object)). |

The schema rejects any other property and requires at least one entry in the array.

#### Cache settings object

This object is used **both** as `cache.defaultCacheSettings` and inside each `cacheable.cacheSettings`. When used inside a cacheable, fields not provided are inherited from `defaultCacheSettings` (using object spread, so the cacheable wins on overlap).

| Field | Type | Mandatory | Default | Description |
|-------|------|-----------|---------|-------------|
| `methods` | [String] | No | Inherits from `defaultCacheSettings.methods` | HTTP methods eligible for caching on this URL pattern. Useful, for example, to enable caching of `POST` requests for SOAP or GraphQL endpoints. |
| `private` | Boolean | No | Inherits / `false` | When `true`, response is cached per authenticated user (forces `origin.authentication` to be enabled — enforced at validation time). |
| `ttl` | Integer | No | Inherits / `-1` | Redis TTL **in seconds**. A nonpositive value leaves the key without an explicit Redis expiry. |
| `sortQueryParams` | Boolean | No | Inherits / `true` | Sort query-string parameters alphabetically when building the cache key. |
| `ignoredQueryParams` | [String] | No | Inherits / `[]` | Query parameters to strip before building the cache key. |

### Redis configuration object

Speedis uses a reconnecting RESP3 connection to Redis with RedisJSON. Configure it per origin for cache storage, locking, and variant counters.

| Field | Default | Behavior |
|---|---|---|
| `redisOptions` | Required | Set `url` to a `redis://` or `rediss://` URL. The alternative fields are `socket.host`, `socket.port`, `socket.path` (Unix), `socket.tls`, `username`, `password`, and `database`. |
| `redisTimeout` | — | Timeout for an individual Redis command in milliseconds. |
| `readConnections` | `2` | Number of independent multiplexed connections serving cache reads for this origin. The first connection also handles writes, locks, purges, and counters. Accepts 1–64. Origins with caching disabled use one connection. |
| `redisBreaker` | `false` | Enable the Redis circuit breaker. |
| `redisBreakerOptions` | — | Required when the breaker is enabled. See [Circuit-breaker options](#circuit-breaker-options). |
| `disableOriginOnRedisOutage` | `false` | Return HTTP 503 with `CACHE_REDIS_OUTAGE` while the Redis breaker is open. |

### CORS configuration object

The `cors` object configures cross-origin requests per origin. Speedis adds these response headers after proxying or looking up the cached response.

| Field | Type | Mandatory | Default | Description |
|-------|------|-----------|---------|-------------|
| `enabled` | Boolean | No | `true` | Enables CORS for this origin. |
| `origin` | Boolean or String or [String] | No | `false` | A boolean enables reflection or disables CORS. A string supplies a fixed response header. An array reflects origins on the list. |
| `methods` | [String] | No | `['GET','HEAD','POST']` | HTTP methods permitted for cross-origin requests. Populates `Access-Control-Allow-Methods`. Allowed values are constrained by the schema to `GET`, `HEAD`, `PUT`, `PATCH`, `POST`, `DELETE`, `OPTIONS`. |
| `allowedHeaders` | [String] | No | Reflects `Access-Control-Request-Headers` | Request headers that browsers are allowed to send. Populates `Access-Control-Allow-Headers`. |
| `exposedHeaders` | [String] | No | — | Response headers that browsers are permitted to read beyond the [CORS-safelisted set](https://developer.mozilla.org/en-US/docs/Glossary/CORS-safelisted_response_header). Populates `Access-Control-Expose-Headers`. |
| `credentials` | Boolean | No | `false` | When `true`, the `Access-Control-Allow-Credentials: true` header is sent. |
| `maxAge` | Integer | No | — | Duration in **seconds** the browser may cache a preflight response. Populates `Access-Control-Max-Age`. |
| `preflightContinue` | Boolean | No | `false` | If `true`, the preflight response is passed to the next handler instead of being sent immediately. |
| `optionsSuccessStatus` | Integer | No | `204` | HTTP status code returned for successful preflight responses. Allowed values by the schema: `200`, `204`. Use `200` for compatibility with legacy browsers. |
| `preflight` | Boolean | No | `true` | If `false`, the automatic `OPTIONS *` preflight route is not added. Useful when the upstream origin already handles CORS preflight. |
| `strictPreflight` | Boolean | No | `true` | If `true`, preflight requests missing an `Origin` or `Access-Control-Request-Method` header receive a `400 Bad Request` response. |
