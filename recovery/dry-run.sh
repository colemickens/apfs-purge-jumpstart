#!/bin/bash
# Run in Recovery's Terminal. A removal DRY RUN that saves a log and metadata
# backup here. Uses the same steps as remove.sh, but never passes --apply.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
. "$HERE/prepare.sh"
name="$HERE/dry-run-$(date +%Y%m%d-%H%M%S)"
main() {
power
prepare
awake
confirm DRYRUN "This only reads the disk and saves a backup." || die "not confirmed"
"$TOOL" remove "$store" --backup "$name.backup"
report=$("$TOOL" resume "$store" --backup "$name.backup")
echo "$report"
case "$report" in *"Nothing was cleared"*) ;; *) die "resume did not recognise the untouched disk" ;; esac
report=$(state)
case "$report" in *"SHA-256 $SHA"*) ;; *) die "this is not the driver setup.sh found; run setup.sh again" ;; esac
echo "DRY RUN PASSED"
}
logged "$name"
