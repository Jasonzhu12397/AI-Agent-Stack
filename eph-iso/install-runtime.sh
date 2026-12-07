#!/bin/sh
set -eu

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
DESTDIR=${DESTDIR:-}

install -d -m 0755 "${DESTDIR}/usr/local/sbin"
install -d -m 0755 "${DESTDIR}/usr/local/lib/ai-agent-stack"
install -d -m 0755 "${DESTDIR}/usr/share/ai-agent-studio/eph-manifests"

install -m 0755 "$SCRIPT_DIR/bootstrap.py" "${DESTDIR}/usr/local/sbin/eph-bootstrap"
install -m 0644 "$SCRIPT_DIR/local_registry.py" "${DESTDIR}/usr/local/lib/ai-agent-stack/local_registry.py"
install -m 0644 "$SCRIPT_DIR/manifests/namespace.yaml" "${DESTDIR}/usr/share/ai-agent-studio/eph-manifests/namespace.yaml"
install -m 0644 "$SCRIPT_DIR/manifests/rbac.yaml" "${DESTDIR}/usr/share/ai-agent-studio/eph-manifests/rbac.yaml"
install -m 0644 "$SCRIPT_DIR/manifests/eph-agent.yaml" "${DESTDIR}/usr/share/ai-agent-studio/eph-manifests/eph-agent.yaml"
