#!/usr/bin/env python3
"""Benchmark the release binary against the pinned JavaScript branch snapshot."""

import argparse
import contextlib
import json
import os
import platform
from pathlib import Path
import re
import shutil
import signal
import socket
import statistics
import subprocess
import tempfile
import time
import urllib.request


BASELINE = "e7a522a92516ec9a5a7edf99b3733564b3559458"
ROOT = Path(__file__).resolve().parent.parent
REDIS_IMAGE = "redis:8.4.3-alpine"
CACHE_HEADER = "public, max-age=300"
CANDIDATES = ("javascript", "rust")


def run(args, **kwargs):
    return subprocess.run(args, check=True, **kwargs)


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def ready(check, process=None):
    for _ in range(120):
        try:
            return check()
        except (OSError, subprocess.CalledProcessError, ValueError):
            if process is not None and process.poll() is not None:
                raise RuntimeError(f"Server exited with status {process.returncode}") from None
            time.sleep(0.1)
    raise RuntimeError("Service did not become ready")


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


@contextlib.contextmanager
def redis():
    container = output("docker", "run", "--rm", "-d", "-p", "127.0.0.1::6379", REDIS_IMAGE,
                       "redis-server", "--save", "", "--appendonly", "no")
    try:
        published = output("docker", "port", container, "6379/tcp").splitlines()[0]
        cache_port = int(published.rsplit(":", 1)[1])
        ready(lambda: redis_ping(container))
        result = output("docker", "exec", container, "redis-cli", "JSON.SET", "probe", "$", "{}")
        if result != "OK":
            raise RuntimeError(f"RedisJSON unavailable in {REDIS_IMAGE}: {result}")
        yield cache_port, container
    finally:
        subprocess.run(["docker", "stop", "-t", "1", container], stdout=subprocess.DEVNULL,
                       check=False)


def redis_cmd(container, *args):
    return output("docker", "exec", container, "redis-cli", "--raw", *args)


def redis_ping(container):
    if redis_cmd(container, "PING") != "PONG":
        raise ValueError("Redis is starting")


def request(url):
    req = urllib.request.Request(url, headers={"X-Mocks-Cache-Control": CACHE_HEADER})
    with urllib.request.urlopen(req, timeout=1) as response:
        return response.headers.get("x-speedis-cache-status", "").split(" from ")[0], response.read()


def upstream_requests(origin):
    with urllib.request.urlopen(f"http://127.0.0.1:{origin}/metrics", timeout=1) as response:
        match = re.search(r"^http_requests_total (\d+)$", response.read().decode(), re.MULTILINE)
    if not match:
        raise ValueError("Missing mock origin request counter")
    return int(match[1])


def config(working_dir, proxy, metrics, workers, origin, cache):
    conf = working_dir / "conf"
    origins = conf / "bench"
    origins.mkdir(parents=True, exist_ok=True)
    (conf / "speedis.json").write_text(json.dumps({
        "port": proxy, "metricServerPort": metrics, "maxNumberOfWorkers": workers,
        "metricServerLogLevel": "warn", "fastify": {"logger": False, "disableRequestLogging": True},
        "localOriginsConfigs": str(origins),
    }))
    (origins / "benchmark.json").write_text(json.dumps({
        "id": "benchmark",
        "prefix": "/bench",
        "origin": {
            "http1xOptions": {"host": "127.0.0.1", "port": origin},
            "headersToExclude": ["host"],
            "originTimeout": 3000,
        },
        "cache": {
            "defaultCacheSettings": {"methods": ["GET"], "ttl": 300},
            "cacheables": [{"urlPattern": "/mocks/public/items/(warm|miss)-"}],
        },
        "redis": {"redisOptions": {"url": f"redis://127.0.0.1:{cache}"}, "redisTimeout": 2500},
    }))


def measure(args, base, origin, container, case, nonce):
    pattern = f"{base}/mocks/public/items/{case}-{nonce}"
    command = ["oha", "-z", f"{args.seconds}s", "-c", str(args.connections), "-w", "-r", "0",
               "-t", "4s", "--no-tui", "--output-format", "json",
               "-H", f"X-Mocks-Cache-Control: {CACHE_HEADER}"]
    if case == "miss":
        pattern += "-[0-9a-f]{16}"
        command.append("--rand-regex-url")
    before = upstream_requests(origin)
    keys_before = int(redis_cmd(container, "DBSIZE"))
    sample = json.loads(output(*command, pattern))
    statuses = sample["statusCodeDistribution"]
    counts = statuses.get("200", 0)
    errors = sample["errorDistribution"]
    distance = upstream_requests(origin) - before
    writes = int(redis_cmd(container, "DBSIZE")) - keys_before
    if not counts or set(statuses) != {"200"} or errors:
        raise RuntimeError(f"{case}: HTTP statuses {statuses}, request errors {errors}")
    if distance != (0 if case == "warm" else counts):
        raise RuntimeError(f"{case}: got {distance} upstream requests for {counts} HTTP responses")
    if writes != (counts if case == "miss" else 0):
        raise RuntimeError(f"{case}: got {writes} Redis writes for {counts} HTTP responses")
    return {"upstream": distance, "redis_keys_added": writes, "oha": sample}


def check_origin(base, nonce):
    def check(case, expected):
        id_ = f"{case}-{nonce}-check"
        tag, body = request(f"{base}/mocks/public/items/{id_}")
        if tag != expected or json.loads(body) != {"id": id_, "name": f"Item {id_}"}:
            raise RuntimeError(f"Unexpected {case} response ({tag}): {body!r}")

    check("warm", "CACHE_MISS")
    check("warm", "CACHE_HIT")
    check("miss", "CACHE_MISS")
    check("forward", "CACHE_NOT_ENABLED")


def report(samples):
    print("workers scenario implementation rps p50_ms p95_ms p99_ms")
    for (workers, case, candidate), group in sorted(samples.items()):
        stats = [sample["oha"] for sample in group]
        rps = statistics.median(row["summary"]["requestsPerSec"] for row in stats)
        ms = [1000 * statistics.median(row["latencyPercentiles"][p] for row in stats)
              for p in ("p50", "p95", "p99")]
        print(f"{workers:7} {case:8} {candidate:14} {rps:7.0f} "
              + " ".join(f"{value:8.2f}" for value in ms))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--node", type=Path, default=Path(shutil.which("node") or "node"))
    parser.add_argument("--workers", nargs="+", type=int, default=[1, 4])
    parser.add_argument("--seconds", type=int, default=5)
    parser.add_argument("--connections", type=int, default=64)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--output", type=Path, default=Path("bench/results.json"))
    args = parser.parse_args()
    if min(args.seconds, args.connections, args.rounds, *args.workers) < 1:
        parser.error("Durations and counts must be positive")
    args.output = args.output.resolve()
    args.node = args.node.expanduser().resolve()
    rust = ROOT / "target/release"
    run(["cargo", "build", "--release", "--locked", "--bins"], cwd=ROOT)
    versions = {"node": output(args.node, "--version"), "rustc": output("rustc", "--version"),
                "oha": output("oha", "--version"), "os": platform.platform(),
                "redis_image": REDIS_IMAGE, "baseline": BASELINE}
    samples = {}
    with tempfile.TemporaryDirectory(prefix="speedis-benchmark-") as scratch:
        scratch = Path(scratch)
        js = scratch / "javascript"
        js.mkdir()
        archive = scratch / "baseline.tar"
        run(["git", "archive", "-o", archive, BASELINE], cwd=ROOT)
        run(["tar", "-xf", archive, "-C", js])
        run(["npm", "ci", "--no-audit", "--no-fund"], cwd=js,
            env={**os.environ, "PATH": f"{args.node.parent}{os.pathsep}{os.environ['PATH']}"})
        rust_dir = scratch / "rust"
        rust_dir.mkdir()
        proxy, metrics, origin = port(), port(), port()
        base = f"http://127.0.0.1:{proxy}/bench"
        backend = [rust / "speedis-mocks"]
        with redis() as (cache, container), app(
            backend, ROOT, scratch / "origin.log", SPEEDIS_MOCK_HTTP="1",
            SPEEDIS_MOCK_BIND="127.0.0.1", SPEEDIS_MOCK_PORT=str(origin),
        ) as mock:
            ready(lambda: upstream_requests(origin), mock)
            versions["redis_image_digest"] = output("docker", "inspect", "-f", "{{.Image}}", container)
            for workers in args.workers:
                config(js, proxy, metrics, workers, origin, cache)
                config(rust_dir, proxy, metrics, workers, origin, cache)
                for trial in range(1, args.rounds + 1):
                    order = CANDIDATES if trial % 2 else CANDIDATES[::-1]
                    for candidate in order:
                        redis_cmd(container, "FLUSHDB")
                        cwd = js if candidate == "javascript" else rust_dir
                        cmd = [args.node, "src/index.js"] if candidate == "javascript" else [rust / "speedis"]
                        with app(cmd, cwd, scratch / f"{candidate}.log", SPEEDIS_BIND="127.0.0.1",
                                 NODE_ENV="production", RUST_LOG="warn") as proc:
                            ready(lambda: request(f"{base}/mocks/public/items/forward-ready"), proc)
                            nonce = f"{workers}-{trial}-{order.index(candidate)}"
                            check_origin(base, nonce)
                            request(f"{base}/mocks/public/items/warm-{nonce}")
                            cases = ("warm", "miss", "forward")
                            for case in cases[trial % 3:] + cases[:trial % 3]:
                                print(f"{candidate}, {workers} workers, round {trial}, {case}", flush=True)
                                sample = measure(args, base, origin, container, case, nonce)
                                sample["round"] = trial
                                samples.setdefault((workers, case, candidate), []).append(sample)
    records = [{"workers": w, "scenario": case, "implementation": impl, "samples": group}
               for (w, case, impl), group in sorted(samples.items())]
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps({"versions": versions, "seconds": args.seconds,
                                      "connections": args.connections, "results": records}, indent=2) + "\n")
    report(samples)


if __name__ == "__main__":
    main()
