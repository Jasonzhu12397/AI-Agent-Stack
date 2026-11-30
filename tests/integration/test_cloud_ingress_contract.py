#!/usr/bin/env python3
"""Static contract checks for the cloud web -> Rust API proxy path."""
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]


def read(relative):
    return (ROOT / relative).read_text(encoding="utf-8")


def main():
    nginx = read("deploy/cloud-control-plane/nginx.conf")
    compose = read("deploy/docker-compose.cloud.yml")

    upstreams = set(re.findall(r"set \$api_upstream ([^;]+);", nginx))
    assert upstreams == {"api:8080"}, upstreams
    assert re.search(r"RUST_API_LISTEN:\s*0\.0\.0\.0:8080", compose)
    assert 'expose:\n      - "8080"' in compose
    assert "X-Real-IP $remote_addr" in nginx
    assert "TRUSTED_PROXY_CIDRS" in compose
    assert "172.30.240.2/32" in compose
    assert "${WEB_INTERNAL_IP:-172.30.240.2}" in compose
    assert "${CLOUD_NETWORK_SUBNET:-172.30.240.0/24}" in compose
    print("cloud ingress contract ok")


if __name__ == "__main__":
    try:
        main()
    except AssertionError as error:
        print(f"cloud ingress contract failed: {error}", file=sys.stderr)
        raise SystemExit(1) from error
