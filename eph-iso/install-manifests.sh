#!/bin/sh
set -eu

SOURCE_DIR=$(CDPATH= cd -- "$(dirname -- "$0")/manifests" && pwd)
DESTDIR=${DESTDIR:-}
TARGET_DIR="${DESTDIR}/usr/share/ai-agent-studio/eph-manifests"

install -d -m 0755 "$TARGET_DIR"
install -m 0644 "$SOURCE_DIR/namespace.yaml" "$TARGET_DIR/namespace.yaml"
install -m 0644 "$SOURCE_DIR/rbac.yaml" "$TARGET_DIR/rbac.yaml"
install -m 0644 "$SOURCE_DIR/eph-agent.yaml" "$TARGET_DIR/eph-agent.yaml"
