#!/usr/bin/env bash
# Headless Linux server-mode rehearsal for a real built binary.
#
# Runs the artifact in a disposable directory under the current unprivileged
# account with test TLS, loopback Nginx, external supervisord, isolated XDG
# roots, a fake fixture site, a >100 MB workspace transfer, a real staged update
# to a second build, and offline update recovery. Never runs on a production
# hostname or with real credentials. Graphical VNC/Chrome/Cloudflare checks are
# documented as a separate manual release gate in docs/releasing.md.
set -euo pipefail

if [ "$(uname -s)" != "Linux" ]; then
    echo "server-rehearsal.sh requires Linux" >&2
    exit 2
fi
if [ "$(id -u)" -eq 0 ]; then
    echo "server-rehearsal.sh must run as an unprivileged account" >&2
    exit 2
fi
for required in nginx supervisord supervisorctl openssl python3 curl; do
    if ! command -v "$required" >/dev/null 2>&1; then
        echo "server-rehearsal.sh requires $required" >&2
        exit 2
    fi
done

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
FIXTURES="$ROOT_DIR/tests/fixtures/server-rehearsal"

case "$(uname -m)" in
    x86_64) asset="cv-linux-x64" ;;
    aarch64|arm64) asset="cv-linux-arm64" ;;
    *)
        echo "unsupported rehearsal architecture: $(uname -m)" >&2
        exit 2
        ;;
esac

artifact="${CV_REHEARSAL_ARTIFACT:-$ROOT_DIR/dist/$asset}"
next_artifact="${CV_REHEARSAL_NEXT_ARTIFACT:-}"
next_version="${CV_REHEARSAL_NEXT_VERSION:-}"
slug="${CV_REHEARSAL_SLUG:-owner/cv}"

if [ ! -f "$artifact" ]; then
    echo "missing rehearsal artifact: $artifact" >&2
    exit 2
fi
if [ -z "$next_artifact" ] || [ ! -f "$next_artifact" ]; then
    echo "CV_REHEARSAL_NEXT_ARTIFACT must point at the second built binary" >&2
    exit 2
fi
if [ -z "$next_version" ]; then
    echo "CV_REHEARSAL_NEXT_VERSION must name the second binary's version" >&2
    exit 2
fi

exec python3 "$FIXTURES/rehearsal.py" \
    --fixture-dir "$FIXTURES" \
    --artifact "$artifact" \
    --next-artifact "$next_artifact" \
    --next-version "$next_version" \
    --slug "$slug"
