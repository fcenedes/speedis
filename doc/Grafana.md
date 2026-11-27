# Grafana dashboard
The project incorporates a very simple Grafana dashboard to monitor KPIs regarding the cache behavior.
Below are the steps to use it.

1. **Access Grafana at http://localhost:3000 (User: admin, Password: grafana).**

<img src="./img/login.png"/>

2. **Select the Dashboards option.**

<img src="./img/dashboards.png"/>

3. **Click on Import a new Dashboard.**

<img src="./img/import.png"/>

4. **Upload the contents of the ./3rparties/grafana/Speedis-dashboard.json file.**

<img src="./img/upload.png"/>

5. **Confirm the import.**

<img src="./img/confirm.png"/>

6. **Once imported, the dashboard will be available for use.**

<img src="./img/dashboard.png"/>

There are several Grafana dashboards available to monitor the HAProxy component.
By following the steps above, you can easily import one of them.
As an example: [HAProxy 2 Full](https://grafana.com/grafana/dashboards/12693-haproxy-2-full/).

## Available metrics

Speedis exposes Prometheus metrics on a dedicated HTTP server (default port `3003`, path `/metrics`). The Tokio worker threads share one Prometheus registry. Linux builds also export process metrics.

| Metric | Type | Labels | Description |
|--------|------|--------|-------------|
| `speedis_tcp_connections` | Gauge | `worker_id` | Active TCP connections per cluster worker. Collected on every scrape via `server.getConnections()`. |
| `speedis_http_requests_total` | Counter | `origin`, `target`, `method` | Total HTTP requests received by Speedis. `target` is one of `cache` (request matched a cacheable URL), `proxy` (forwarded straight to the origin) or `purge` (DELETE on the purge prefix). |
| `speedis_http_responses_total` | Counter | `origin`, `target`, `statusCode`, `cacheStatus` | Total HTTP responses emitted by Speedis. `cacheStatus` carries the prefix extracted from the `x-speedis-cache-status` header (see [CacheStatus.md](./CacheStatus.md) for the full list of values); for `target=proxy` and `target=purge` it is `Unknown`. |
| `speedis_http_responses_duration` | Histogram | `origin`, `target`, `statusCode`, `cacheStatus` | Distribution of `reply.elapsedTime` (milliseconds, from request received to response sent). Same label semantics as `speedis_http_responses_total`. |

Per-origin metrics can be disabled with `"metrics": false` in the origin configuration (see [Configuration.md](./Configuration.md#origin-configuration)). The metrics server itself is controlled by the top-level `metricServerPort` and `metricServerLogLevel` fields.

The bundled Grafana dashboard (`./3rparties/grafana/Speedis-dashboard.json`) uses these four metrics together with the `cacheStatus` label (see [CacheStatus.md](./CacheStatus.md)) to break down hit ratio, latency percentiles and origin pressure.

