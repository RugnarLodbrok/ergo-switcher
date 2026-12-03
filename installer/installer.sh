#!/usr/bin/env bash
set -eu
for python in python3 python3.14 python3.13 python3.12 python3.11; do
    if command -v "$python" >/dev/null 2>&1 && "$python" -c 'import sys; sys.exit(sys.version_info < (3, 11))'; then
        project_dir="$(cd -- "$(dirname -- "$0")/.." && pwd)"
        PYTHONPATH="$project_dir${PYTHONPATH:+:$PYTHONPATH}" exec "$python" -m installer.main "$@"
    fi
done
printf '%s\n' 'Python 3.11 or newer is required.' >&2
exit 1
