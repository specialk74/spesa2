#!/usr/bin/env bash
# Run on the Pi by tools/deploy-rpi.sh after a successful deploy (it is sent over
# ssh, not installed): keeps the last N deploy backups of the program and of `site`
# in <dir>/backup and removes the older ones. Other files there (databases,
# services, crontabs, ROLLBACK.md) are not touched.
#
# Uso: bash -s -- <dir> <N> < tools/prune-backups.sh

set -euo pipefail
dir=$1 keep=$2
[[ $keep =~ ^[1-9][0-9]*$ ]] || { echo "prune-backups: N must be at least 1, not '$keep'" >&2; exit 1; }
cd "$dir/backup"
for kind in spesa-prima site-prima; do
    # names end with the date (AAAAMMGG-HHMMSS): sorted by name = sorted by time
    all=$(ls -1d "$kind"-[0-9]* 2>/dev/null | sort || true)
    count=$(grep -c . <<<"$all" || true) # grep -c fails when it counts 0
    extra=$(( count - keep ))
    old=$( (( extra > 0 )) && head -n "$extra" <<<"$all" || true)
    if [[ -n $old ]]; then
        echo "$old" | sed 's#^#  cancello backup/#'
        echo "$old" | xargs rm -rf
    fi
done
