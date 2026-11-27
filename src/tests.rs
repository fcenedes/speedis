use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::Request,
    http::{HeaderMap, Method, StatusCode, Version, header},
    response::Response,
    routing::get,
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use josekit::{jwe, jwk::Jwk, jws};
use serde_json::{Value, json};
use tokio::{net::TcpListener, task::JoinHandle};
use tower::ServiceExt;

use crate::{
    auth::Auth,
    bff::Bff,
    config::{self, Phase},
    metrics::Metrics,
    origin::CACHE_STATUS,
};

struct OriginServer {
    port: u16,
    task: JoinHandle<()>,
}

impl Drop for OriginServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn origin(app: Router) -> OriginServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    OriginServer {
        port: listener.local_addr().unwrap().port(),
        task: tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        }),
    }
}

async fn make_proxy(value: Value, limit: Option<usize>) -> Router {
    let mut options = config::ListenerOptions {
        body_limit: limit,
        ..Default::default()
    };
    crate::server::app(
        vec![config::parse_origin(value).unwrap()],
        &mut options,
        &Arc::new(Metrics::new().unwrap()),
    )
    .await
    .unwrap()
}

async fn send(
    app: &Router,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: Bytes,
) -> Response {
    let mut builder = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    app.clone()
        .oneshot(builder.body(Body::from(body)).unwrap())
        .await
        .unwrap()
}

fn tag(response: &Response) -> &str {
    response.headers()[CACHE_STATUS]
        .to_str()
        .unwrap()
        .split_once(" from ")
        .unwrap()
        .0
}

#[test]
fn bundled_origins_validate_and_compile_bff() {
    for source in [
        include_str!("../conf/origins/cache.json"),
        include_str!("../conf/origins/bank-demo.json"),
    ] {
        let config = config::parse_origin(serde_json::from_str(source).unwrap()).unwrap();
        Bff::new(config.bff).unwrap();
    }
}

#[test]
fn redis_json_get_root_preserves_wire_format() {
    let no_path: &[&str; 0] = &[];
    let command = redis::Cmd::json_get("entry", no_path).unwrap();
    assert_eq!(
        command.get_packed_command(),
        redis::cmd("JSON.GET").arg("entry").get_packed_command()
    );
}

#[tokio::test]
async fn forwards_binary_bodies_over_http1_and_http2_with_cors_and_upstream_headers() {
    let upstream = origin(Router::new().fallback(|request: Request| async move {
        let (parts, body) = request.into_parts();
        assert_eq!(parts.uri.path_and_query().unwrap().as_str(), "/value?n=1");
        assert_eq!(parts.headers["x-allowed"], "value");
        assert!(!parts.headers.contains_key("x-hop"));
        let version = if parts.version == Version::HTTP_2 {
            "2"
        } else {
            "1.1"
        };
        let body = to_bytes(body, 1024).await.unwrap();
        ([("x-upstream-version", version)], body)
    }))
    .await;

    for h2 in [false, true] {
        let options = if h2 {
            json!({"http2Options": {"authority": format!("http://127.0.0.1:{}", upstream.port)}})
        } else {
            json!({"http1xOptions": {"host": "127.0.0.1", "port": upstream.port}})
        };
        let proxy = make_proxy(json!({
            "id": "proxy", "prefix": "/api", "origin": options,
            "cors": {"origin": ["https://test.example"], "credentials": true, "maxAge": 400},
            "bff": {"transformations": [{"urlPattern": "^/value", "actions": [
                {"phase":"ClientResponse","uses":"headers:setHeaders","with":{"X-Bff":"applied"}}
            ]}]}
        }), Some(8)).await;
        let data = Bytes::from_static(&[0xff, 0, 1, 0x80]);
        let reply = send(
            &proxy,
            Method::POST,
            "/api/value?n=1",
            &[
                ("origin", "https://test.example"),
                ("x-allowed", "value"),
                ("connection", "x-hop"),
                ("x-hop", "ignored"),
            ],
            data.clone(),
        )
        .await;
        assert_eq!(reply.status(), StatusCode::OK);
        assert_eq!(
            reply.headers()["access-control-allow-origin"],
            "https://test.example"
        );
        assert_eq!(reply.headers()["x-bff"], "applied");
        assert_eq!(
            reply.headers()["x-upstream-version"],
            if h2 { "2" } else { "1.1" }
        );
        assert_eq!(tag(&reply), "CACHE_NOT_ENABLED");
        assert_eq!(to_bytes(reply.into_body(), 1024).await.unwrap(), data);

        let preflight = send(
            &proxy,
            Method::OPTIONS,
            "/api/value",
            &[
                ("origin", "https://test.example"),
                ("access-control-request-method", "POST"),
                ("access-control-request-headers", "X-Allowed"),
            ],
            Bytes::new(),
        )
        .await;
        assert_eq!(preflight.status(), StatusCode::NO_CONTENT);
        assert_eq!(preflight.headers()["access-control-max-age"], "400");
        assert_eq!(
            preflight.headers()["access-control-allow-headers"],
            "X-Allowed"
        );

        let too_large = send(
            &proxy,
            Method::POST,
            "/api/value",
            &[],
            Bytes::from_static(b"123456789"),
        )
        .await;
        assert_eq!(too_large.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let no_route = send(&proxy, Method::GET, "/api-elsewhere", &[], Bytes::new()).await;
        assert_eq!(no_route.status(), StatusCode::NOT_FOUND);
    }
}

#[test]
fn transforms_json_and_generates_sax_and_xpath_cache_keys() {
    let spec = json!({
        "id": "test", "prefix": "/test", "origin": {"http1xOptions": {}},
        "bff": {"transformations": [
            {"urlPattern": "^/json", "actions": [
                {"phase":"OriginResponse", "uses":"headers:setCacheControlByStatusCode", "with":{"statusCodeRules":{"404":"public, max-age=60","4xx":"no-store"}}},
                {"phase":"OriginResponse", "uses":"json:deleteJsonPaths", "with":{"jsonpaths":["$.rows[*].internal"]}},
                {"phase":"OriginResponse", "uses":"json:keepJsonPaths", "with":{"jsonpaths":["$.rows[*].id"]}}
            ]},
            {"urlPattern":"^/sax", "actions":[
                {"phase":"CacheKeyGeneration", "uses":"xmlsax:xmlBodyFingerprint", "with":{"elements":["a:value"],"algorithm":""}}
            ]},
            {"urlPattern":"^/xpath", "actions":[
                {"phase":"CacheKeyGeneration", "uses":"xmlxpath:xpathBodyFingerprint","with":{"xpaths":["//ns:value/@ref","string(//ns:value)"],"namespaces":{"ns":"urn:test"},"algorithm":""}}
            ]}
        ]}
    });
    let actions = Bff::new(config::parse_origin(spec).unwrap().bff).unwrap();
    let mut headers = HeaderMap::new();
    let mut body =
        Bytes::from_static(br#"{"rows":[{"id":12,"internal":"ignored","name":"name"}]}"#);
    actions
        .apply(
            Phase::OriginResponse,
            "/json",
            Some(StatusCode::NOT_FOUND),
            &mut headers,
            &mut body,
        )
        .unwrap();
    assert_eq!(headers[header::CACHE_CONTROL], "public, max-age=60");
    assert_eq!(body.as_ref(), br#"{"rows":{"0":{"id":12}}}"#);
    let mut protected = Bytes::from_static(br#"{"rows":[]}"#);
    headers.insert(
        header::CACHE_CONTROL,
        "private, No-Transform".parse().unwrap(),
    );
    actions
        .apply(
            Phase::OriginResponse,
            "/json",
            Some(StatusCode::NOT_FOUND),
            &mut headers,
            &mut protected,
        )
        .unwrap();
    assert_eq!(protected.as_ref(), br#"{"rows":[]}"#);

    let mut xml = Bytes::from_static(
        br#"<root xmlns:a="urn:test"><a:value ref="id">x&amp;<![CDATA[y]]></a:value></root>"#,
    );
    let fingerprint = |path, body: &mut Bytes| {
        actions
            .apply(
                Phase::CacheKeyGeneration,
                path,
                None,
                &mut HeaderMap::new(),
                body,
            )
            .unwrap()
            .unwrap()
    };
    assert_eq!(fingerprint("/sax", &mut xml), "x&y");
    assert_eq!(fingerprint("/xpath", &mut xml), "idx&y");
}

#[tokio::test]
async fn validates_jwks_signed_and_symmetrically_encrypted_identity() {
    let mut key = Jwk::generate_rsa_key(2048).unwrap();
    key.set_key_id("demo");
    let mut public: Value =
        serde_json::from_str(&key.to_public_key().unwrap().to_string()).unwrap();
    public["kid"] = json!("demo");
    let jwks = origin(Router::new().route(
        "/keys",
        get(move || {
            let public = public.clone();
            async move { Json(json!({"keys":[public]})) }
        }),
    ))
    .await;
    let mut header = jws::JwsHeader::new();
    header.set_key_id("demo");
    let signer = jws::RS256.signer_from_jwk(&key).unwrap();
    let token =
        jws::serialize_compact(br#"{"sub":"alice","exp":4102444800}"#, &header, &signer).unwrap();
    let secret = [42; 32];
    let mut header = jwe::JweHeader::new();
    header.set_content_encryption("A256GCM");
    let encrypter = jwe::Dir.encrypter_from_bytes(secret).unwrap();
    let encrypted = jwe::serialize_compact(token.as_bytes(), &header, &encrypter).unwrap();

    let auth = Auth::new(config::Authentication {
        enabled: true,
        scheme: "Bearer".to_owned(),
        realm: None,
        id_transformation: None,
        bearer: Some(config::Bearer {
            claim: "sub".to_owned(),
            decryption_key: Some(URL_SAFE_NO_PAD.encode(secret)),
            allow_unsigned: false,
            verify_jwt_signature: true,
            jwks_uri: Some(format!("http://127.0.0.1:{}/keys", jwks.port)),
        }),
    })
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {encrypted}").parse().unwrap(),
    );
    assert_eq!(auth.user(&headers).await.unwrap(), "alice");

    let expired = jws::serialize_compact(
        br#"{"sub":"alice","exp":10}"#,
        &jws::JwsHeader::new(),
        &signer,
    )
    .unwrap();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {expired}").parse().unwrap(),
    );
    assert!(auth.user(&headers).await.is_err());
}

#[tokio::test]
#[ignore = "requires SPEEDIS_TEST_REDIS pointing to a RedisJSON instance"]
async fn cache_redisjson_parity_revalidation_purge_private_and_coalescing() {
    let redis_url = std::env::var("SPEEDIS_TEST_REDIS").expect("set SPEEDIS_TEST_REDIS");
    let namespace = format!("speedis-test-{:016x}", rand::random::<u64>());
    let calls = Arc::new(AtomicUsize::new(0));
    let upstream = origin(Router::new().fallback({
        let calls = calls.clone();
        move |request: Request| {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::Relaxed);
                if request.uri().path().starts_with("/slow") {
                    tokio::time::sleep(Duration::from_millis(175)).await;
                }
                let user = request.headers().get(header::AUTHORIZATION).cloned();
                let status = if request.headers().contains_key(header::IF_NONE_MATCH) {
                    StatusCode::NOT_MODIFIED
                } else {
                    StatusCode::OK
                };
                let body = if status == StatusCode::NOT_MODIFIED {
                    Bytes::new()
                } else {
                    user.map_or_else(
                        || Bytes::from_static(b"cached payload"),
                        |user| Bytes::copy_from_slice(user.as_bytes()),
                    )
                };
                (
                    status,
                    [
                        (header::CACHE_CONTROL, "public, max-age=120"),
                        (header::ETAG, "\"payload\""),
                    ],
                    body,
                )
            }
        }
    }))
    .await;
    let mut cfg = json!({
        "id": namespace, "prefix": "/p",
        "origin": {
            "http1xOptions": {"host": "127.0.0.1", "port": upstream.port},
            "authentication": {"scheme": "Basic", "idTransformation": {"prefix": "u-"}}
        },
        "redis": {"redisOptions": {"url": redis_url}, "redisTimeout": 1500},
        "cache": {
            "purgeToken": "test-token", "distributedRequestsCoalescing": true,
            "distributedRequestsCoalescingOptions": {"lockTTL": 1000, "retryCount": 15, "retryDelay": 25, "retryJitter": 10},
            "defaultCacheSettings": {"ttl": 90, "sortQueryParams": true, "ignoredQueryParams": ["ignore"]},
            "cacheables": [
                {"urlPattern": "/private", "cacheSettings": {"private": true}},
                {"urlPattern": "/.*"}
            ]
        }
    });
    let config = config::parse_origin(cfg.clone()).unwrap();
    assert_eq!(config.redis.unwrap().read_connections.get(), 2);
    cfg["redis"]["readConnections"] = json!(1);
    let first = make_proxy(cfg.clone(), None).await;
    cfg["redis"]["readConnections"] = json!(4);
    let second = make_proxy(cfg, None).await;

    let client = redis::Client::open(redis_url).unwrap();
    let mut connection = client.get_multiplexed_async_connection().await.unwrap();
    let key = format!("{namespace}:GET:legacy");
    let legacy = json!({
        "statusCode": 200, "headers": {"cache-control": "public, max-age=120",
            "date": crate::origin::date_now().to_str().unwrap(), "etag": "\"legacy\"",
            "set-cookie": ["one=1", "two=2"]},
        "body": "from JavaScript", "requestTime": crate::origin::unix_now(),
        "responseTime": crate::origin::unix_now(), "ttl": 90
    });
    let _: String = redis::cmd("JSON.SET")
        .arg(&key)
        .arg("$")
        .arg(legacy.to_string())
        .query_async(&mut connection)
        .await
        .unwrap();
    let _: bool = redis::cmd("EXPIRE")
        .arg(&key)
        .arg(90)
        .query_async(&mut connection)
        .await
        .unwrap();
    let entry = send(&first, Method::GET, "/p/legacy", &[], Bytes::new()).await;
    assert_eq!(tag(&entry), "CACHE_HIT");
    assert_eq!(entry.headers().get_all("set-cookie").iter().count(), 2);
    assert_eq!(
        to_bytes(entry.into_body(), 1024).await.unwrap(),
        "from JavaScript"
    );
    assert_eq!(calls.load(Ordering::Relaxed), 0);

    let miss = send(
        &first,
        Method::GET,
        "/p/item?z=2&ignore=1&a=3",
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(tag(&miss), "CACHE_MISS");
    let cached = send(&second, Method::GET, "/p/item?a=3&z=2", &[], Bytes::new()).await;
    assert_eq!(tag(&cached), "CACHE_HIT");
    let revalidation = send(
        &second,
        Method::GET,
        "/p/item?a=3&z=2",
        &[("cache-control", "no-cache")],
        Bytes::new(),
    )
    .await;
    assert_eq!(tag(&revalidation), "CACHE_HIT_REVALIDATED_304");
    assert_eq!(
        to_bytes(revalidation.into_body(), 1024).await.unwrap(),
        "cached payload"
    );
    let conditional = send(
        &first,
        Method::GET,
        "/p/item?a=3&z=2",
        &[("if-none-match", "W/\"payload\"")],
        Bytes::new(),
    )
    .await;
    assert_eq!(conditional.status(), StatusCode::NOT_MODIFIED);
    let only_cached = send(
        &first,
        Method::GET,
        "/p/absent",
        &[("cache-control", "only-if-cached")],
        Bytes::new(),
    )
    .await;
    assert_eq!(only_cached.status(), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(calls.load(Ordering::Relaxed), 2);

    let alice = format!("Basic {}", STANDARD.encode("alice:password"));
    let bob = format!("Basic {}", STANDARD.encode("bob:password"));
    for user in [&alice, &bob] {
        let miss = send(
            &first,
            Method::GET,
            "/p/private",
            &[("authorization", user)],
            Bytes::new(),
        )
        .await;
        assert_eq!(tag(&miss), "CACHE_MISS");
        assert_eq!(
            to_bytes(miss.into_body(), 1024).await.unwrap(),
            user.as_str()
        );
    }
    let denied = send(
        &first,
        Method::DELETE,
        "/p/purge/private",
        &[],
        Bytes::new(),
    )
    .await;
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    let removed = send(
        &first,
        Method::DELETE,
        "/p/purge/private",
        &[
            ("x-speedis-purge-token", "test-token"),
            ("x-speedis-purge-userid", "alice"),
        ],
        Bytes::new(),
    )
    .await;
    assert_eq!(removed.status(), StatusCode::NO_CONTENT);
    let survives = send(
        &second,
        Method::GET,
        "/p/private",
        &[("authorization", &bob)],
        Bytes::new(),
    )
    .await;
    assert_eq!(tag(&survives), "CACHE_HIT");
    assert_eq!(
        to_bytes(survives.into_body(), 1024).await.unwrap(),
        bob.as_str()
    );

    let before = calls.load(Ordering::Relaxed);
    let (a, b, c) = tokio::join!(
        send(&first, Method::GET, "/p/slow", &[], Bytes::new()),
        send(&first, Method::GET, "/p/slow", &[], Bytes::new()),
        send(&second, Method::GET, "/p/slow", &[], Bytes::new()),
    );
    for reply in [a, b, c] {
        assert_eq!(reply.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(reply.into_body(), 1024).await.unwrap(),
            "cached payload"
        );
    }
    assert_eq!(calls.load(Ordering::Relaxed), before + 1);

    let purged = send(
        &first,
        Method::DELETE,
        "/p/purge/*",
        &[("x-speedis-purge-token", "test-token")],
        Bytes::new(),
    )
    .await;
    assert_eq!(purged.status(), StatusCode::NO_CONTENT);
}
