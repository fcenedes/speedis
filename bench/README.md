# Speedis Rust versus JavaScript benchmark

The harness builds the Rust release binaries, extracts the exact JavaScript baseline from Git, and runs both against the same RedisJSON container and the same HTTP origin. It starts a fresh proxy for each sample group, alternates order between rounds, and resets the disposable Redis database between implementations.

The baseline is Speedis 2.6.1 at [`e7a522a`](https://github.com/fcenedes/speedis/commit/e7a522a92516ec9a5a7edf99b3733564b3559458) on `dev`. The benchmark uses the same traffic routes, cache settings, and metrics in both versions. Each proxy runs on the host. The worker setting maps to Node cluster processes or Tokio worker threads.

## Two-host AWS run

Run Speedis and RedisJSON on separate EC2 instances and test HTTP/1.1, HTTPS with HTTP/1.1, and HTTPS with HTTP/2. The Speedis VM compiles the Rust release binaries for its own CPU. [Terraform instructions](./aws/README.md) · [AWS benchmark report and charts](./aws/results-aed8ecf-2026-11-27/README.md)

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

## Native Linux build

Run the harness on the target VM with compiler flags passed through to Cargo. The harness builds and runs the binaries under `target/release`.

```sh
RUSTFLAGS='-C target-cpu=native' python3 bench/compare.py --node "$(command -v node)"
```

## Local macOS results from November 27, 2026

Apple M4 Pro with 12 logical CPUs and 24 GiB RAM, macOS 26.7.3, Redis 8.4.3 with RedisJSON under Docker Desktop, Node 26.13.1, and Rust 1.100.0. The Rust release binary was built from [`e10646e`](https://github.com/fcenedes/speedis/commit/e10646e8a89ff309d4ff5444a13dd25a3a0f5516). Each row uses the median of three five-second samples with 64 concurrent connections. Request logging was disabled. Both implementations recorded only HTTP 200 responses across all 36 samples, totaling 6,327,477 responses.

| Workers | Workload | JS req/s | Rust req/s | Rust throughput gain | JS p95 | Rust p95 |
|---:|---|---:|---:|---:|---:|---:|
| 1 | Warm cache hit | 27,145 | 42,580 | +57% | 3.73 ms | 2.33 ms |
| 1 | Cold miss and write | 12,687 | 19,438 | +53% | 7.10 ms | 4.80 ms |
| 1 | Uncached proxy | 21,299 | 33,742 | +58% | 3.85 ms | 2.46 ms |
| 4 | Warm cache hit | 50,879 | 55,628 | +9% | 2.15 ms | 2.01 ms |
| 4 | Cold miss and write | 17,111 | 24,616 | +44% | 5.52 ms | 3.76 ms |
| 4 | Uncached proxy | 56,246 | 63,727 | +13% | 2.23 ms | 1.39 ms |

These are single-host saturation measurements using small JSON responses and a shared Redis container. The results describe this HTTP/1.1 setup and include Redis network and serialization time. [Raw samples, latency percentiles, and Redis checks](./results-2026-11-27.json)
