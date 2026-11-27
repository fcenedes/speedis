# Speedis AWS benchmark on November 27, 2026

Rust `main` (`aed8ecf`) used rustc 1.100.0 (0ef1bc386 2026-11-09) and redis-rs 1.8.3. The original JavaScript `dev` (`e7a522a`) used Node v26.13.1. The harness extracted the JavaScript revision directly with `git archive` and ran its lockfile with `npm ci`. Both Rust release binaries were built on EC2 with `RUSTFLAGS='-C target-cpu=native' cargo build --release --locked --bins`. The Rust binaries' Cargo fingerprints and SHA-256 checksums are in the raw samples. [Rust revision](https://github.com/fcenedes/speedis/commit/aed8ecf3534a294ef5cdebc215d702abf3a4bc1e) · [JavaScript revision](https://github.com/fcenedes/speedis/commit/e7a522a92516ec9a5a7edf99b3733564b3559458)

Speedis, oha, and the HTTP/1.1 mock origin shared a `c7i.2xlarge` (Intel(R) Xeon(R) Platinum 8488C) in Paris (`eu-west-3`). Redis 8.4.3 with RedisJSON ran on a separate `c7i.xlarge` in the same subnet, reached over private TCP. Client-facing HTTPS used a common ECDSA P-256 certificate with certificate verification. HTTP/2 used one active stream per connection. Whole-run CPU steal on Speedis was 0.003%.

Each number is the median of three five-second samples at 64 concurrent HTTP connections. Workers are Node cluster processes for JavaScript and Tokio worker threads for Rust. The Rust harness omitted `redis.readConnections` and verified two physical connections with Redis `CLIENT LIST` at each process startup for both worker counts. The check ran before the timed workloads and is recorded per sample. All 18,479,627 responses across 108 samples were HTTP 200, including 8,656,806 warm hits. Each warm-hit sample recorded zero origin calls and zero new Redis keys. One four-worker JavaScript startup snapshot showed three Redis sockets on cleartext HTTP/1.1, before priming. That round had the highest JavaScript warm-hit throughput of its three samples.

## Charts

![Median throughput for Rust and JavaScript by workload, protocol, and worker count](./throughput.svg)

![Median p95 latency for Rust and JavaScript by workload, protocol, and worker count](./latency.svg)

## Warm cache hits

| Client protocol | Workers | JavaScript req/s | Rust req/s | Rust gain | JavaScript p95 | Rust p95 |
|---|---:|---:|---:|---:|---:|---:|
| HTTP/1.1 | 1 | 22,713 | 56,253 | +147.7% | 3.75 ms | 1.55 ms |
| HTTP/1.1 | 4 | 59,241 | 75,995 | +28.3% | 1.67 ms | 1.26 ms |
| HTTPS / HTTP/1.1 | 1 | 20,615 | 52,765 | +156.0% | 4.13 ms | 1.57 ms |
| HTTPS / HTTP/1.1 | 4 | 51,944 | 81,346 | +56.6% | 1.78 ms | 1.07 ms |
| HTTPS / HTTP/2 | 1 | 13,350 | 41,336 | +209.6% | 6.44 ms | 2.01 ms |
| HTTPS / HTTP/2 | 4 | 32,696 | 72,828 | +122.7% | 2.86 ms | 1.21 ms |

## Rust warm-hit scaling from one to four workers

| Client protocol | Throughput change | 1 worker p95 | 4 workers p95 |
|---|---:|---:|---:|
| HTTP/1.1 | +35.1% | 1.55 ms | 1.26 ms |
| HTTPS / HTTP/1.1 | +54.2% | 1.57 ms | 1.07 ms |
| HTTPS / HTTP/2 | +76.2% | 2.01 ms | 1.21 ms |

## Cold cache misses and uncached proxying

| Client protocol | Workers | Workload | JavaScript req/s | Rust req/s | Rust gain | JavaScript p95 | Rust p95 |
|---|---:|---|---:|---:|---:|---:|---:|
| HTTP/1.1 | 1 | Cold miss + Redis write | 9,703 | 19,340 | +99.3% | 8.63 ms | 4.13 ms |
| HTTP/1.1 | 1 | Uncached proxy | 16,026 | 32,967 | +105.7% | 5.09 ms | 2.14 ms |
| HTTP/1.1 | 4 | Cold miss + Redis write | 19,427 | 33,523 | +72.6% | 5.00 ms | 2.39 ms |
| HTTP/1.1 | 4 | Uncached proxy | 41,314 | 65,799 | +59.3% | 2.37 ms | 1.29 ms |
| HTTPS / HTTP/1.1 | 1 | Cold miss + Redis write | 9,082 | 19,869 | +118.8% | 8.79 ms | 3.93 ms |
| HTTPS / HTTP/1.1 | 1 | Uncached proxy | 14,085 | 32,723 | +132.3% | 5.94 ms | 2.18 ms |
| HTTPS / HTTP/1.1 | 4 | Cold miss + Redis write | 18,052 | 33,477 | +85.4% | 5.23 ms | 2.37 ms |
| HTTPS / HTTP/1.1 | 4 | Uncached proxy | 36,619 | 65,628 | +79.2% | 2.46 ms | 1.32 ms |
| HTTPS / HTTP/2 | 1 | Cold miss + Redis write | 6,671 | 16,600 | +148.8% | 11.84 ms | 4.67 ms |
| HTTPS / HTTP/2 | 1 | Uncached proxy | 9,241 | 27,181 | +194.1% | 8.49 ms | 3.14 ms |
| HTTPS / HTTP/2 | 4 | Cold miss + Redis write | 13,979 | 30,922 | +121.2% | 6.73 ms | 2.56 ms |
| HTTPS / HTTP/2 | 4 | Uncached proxy | 23,844 | 57,891 | +142.8% | 3.91 ms | 1.54 ms |

The proxy configurations used the same explicit allowlist for the mock origin's request header. That matches the earlier AWS comparison and lets both versions use the same workload under HTTP/2. The full sample set includes upstream and Redis write counts, throughput, p50 through p99.99 where reported by oha, and binary build metadata. [Raw results](./samples.json) · [Terraform setup](../README.md)
