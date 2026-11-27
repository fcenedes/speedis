# Redis connection sweep with redis-rs 0.32.7 on November 27, 2026

Speedis, the load generator, and the HTTP/1.1 mock ran on an EC2 `c7i.2xlarge` (Intel(R) Xeon(R) Platinum 8488C). Redis 8.4.3 with RedisJSON ran on a separate `c7i.xlarge` over private TCP in Paris (`eu-west-3`). Speedis used four Tokio workers and was compiled on the host with `RUSTFLAGS='-C target-cpu=native' cargo build --release --locked --bins`. [Benchmark build](https://github.com/fcenedes/speedis/commit/01835a71b0cd6519c68ca8a3cfb0066af70ae292)

Each setting ran three five-second samples with 64 concurrent connections. HTTPS/HTTP/2 used one stream per connection. The harness rotated the connection count order between rounds and verified the physical Redis connection count. Each warm request did one `JSON.GET` and all 10,290,890 responses from 27 samples were HTTP 200. The origin received zero requests during measurement.

| Client protocol | Redis read connections | Median req/s | Change vs 1 | HTTP p95 | Redis JSON.GET time | Redis main-thread CPU |
|---|---:|---:|---:|---:|---:|---:|
| HTTP/1.1 | 1 | 78,664 | +0.0% | 1.17 ms | 2.80 µs | 35.2% |
| HTTP/1.1 | 2 | 83,420 | +6.0% | 1.08 ms | 2.83 µs | 39.1% |
| HTTP/1.1 | 4 | 78,312 | -0.4% | 1.15 ms | 3.15 µs | 49.6% |
| HTTPS / HTTP/1.1 | 1 | 77,021 | +0.0% | 1.20 ms | 2.79 µs | 31.9% |
| HTTPS / HTTP/1.1 | 2 | 82,729 | +7.4% | 1.09 ms | 2.83 µs | 40.1% |
| HTTPS / HTTP/1.1 | 4 | 82,718 | +7.4% | 1.09 ms | 2.92 µs | 49.8% |
| HTTPS / HTTP/2 | 1 | 64,706 | +0.0% | 1.37 ms | 2.85 µs | 28.1% |
| HTTPS / HTTP/2 | 2 | 66,003 | +2.0% | 1.36 ms | 2.85 µs | 33.5% |
| HTTPS / HTTP/2 | 4 | 67,134 | +3.8% | 1.33 ms | 3.04 µs | 43.4% |

Each latency percentile is the median of the three sample percentiles. Redis command time is the median of each sample’s mean server execution time from `INFO commandstats`. It excludes network and client queue time. Main-thread CPU is the median CPU seconds per sample divided by load-test wall time.

The sweep uses the same cache-hit implementation at every connection count. The separate cache-buffer and reply ownership changes landed after the pinned benchmark build.

[Raw samples and build fingerprints](./redis-connections-0.32.7-2026-11-27.json) · [Terraform instructions](./README.md)
