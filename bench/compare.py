#!/usr/bin/env python3
"""Benchmark the release binary against the pinned JavaScript branch snapshot."""

import argparse
import contextlib
import json
import os
import platform
from pathlib import Path
import re
import secrets
import shutil
import signal
import socket
import statistics
import subprocess
import tempfile
import time
import urllib.request
from urllib.parse import urlsplit


BASELINE = "e7a522a92516ec9a5a7edf99b3733564b3559458"
ROOT = Path(__file__).resolve().parent.parent
REDIS_IMAGE = "redis:8.4.3-alpine"
CACHE_HEADER = "public, max-age=300"
CANDIDATES = ("javascript", "rust")
PROTOCOLS = ("http1", "https1", "https2")


def run(args, **kwargs):
    return subprocess.run(args, check=True, **kwargs)


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def ready(check, process=None):
    last = None
    for _ in range(120):
        try:
            return check()
        except (OSError, subprocess.CalledProcessError, ValueError) as error:
            last = error
            if process is not None and process.poll() is not None:
                raise RuntimeError(f"Server exited with status {process.returncode}") from None
            time.sleep(0.1)
    raise RuntimeError(f"Service did not become ready: {last}")


@contextlib.contextmanager
def app(cmd, working_dir, log, **extra_env):
    env = {**os.environ, **extra_env}
    for setting in ("USE_REDIS_CONFIG", "NODE_TLS_REJECT_UNAUTHORIZED"):
        env.pop(setting, None)
    with log.open("w") as writer:
        proc = subprocess.Popen(cmd, cwd=working_dir, env=env, stdout=writer,
                                stderr=subprocess.STDOUT, start_new_session=True)
        try:
            yield proc
        except Exception:
            writer.flush()
            print(log.read_text()[-6000:])
            raise
        finally:
            with contextlib.suppress(ProcessLookupError):
                os.killpg(proc.pid, signal.SIGTERM)
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                os.killpg(proc.pid, signal.SIGKILL)
                proc.wait()


class RedisFixture:
    def __init__(self, url, cli, container=None):
        self.url = url
        self.cli = cli
        self.container = container
        self.namespace = f"speedis-bench-{secrets.token_hex(8)}"

    def count(self):
        return int(output(*self.cli, "DBSIZE"))

    def clear(self):
        if self.container:
            output(*self.cli, "FLUSHDB")
            return
        keys = output(*self.cli, "--scan", "--pattern", f"{self.namespace}:*").splitlines()
        if not keys:
            return
        commands = []
        for start in range(0, len(keys), 500):
            args = [b"UNLINK", *(key.encode() for key in keys[start:start + 500])]
            commands.append(f"*{len(args)}\r\n".encode() + b"".join(
                f"${len(arg)}\r\n".encode() + arg + b"\r\n" for arg in args))
        response = run([*self.cli, "--pipe"], input=b"".join(commands), capture_output=True)
        if b"errors: 0," not in response.stdout:
            raise RuntimeError("Failed to clear benchmark keys from Redis")


@contextlib.contextmanager
def redis(redis_url, redis_cli):
    if redis_url:
        fixture = RedisFixture(redis_url, [redis_cli, "-u", redis_url, "--raw"])
        try:
            yield fixture
        finally:
            fixture.clear()
        return

    container = output("docker", "run", "--rm", "-d", "-p", "127.0.0.1::6379", REDIS_IMAGE,
                       "redis-server", "--save", "", "--appendonly", "no")
    try:
        published = output("docker", "port", container, "6379/tcp").splitlines()[0]
        cache_port = int(published.rsplit(":", 1)[1])
        yield RedisFixture(f"redis://127.0.0.1:{cache_port}",
                           ["docker", "exec", container, "redis-cli", "--raw"], container)
    finally:
        subprocess.run(["docker", "stop", "-t", "1", container], stdout=subprocess.DEVNULL,
                       check=False)


def verify_redis(fixture):
    if output(*fixture.cli, "PING") != "PONG":
        raise ValueError("Redis is starting")
    key = f"{fixture.namespace}:probe"
    if output(*fixture.cli, "JSON.SET", key, "$", "{}") != "OK":
        raise RuntimeError("RedisJSON is unavailable at the benchmark endpoint")
    output(*fixture.cli, "UNLINK", key)


def request(url, protocol, tls):
    if protocol != "http1":
        version = "--http2" if protocol == "https2" else "--http1.1"
        try:
            response = output("curl", "--silent", "--show-error", "--fail-with-body", "--max-time", "2",
                              version, "--cacert", tls["ca"], "--dump-header", "-",
                              "-H", f"X-Mocks-Cache-Control: {CACHE_HEADER}", url)
        except subprocess.CalledProcessError as error:
            if error.returncode == 22:
                raise ValueError(f"HTTP readiness probe failed: {error.stdout[-1200:]}") from error
            raise
        headers, body = response.split("\n\n", 1)
        expected = "HTTP/2 " if protocol == "https2" else "HTTP/1.1 "
        if not headers.startswith(expected):
            raise RuntimeError(f"Expected {expected.strip()} for {protocol}")
        tag = re.search(r"^x-speedis-cache-status: ([^ ]+) from ", headers, re.I | re.M)
        return (tag[1] if tag else ""), body
    req = urllib.request.Request(url, headers={"X-Mocks-Cache-Control": CACHE_HEADER})
    with urllib.request.urlopen(req, timeout=1) as response:
        return response.headers.get("x-speedis-cache-status", "").split(" from ")[0], response.read()


def upstream_requests(origin):
    with urllib.request.urlopen(f"http://127.0.0.1:{origin}/metrics", timeout=1) as response:
        match = re.search(r"^http_requests_total (\d+)$", response.read().decode(), re.MULTILINE)
    if not match:
        raise ValueError("Missing mock origin request counter")
    return int(match[1])


def certificates(scratch):
    ca = scratch / "ca.pem"
    ca_key = scratch / "ca.key"
    key = scratch / "server.key"
    csr = scratch / "server.csr"
    cert = scratch / "server.pem"
    extensions = scratch / "server.ext"
    extensions.write_text("subjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n")
    common = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes"]
    run(["openssl", "req", "-x509", "-days", "1", *common,
         "-subj", "/CN=Speedis Benchmark CA", "-keyout", ca_key, "-out", ca],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    run(["openssl", "req", "-new", *common, "-subj", "/CN=127.0.0.1",
         "-keyout", key, "-out", csr], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    run(["openssl", "x509", "-req", "-days", "1", "-in", csr, "-CA", ca,
         "-CAkey", ca_key, "-set_serial", "1", "-extfile", extensions, "-out", cert],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return {"ca": ca, "cert": cert.read_text(), "key": key.read_text()}


def config(working_dir, proxy, metrics, workers, origin, cache, protocol, tls, read_connections=None):
    conf = working_dir / "conf"
    origins = conf / "bench"
    origins.mkdir(parents=True, exist_ok=True)
    listener = {"logger": False, "disableRequestLogging": True}
    if protocol != "http1":
        listener["http2"] = protocol == "https2"
        listener["https"] = {"cert": tls["cert"], "key": tls["key"]}
    (conf / "speedis.json").write_text(json.dumps({
        "port": proxy, "metricServerPort": metrics, "maxNumberOfWorkers": workers,
        "metricServerLogLevel": "warn", "fastify": listener,
        "localOriginsConfigs": str(origins),
    }))
    redis_config = {"redisOptions": {"url": cache.url}, "redisTimeout": 2500}
    if read_connections is not None:
        redis_config["readConnections"] = read_connections
    (origins / "benchmark.json").write_text(json.dumps({
        "id": cache.namespace,
        "prefix": "/bench",
        "exposeErrors": True,
        "origin": {
            "http1xOptions": {"host": "127.0.0.1", "port": origin},
            "headersToForward": ["x-mocks-cache-control"],
            "originTimeout": 3000,
        },
        "cache": {
            "defaultCacheSettings": {"methods": ["GET"], "ttl": 300},
            "cacheables": [{"urlPattern": "/mocks/public/items/(warm|miss)-"}],
        },
        "redis": redis_config,
    }))


def redis_stats(cache):
    info = output(*cache.cli, "INFO", "commandstats", "cpu")
    match = re.search(r"^cmdstat_json\.get:calls=(\d+),usec=(\d+)", info, re.I | re.M)
    cpu = sum(float(value) for value in re.findall(r"^used_cpu_(?:user|sys)_main_thread:(\S+)", info, re.M))
    return {"calls": int(match[1]), "usec": int(match[2]), "main_thread_cpu_seconds": cpu}


def measure(args, base, origin, cache, case, nonce, protocol, tls, track_redis=False):
    pattern = f"{base}/mocks/public/items/{case}-{nonce}"
    command = ["oha", "-z", f"{args.seconds}s", "-c", str(args.connections), "-w",
               "-t", "4s", "--no-tui", "--output-format", "json",
               "-H", f"X-Mocks-Cache-Control: {CACHE_HEADER}"]
    if protocol == "https2":
        command.extend(["--http-version", "2", "-p", "1"])
    else:
        command.extend(["--http-version", "1.1", "-r", "0"])
    if protocol != "http1":
        command.extend(["--cacert", tls["ca"]])
    if case == "miss":
        pattern += "-[0-9a-f]{16}"
        command.append("--rand-regex-url")
    before = upstream_requests(origin)
    keys_before = cache.count()
    redis_before = redis_stats(cache) if track_redis else None
    sample = json.loads(output(*command, pattern))
    redis_after = redis_stats(cache) if track_redis else None
    statuses = sample["statusCodeDistribution"]
    counts = statuses.get("200", 0)
    errors = sample["errorDistribution"]
    distance = upstream_requests(origin) - before
    writes = cache.count() - keys_before
    if not counts or set(statuses) != {"200"} or errors:
        raise RuntimeError(f"{case}: HTTP statuses {statuses}, request errors {errors}")
    if distance != (0 if case == "warm" else counts):
        raise RuntimeError(f"{case}: got {distance} upstream requests for {counts} HTTP responses")
    if writes != (counts if case == "miss" else 0):
        raise RuntimeError(f"{case}: got {writes} Redis writes for {counts} HTTP responses")
    result = {"upstream": distance, "redis_keys_added": writes, "oha": sample}
    if track_redis:
        delta = {key: redis_after[key] - redis_before[key] for key in redis_before}
        if delta["calls"] != counts:
            raise RuntimeError(f"Expected {counts} Redis reads but got {delta['calls']}")
        result["redis_json_get"] = delta
    return result


def check_origin(base, nonce, protocol, tls):
    def check(case, expected):
        id_ = f"{case}-{nonce}-check"
        tag, body = request(f"{base}/mocks/public/items/{id_}", protocol, tls)
        if tag != expected or json.loads(body) != {"id": id_, "name": f"Item {id_}"}:
            raise RuntimeError(f"Unexpected {case} response ({tag}): {body!r}")

    check("warm", "CACHE_MISS")
    check("warm", "CACHE_HIT")
    check("miss", "CACHE_MISS")
    check("forward", "CACHE_NOT_ENABLED")


def report(samples):
    print("protocol workers scenario implementation rps p50_ms p95_ms p99_ms")
    for (protocol, workers, case, candidate), group in sorted(samples.items()):
        stats = [sample["oha"] for sample in group]
        rps = statistics.median(row["summary"]["requestsPerSec"] for row in stats)
        ms = [1000 * statistics.median(row["latencyPercentiles"][p] for row in stats)
              for p in ("p50", "p95", "p99")]
        print(f"{protocol:8} {workers:7} {case:8} {candidate:14} {rps:7.0f} "
              + " ".join(f"{value:8.2f}" for value in ms))


def benchmark(args, js, rust, scratch, cache, origin, tls):
    rust_dir = scratch / "rust"
    rust_dir.mkdir()
    proxy, metrics = port(), port()
    samples = {}
    for protocol in args.protocols:
        scheme = "http" if protocol == "http1" else "https"
        base = f"{scheme}://127.0.0.1:{proxy}/bench"
        for workers in args.workers:
            for working_dir in (js, rust_dir):
                config(working_dir, proxy, metrics, workers, origin, cache, protocol, tls)
            for trial in range(1, args.rounds + 1):
                order = CANDIDATES if trial % 2 else CANDIDATES[::-1]
                for candidate in order:
                    cache.clear()
                    cwd = js if candidate == "javascript" else rust_dir
                    cmd = [args.node, "src/index.js"] if candidate == "javascript" else [rust / "speedis"]
                    with app(cmd, cwd, scratch / f"{candidate}.log", SPEEDIS_BIND="127.0.0.1",
                             NODE_ENV="production", RUST_LOG="warn") as proc:
                        ready(lambda: request(f"{base}/mocks/public/items/forward-ready", protocol, tls), proc)
                        nonce = f"{workers}-{trial}-{order.index(candidate)}"
                        check_origin(base, nonce, protocol, tls)
                        request(f"{base}/mocks/public/items/warm-{nonce}", protocol, tls)
                        cases = ("warm", "miss", "forward")
                        for case in cases[trial % 3:] + cases[:trial % 3]:
                            print(f"{protocol}, {candidate}, {workers} workers, round {trial}, {case}", flush=True)
                            sample = measure(args, base, origin, cache, case, nonce, protocol, tls)
                            sample["round"] = trial
                            samples.setdefault((protocol, workers, case, candidate), []).append(sample)
    return samples


def connection_sweep(args, rust, scratch, cache, origin, tls):
    cwd = scratch / "rust"
    cwd.mkdir()
    proxy, metrics = port(), port()
    records = []
    for protocol in args.protocols:
        scheme = "http" if protocol == "http1" else "https"
        base = f"{scheme}://127.0.0.1:{proxy}/bench"
        for workers in args.workers:
            groups = {count: [] for count in args.redis_read_connections}
            counts = list(groups)
            for trial in range(args.rounds):
                start = trial % len(counts)
                for count in counts[start:] + counts[:start]:
                    cache.clear()
                    baseline_clients = output(*cache.cli, "CLIENT", "LIST").splitlines()
                    config(cwd, proxy, metrics, workers, origin, cache, protocol, tls, count)
                    with app([rust / "speedis"], cwd, scratch / "rust.log", SPEEDIS_BIND="127.0.0.1",
                             RUST_LOG="warn") as proc:
                        ready(lambda: request(f"{base}/mocks/public/items/forward-ready", protocol, tls), proc)
                        clients = output(*cache.cli, "CLIENT", "LIST").splitlines()
                        if len(clients) - len(baseline_clients) != count:
                            raise RuntimeError(f"Expected {count} physical Redis connections")
                        nonce = f"{workers}-{trial}-{count}"
                        url = f"{base}/mocks/public/items/warm-{nonce}"
                        for expected in ("CACHE_MISS", "CACHE_HIT"):
                            tag, _ = request(url, protocol, tls)
                            if tag != expected:
                                raise RuntimeError(f"Expected {expected}, got {tag}")
                        print(f"{protocol}, rust, {workers} workers, round {trial + 1}, "
                              f"warm, {count} Redis connections", flush=True)
                        sample = measure(args, base, origin, cache, "warm", nonce, protocol, tls, track_redis=True)
                        sample.update(round=trial + 1, verified_connections=count)
                        groups[count].append(sample)
            for count, samples in groups.items():
                records.append({"protocol": protocol, "workers": workers, "scenario": "warm",
                                "implementation": "rust", "redis_read_connections": count,
                                "samples": samples})
                rps = statistics.median(sample["oha"]["summary"]["requestsPerSec"] for sample in samples)
                print(f"{protocol}, {workers} workers, {count} Redis connections: {rps:.0f} req/s")
    return records


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--node", type=Path, default=Path(shutil.which("node") or "node"))
    parser.add_argument("--workers", nargs="+", type=int, default=[1, 4])
    parser.add_argument("--seconds", type=int, default=5)
    parser.add_argument("--connections", type=int, default=64)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--protocols", nargs="+", choices=PROTOCOLS, default=["http1"])
    parser.add_argument("--redis-url", help="Exclusive RedisJSON endpoint for the benchmark, with no embedded credentials")
    parser.add_argument("--redis-cli", default="redis-cli", help="Redis CLI for a remote endpoint")
    parser.add_argument("--redis-read-connections", type=int, nargs="+",
                        help="Run only the Rust warm-hit workload at each Redis connection count")
    parser.add_argument("--output", type=Path, default=Path("bench/results.json"))
    args = parser.parse_args()
    if min(args.seconds, args.connections, args.rounds, *args.workers) < 1:
        parser.error("Durations and counts must be positive")
    if args.redis_read_connections and any(not 1 <= count <= 64 for count in args.redis_read_connections):
        parser.error("Redis read connection counts must be between 1 and 64")
    if args.redis_url:
        address = urlsplit(args.redis_url)
        if address.scheme not in ("redis", "rediss") or not address.hostname or address.username is not None:
            parser.error("Use a redis:// or rediss:// URL with no embedded credentials")
    args.output = args.output.resolve()
    args.node = args.node.expanduser().resolve()
    rust = ROOT / "target/release"
    run(["cargo", "build", "--release", "--locked", "--bins"], cwd=ROOT)
    versions = {"rustc": output("rustc", "--version"), "oha": output("oha", "--version"),
                "os": platform.platform()}
    with tempfile.TemporaryDirectory(prefix="speedis-benchmark-") as scratch:
        scratch = Path(scratch)
        js = scratch / "javascript"
        if not args.redis_read_connections:
            versions.update(node=output(args.node, "--version"), baseline=BASELINE)
            js.mkdir()
            archive = scratch / "baseline.tar"
            run(["git", "archive", "-o", archive, BASELINE], cwd=ROOT)
            run(["tar", "-xf", archive, "-C", js])
            run(["npm", "ci", "--no-audit", "--no-fund"], cwd=js,
                env={**os.environ, "PATH": f"{args.node.parent}{os.pathsep}{os.environ['PATH']}"})
        origin = port()
        tls = certificates(scratch) if any(protocol != "http1" for protocol in args.protocols) else None
        backend = [rust / "speedis-mocks"]
        with redis(args.redis_url, args.redis_cli) as cache, app(
            backend, ROOT, scratch / "origin.log", SPEEDIS_MOCK_HTTP="1",
            SPEEDIS_MOCK_BIND="127.0.0.1", SPEEDIS_MOCK_PORT=str(origin),
        ) as mock:
            ready(lambda: verify_redis(cache))
            ready(lambda: upstream_requests(origin), mock)
            server_info = output(*cache.cli, "INFO", "server")
            versions["redis"] = re.search(r"^redis_version:(\S+)", server_info, re.M)[1]
            if cache.container:
                versions["redis_image"] = REDIS_IMAGE
                versions["redis_image_digest"] = output("docker", "inspect", "-f", "{{.Image}}", cache.container)
            if args.redis_read_connections:
                records = connection_sweep(args, rust, scratch, cache, origin, tls)
            else:
                samples = benchmark(args, js, rust, scratch, cache, origin, tls)
                records = [{"protocol": protocol, "workers": w, "scenario": case, "implementation": impl, "samples": group}
                           for (protocol, w, case, impl), group in sorted(samples.items())]
                report(samples)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps({"versions": versions, "seconds": args.seconds,
                                      "connections": args.connections, "results": records}, indent=2) + "\n")


if __name__ == "__main__":
    main()
