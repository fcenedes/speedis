#!/usr/bin/env python3
"""Fetch progress or the completed benchmark from the Speedis EC2 console."""

import argparse
import base64
import gzip
import json
from pathlib import Path
import re
import subprocess
import sys
import time


MODULE = Path(__file__).resolve().parent


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def console(region, instance):
    result = json.loads(output("aws", "ec2", "get-console-output", "--region", region,
                               "--instance-id", instance, "--latest", "--output", "json"))
    raw = result.get("Output") or ""
    try:
        return base64.b64decode(raw, validate=True).decode("utf-8", errors="replace")
    except ValueError:
        return raw


def results(log):
    match = re.search(r"SPEEDIS_RESULTS_BEGIN(.*?)SPEEDIS_RESULTS_END", log, re.S)
    if not match:
        return None
    lines = re.findall(r"^SPEEDIS_DATA ([A-Za-z0-9+/=]+)\r?$", match[1], re.M)
    return json.loads(gzip.decompress(base64.b64decode("".join(lines), validate=True)))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=Path("bench/results.json"))
    parser.add_argument("--wait", action="store_true", help="Poll for the completed benchmark")
    args = parser.parse_args()
    region = output("terraform", f"-chdir={MODULE}", "output", "-raw", "region")
    instance = output("terraform", f"-chdir={MODULE}", "output", "-raw", "speedis_instance_id")
    deadline = time.monotonic() + 45 * 60
    last = None
    while True:
        log = console(region, instance)
        if data := results(log):
            args.output.parent.mkdir(parents=True, exist_ok=True)
            args.output.write_text(json.dumps(data, indent=2) + "\n")
            print(f"Saved benchmark samples to {args.output}")
            return 0
        if re.search(r"SPEEDIS_VM_EXIT [1-9]", log):
            print("\n".join(log.splitlines()[-40:]), file=sys.stderr)
            return 1
        lines = [line.strip() for line in log.splitlines()
                 if re.search(r"SPEEDIS_PHASE|workers, round|Finished .*release.*profile", line)]
        latest = lines[-1] if lines else "Waiting for instance bootstrap"
        if latest != last:
            print(latest, flush=True)
            last = latest
        if not args.wait or time.monotonic() >= deadline:
            return 2
        time.sleep(15)


if __name__ == "__main__":
    sys.exit(main())
