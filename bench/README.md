# Speedis Rust versus JavaScript benchmark

The harness builds the Rust release binaries, extracts the exact JavaScript baseline from Git, and runs both against the same RedisJSON container and the same HTTP origin. It starts a fresh proxy for each sample group, alternates order between rounds, and resets the disposable Redis database between implementations.

The baseline is Speedis 2.6.1 at [`e7a522a`](https://github.com/fcenedes/speedis/commit/e7a522a92516ec9a5a7edf99b3733564b3559458) on `dev`. The benchmark uses the same traffic routes, cache settings, and metrics in both versions. Each proxy runs on the host. The worker setting maps to Node cluster processes or Tokio worker threads.

## Run locally

Install Rust, OpenSSL development headers, Python 3, Docker, Node 26 with npm, and [oha](https://github.com/hatoo/oha). Run from the clone.

```sh
python3 bench/compare.py --node /path/to/node26/bin/node
```

The defaults are one and four workers, 64 HTTP/1.1 keep-alive connections, and three five-second samples per implementation and workload. Use `--workers`, `--connections`, `--rounds`, and `--seconds` to change the run. The script prints median throughput and latency percentiles and writes the full samples to `bench/results.json`.

| Workload | What the harness verifies |
|---|---|
| Warm cache hit | A prefilled key returns the expected body and `CACHE_HIT`. During load, the origin receives zero requests and Redis gains zero keys. |
| Cold cache miss and write | Each request uses a new ID. Every HTTP response corresponds to one origin request and one new Redis key. |
| Uncached proxy | A route outside the cache rules returns `CACHE_NOT_ENABLED`. The origin receives every request and Redis gains zero keys. |
