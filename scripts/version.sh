# shellcheck shell=bash

current_version() {
  awk '/^\[workspace.package\]/ { inside = 1; next } /^\[/ { inside = 0 }
       inside && /^version *= *"/ { gsub(/.*= *"|".*/, ""); print; exit }' Cargo.toml
}

valid_version() {
  [[ "$1" =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)$ ]] && [ "${BASH_REMATCH[2]}" -lt 100 ] && [ "${BASH_REMATCH[3]}" -lt 100 ]
}

version_number() {
  local major minor patch
  IFS=. read -r major minor patch <<< "$1"
  printf '%d' "$((10#$major * 10000 + 10#$minor * 100 + 10#$patch))"
}

next_version() {
  local major minor patch
  IFS=. read -r major minor patch <<< "$1"
  if [ "$((10#$patch))" -lt 99 ]; then
    printf '%d.%d.%d' "$((10#$major))" "$((10#$minor))" "$((10#$patch + 1))"
  elif [ "$((10#$minor))" -lt 99 ]; then
    printf '%d.%d.0' "$((10#$major))" "$((10#$minor + 1))"
  else
    printf '%d.0.0' "$((10#$major + 1))"
  fi
}
