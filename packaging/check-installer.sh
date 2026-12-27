#!/bin/sh
# Run from the workspace root in both CI systems.
set -eu

repo=$(cargo metadata --no-deps --format-version 1 | jq -er '
  .packages[] | select(.name == "aoostar-lcd") | .repository | sub("^https://github.com/"; "")
')
grep -Fxq "REPO=\"\${AOOSTAR_LCD_REPO:-$repo}\"" packaging/install.sh || {
  printf 'Installer repository differs from the Cargo manifest (%s)\n' "$repo" >&2
  exit 1
}
