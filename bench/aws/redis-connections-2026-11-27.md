# Redis connection sweep with redis-rs 1.8.3 on November 27, 2026

Speedis, the load generator, and the HTTP/1.1 mock ran on an EC2 `c7i.2xlarge` (Intel(R) Xeon(R) Platinum 8488C). Redis 8.4.3 with RedisJSON ran on a separate `c7i.xlarge` over private TCP in Paris (`eu-west-3`). Speedis used four Tokio workers and was compiled on the host with `RUSTFLAGS='-C target-cpu=native' cargo build --release --locked --bins`. [Benchmark build](https://github.com/fcenedes/speedis/commit/79624eb97b0dc74b9a1b11e8c1d4818be7b46282)

Each setting ran three five-second samples with 64 concurrent connections. HTTPS/HTTP/2 used one stream per connection. The harness rotated the connection count order between rounds and verified the physical Redis connection count. Each warm request did one `JSON.GET` and all 10,408,986 responses from 27 samples were HTTP 200. The origin received zero requests during measurement.

| Client protocol | Redis read connections | Median req/s | Change vs 1 | HTTP p95 | Redis JSON.GET time | Redis main-thread CPU |
|---|---:|---:|---:|---:|---:|---:|
| HTTP/1.1 | 1 | 78,484 | +0.0% | 1.17 ms | 2.79 µs | 33.6% |
| HTTP/1.1 | 2 | 78,983 | +0.6% | 1.13 ms | 2.86 µs | 34.7% |
| HTTP/1.1 | 4 | 86,972 | +10.8% | 1.03 ms | 2.89 µs | 39.6% |
| HTTPS / HTTP/1.1 | 1 | 77,417 | +0.0% | 1.20 ms | 2.82 µs | 32.3% |
| HTTPS / HTTP/1.1 | 2 | 76,499 | -1.2% | 1.19 ms | 2.82 µs | 33.1% |
| HTTPS / HTTP/1.1 | 4 | 85,183 | +10.0% | 1.06 ms | 2.89 µs | 38.6% |
| HTTPS / HTTP/2 | 1 | 65,041 | +0.0% | 1.44 ms | 2.85 µs | 29.9% |
| HTTPS / HTTP/2 | 2 | 71,651 | +10.2% | 1.23 ms | 2.83 µs | 30.3% |
| HTTPS / HTTP/2 | 4 | 74,070 | +13.9% | 1.21 ms | 2.80 µs | 35.8% |

Each latency percentile is the median of the three sample percentiles. Redis command time is the median of each sample’s mean server execution time from `INFO commandstats`. It excludes network and client queue time. Main-thread CPU is the median CPU seconds per sample divided by load-test wall time.

Four connections had the highest throughput and lowest p95 in all three protocols. Two connections improved HTTPS/HTTP/2 throughput by 10.2% while Redis main-thread CPU rose by 0.4 percentage points. That trade-off informed the default of two connections per cache-enabled origin. [Configuration](../../doc/Configuration.md)

Every connection count used the same build, including the changes that reuse unescaped cached bodies and move cache-hit replies. The sweep preceded the `json` feature change, which emits the same `JSON.GET` command bytes. The earlier 0.32.7 sweep used the previous cache-hit path and a different Speedis instance. Compare connection counts within each run. [Earlier 0.32.7 sweep](./redis-connections-0.32.7-2026-11-27.md)

[Raw samples and build fingerprints](./redis-connections-2026-11-27.json) · [Terraform instructions](./README.md)
