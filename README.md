

# Speedis (Gonzales).

**Speedis is a High-Performance Shared HTTP Cache with Geographical Distribution Capability, Backend-for-Frontend layer and User-Aware Caching**

In the implementation, the guidelines established in [RFC 9110](https://www.rfc-editor.org/rfc/rfc9110.html) on HTTP Semantics and [RFC 9111](https://www.rfc-editor.org/rfc/rfc9111.html) on HTTP Caching have been followed.
In the design of Speedis, special attention has been given to incorporating mechanisms to protect the origin servers against overloading.

Implementing a shared HTTP cache provides benefits among which the following are highlighted:
- **Reduced Latency**: A shared cache allows multiple clients or services to access the same cache, reducing the time spent fetching data from the origin server. This leads to faster response times and improved user experience.
- **Decreased Load on Origin Servers**: By caching frequently requested content, a shared cache reduces the number of requests that need to reach the origin server, lowering its load and ensuring better resource utilization.
- **Increased Efficiency**: Shared caches can serve data to multiple clients, maximizing the use of cached content and minimizing redundant data fetching from the origin server.
- **Improved Scalability**: A shared cache can easily scale as more clients or services are added, enabling consistent performance without overloading the origin infrastructure.
- **Cost Savings**: By reducing the number of origin server requests, shared caches can lower bandwidth and infrastructure costs, especially for high-traffic applications.
- **Consistency Across Multiple Clients**: Since the cache is shared, all clients access the same cached data, ensuring consistency in the responses and reducing discrepancies in what data is served.
- **Faster Content Delivery**: Shared caches, especially when distributed geographically, can serve content from locations closer to users, ensuring faster content delivery and reducing latency.

## Features.

### Runtime

Speedis is an HTTP reverse proxy and RedisJSON cache built in Rust with Axum and Tokio. It routes requests by URL prefix and supports HTTP/1.1 and HTTP/2 upstreams. The Rust implementation lives on `main`. The original JavaScript implementation lives on [`dev`](https://github.com/fcenedes/speedis/tree/dev).

### Backend-For-Frontend (BFF)
Speedis can apply various transformations to incoming requests and outgoing responses throughout their lifecycle.
These transformations are designed to adapt the data and behavior of the origin server to meet the specific needs of different clients.
The architecture follows a Backend For Frontend (BFF) pattern, allowing for client-specific optimizations.
Speedis includes a set of functions, called actions, that allow changes to be made.
To simplify management, these functions are grouped into libraries.
Custom actions are implemented in Rust and registered in the BFF action catalog.

### Shared storage backend.
In a distributed HTTP caching system, a common issue arises when new instances are added to the cache pool.
If these instances do not share the same storage for cached objects (e.g., a shared backend or replication mechanism), they start in a “cold” state with no cached data.
As a result, these new instances must fetch content from the origin server, leading to increased latency and higher load on the backend until their cache is sufficiently populated.
This cold start problem in distributed HTTP Caches can cause inconsistencies in response times and reduce the overall effectiveness of the caching layer, especially during scaling events or instance replacements.
Mitigating this issue often requires cache warming techniques, consistent hashing strategies, or a shared storage backend.

Speedis address this issue by using [Redis](https://redis.io/) as a shared storage backend, efficiently storing and retrieving cached responses.
This ensures that all instances can access the same cache data, preventing cold starts and reducing the need for multiple calls to the origin server.
Speedis leverages the [JSON capabilities](https://redis.io/docs/latest/develop/data-types/json/) available as an extension module in [Redis Stack](https://redis.io/docs/latest/operate/oss_and_stack/) and Redis Enterprise to store cache entries in JSON format.

For environments where the cache must comply with enterprise-grade standards (linear scalability, high availability, predictable performance, 24/7 support, etc.), using Redis Enterprise in any of its variants— the fully managed Redis database-as-a-service, [Redis Cloud](https://redis.io/cloud/) or the self-managed [Redis Software](https://redis.io/software/)— is highly recommended.

### Request coalescing.
[Cache stampede](https://en.wikipedia.org/wiki/Cache_stampede) or or Dogpile Problem is a problem that occurs when multiple clients request the same resource simultaneously, but the cached version is expired or unavailable.
Since the cache does not contain a valid response, all requests are forwarded to the origin server at the same time, causing a sudden surge in load.
This can lead to performance degradation, increased latency, and even server overload.
Speedis implements request coalescing, a mechanism that prevents multiple identical requests from being sent to the origin server simultaneously.
When multiple clients request the same resource while it is being fetched, request coalescing ensures that only one request is forwarded to the origin, while the other requests wait for the response to be cached.
Once the response is available, all waiting requests reuse the cached result, reducing the load on the origin server and improving performance.
Speedis can not only coalesce requests arriving at a single instance but also coalesce requests across multiple instances.
It achieves it by implementing a [locking mechanism](https://en.wikipedia.org/wiki/Cache_stampede#Locking) using a [distributed lock pattern with Redis](https://redis.io/docs/latest/develop/use/patterns/distributed-locks/), ensuring maximum protection for the origin server.

You can find more information about the effects of the Request Coalescing mechanism in the origin server in [doc/Coalescing.md](./doc/Coalescing.md).

### Handling origin unavailability with Circuit Breaker.
Speedis also implements a Circuit Breaker mechanism to handle situations where the origin of the cache becomes unavailable unavailable (e.g., due to network failures, server downtime, or high latency)
This situation can lead to several issues:
- **Increased Latency**: Requests that would normally be served from the cache must be redirected to the origin, causing higher response times.
- **Overloading the Origin**: Repeated failed attempts to fetch data from the origin can further burden an already overloaded or down server, exacerbating the problem.
- **Unreliable User Experience**: The cache’s inability to serve data can result in errors or poor performance, negatively impacting the user experience.
Speedis addresses these challenges by incorporating a circuit breaker mechanism.
This mechanism acts as a safeguard against repeated failed requests to the origin.
When the system detects a failure threshold (e.g., multiple failed requests within a short period), the circuit breaker opens and prevents further requests to the origin, thereby avoiding overloading the server.
Instead, it can return a default response or serve stale cached data, ensuring a more stable and reliable user experience even when the origin is unavailable.

You can find more information about the effects of the Circuit Breaker mechanism in the origin server in [doc/CircuitBreaker.md](./doc/CircuitBreaker.md).

### Handling Redis unavailability with Circuit Breaker.
Speedis also implements a Circuit Breaker mechanism to handle situations where the Redis database used to store cache entries becomes unavailable.
When enabled, it prevents the application from forwarding requests to the origin server if Redis is down.
This is particularly useful in scenarios where the origin server cannot handle the full traffic load on its own and relies on Redis to absorb most of the read pressure.
If Redis is unavailable and this setting is enabled, Speedis will return an error response (e.g., HTTP 503) instead of attempting to contact the origin.
This helps protect backend systems from overload and potential cascading failures.

### Concurrency

A single Speedis process runs a multi-threaded Tokio runtime. `maxNumberOfWorkers` caps its worker threads at the CPUs available to the process. Local request coalescing spans those threads. Redis-backed coalescing coordinates multiple Speedis processes.

###  Geographically Distributed Cache.
When the clients of a cache are geographically distributed, geographically distributing the cache itself provides additional benefits compared to a local cache, among which the following are highlighted:
- **Reduced Latency**: By placing cache instances closer to end users, geographically distributed caches can significantly reduce response times, improving the overall performance and user experience.
- **Improved Availability**: A distributed cache ensures high availability by replicating cached data across multiple locations. If one region or data center experiences issues, other regions can continue to serve requests, minimizing downtime.
- **Load Balancing**: Distributing the cache across multiple geographical locations helps balance the load, preventing any single server or data center from becoming a bottleneck and improving scalability.
- **Disaster Recovery**: In the event of a regional failure (e.g., network outage, power failure), the cache can continue to operate from other regions, ensuring service continuity and reducing the risk of downtime.
- **Scalability**: A geographically distributed cache can easily scale to meet growing demands by adding more cache nodes in various locations, providing a seamless way to expand without a major overhaul.
As previously mentioned, Speedis uses Redis to store cache entries.

The Enterprise versions of Redis implement [Active-Active geo-distributed databases](https://redis.io/docs/latest/operate/rs/databases/active-active/).
With Active-Active databases, applications can read and write to the same data set from different geographical locations seamlessly and with latency less than one millisecond (ms), without changing the way the application connects to the database.
The features of these databases make it easier to geographically distribute Speedis instances, so that each instance can connect by default to the nearest replica of the database.
This way, all the benefits outlined earlier in this section and in the ‘Shared Storage Backend’ section are achieved.
Additionally, in case of issues between Speedis instances and Redis, the instances can temporarily connect to any of the other replicas of the database, maintaining service continuity.

## Reverse proxy.
Incorporating a [reverse proxy](https://en.wikipedia.org/wiki/Reverse_proxy) is a [recommended practice](https://fastify.dev/docs/latest/Guides/Recommendations/#use-a-reverse-proxy).
In the specific case of Speedis, the main reasons for using it are to facilitate serving multiple domains and to handle TLS termination.
We propose using HAProxy as the reverse proxy and have included a configuration file example in ./3rparties/haproxy/haproxy.cfg.
In the HAProxy configuration file, the different domains being served are defined.
Depending on the domain through which a request is received, the request path sent to the origin is modified by adding the prefix of the configured origin that will handle it.
Additionally, this folder contains a script to generate a self-signed certificate for the domain used in the configuration.
In the included example, the following workflow is defined

https://mocks.localhost/v1/items?x=1&y=2 -> http://speedis:3001/mocks/v1/items?x=1&y=2 -> http://mocks:3030/v1/items?x=1&y=2

Note: Proper DNS resolution is required for mocks.localhost, speedis, and mocks to function correctly.

### User-Aware (private) Caching
Speedis can be used as a backend for web or mobile applications that require user-specific caching.
In modern applications, different users may receive different responses for the same resource based on their identity, permissions, or preferences.
Speedis supports private caching by extracting user identifiers from incoming requests, without handling authentication flows itself.
It assumes that authentication and authorization are managed upstream by a trusted component (e.g., an API gateway, OAuth2 provider, or reverse proxy), which authenticates users and includes the relevant tokens in the request headers.
Speedis can extract user identifiers from the following [HTTP authentication](https://www.rfc-editor.org/rfc/rfc7235.html) [schemes](https://www.iana.org/assignments/http-authschemes/http-authschemes.xhtml): [Basic](https://www.rfc-editor.org/rfc/rfc7617.html) and [Bearer](https://www.rfc-editor.org/rfc/rfc6750.html).


### Observability.
The application exposes operational metrics using Prometheus, a powerful open-source monitoring and alerting toolkit. These metrics provide valuable insights into the performance, health, and resource usage of the application, enabling proactive monitoring and troubleshooting. Prometheus can scrape these metrics at regular intervals, allowing for the collection, storage, and visualization of key performance data in real time.

## Speedis configuration.
You can find more information about Speedis configuration in [doc/Configuration.md](./doc/Configuration.md).

## Getting started

Build the service and mock origin with Rust 1.89 or newer, OpenSSL development headers, and `pkg-config`.

```sh
cargo build --release --locked --bins
cargo test --locked
```

Run [the Docker Compose demo](./doc/Docker.md) with RedisJSON, a TLS-enabled mock origin, HAProxy, and Prometheus. For an existing RedisJSON instance and upstreams, edit the JSON configuration and run `cargo run --release --locked`. The default traffic and metrics ports are 3001 and 3003.

[Configuration compatibility](./doc/Configuration.md)

## Benchmarks

The two-host AWS comparison measures Rust and the original JavaScript implementation with one and four workers over HTTP/1.1, HTTPS/HTTP/1.1, and HTTPS/HTTP/2. [Full report and charts](./bench/aws/results-aed8ecf-2026-11-27/README.md) · [Raw samples](./bench/aws/results-aed8ecf-2026-11-27/samples.json) · [Rerun the benchmark](./bench/README.md)

## Known Limitations and RFC 9111 Compliance

Speedis aims to comply with [RFC 9111 (HTTP Caching)](https://www.rfc-editor.org/rfc/rfc9111.html) specifications. However, the following limitation exists in the current implementation:

### Vary Header Not Supported

Responses containing the `Vary` header are **not cached**. This means that content negotiation based on request headers (such as `Accept-Encoding`, `Accept-Language`, or `User-Agent`) is not supported by the cache. If the origin server sends a response with a `Vary` header, Speedis will forward the response to the client but will not store it in the cache. Subsequent requests for the same resource will always be forwarded to the origin server.

## Contributing.
Contributions are welcome! Feel free to submit issues or pull requests.

## License.
This project is licensed under the **Server Side Public License (SSPL) v1.0**.

The SSPL ensures that if you use this software to provide a service to others, you must make publicly available not only any modifications to the software but also the complete source code of all supporting components required to run the service. This guarantees that the community benefits from all improvements and that the project remains truly open.

For more details, please refer to the [SSPL license text](https://www.mongodb.com/licensing/server-side-public-license).
