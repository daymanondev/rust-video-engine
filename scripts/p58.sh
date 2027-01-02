#!/bin/bash
# Compare P5.7 and the current checkout using the same mixed quick8 workload.
set -euo pipefail
exec "$(dirname "$0")/p57.sh" --p58 "$@"
