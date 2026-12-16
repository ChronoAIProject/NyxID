#!/usr/bin/env bash
set -euo pipefail

# Isolate each attempt's signed indexes; never mix a failed update's lists.
configure_apt() {
  local source_file="$1" lists_dir="$2"
  apt_options=(
    -o "Dir::Etc::sourcelist=$source_file"
    -o Dir::Etc::sourceparts=-
    -o "Dir::State::Lists=$lists_dir"
    -o Dir::Cache::pkgcache=
    -o Dir::Cache::srcpkgcache=
    -o Acquire::Retries=2
    -o Acquire::http::Timeout=20
    -o Acquire::https::Timeout=20
    -o Acquire::Languages=none
    -o Acquire::IndexTargets::deb::DEP-11::DefaultEnabled=false
    -o Acquire::IndexTargets::deb::CNF::DefaultEnabled=false
    -o APT::Update::Error-Mode=any
  )
}

run_apt() { DEBIAN_FRONTEND=noninteractive apt-get "${apt_options[@]}" "$@"; }

# Internal subprocess: timeout bounds update AND downloads. Arguments remain
# argv throughout; no supplied text is evaluated as shell source.
if [[ "${1:-}" == --acquire ]]; then
  shift
  configure_apt "$1" "$2"
  shift 2
  run_apt update
  run_apt install --download-only -y "$@"
  exit 0
fi

host=false
container=false
if [[ "${1:-}" == --host ]]; then
  host=true
  shift
elif [[ "${1:-}" == --container ]]; then
  container=true
  shift
fi
if [[ "$#" == 0 ]]; then
  echo 'At least one Ubuntu package is required.' >&2
  exit 1
fi

# shellcheck source=/dev/null
source /etc/os-release
if [[ "$ID" != ubuntu || ! "${VERSION_CODENAME:-}" =~ ^[a-z]+$ ]]; then
  echo 'Build dependencies require an Ubuntu release codename.' >&2
  exit 1
fi
architecture="$(dpkg --print-architecture)"
case "$architecture" in
  amd64|i386)
    archive=https://archive.ubuntu.com/ubuntu
    security=https://security.ubuntu.com/ubuntu
    ;;
  *)
    archive=https://ports.ubuntu.com/ubuntu-ports
    security=$archive
    ;;
esac

# Minimal Ubuntu images have no CA bundle yet. Keep their existing HTTP
# bootstrap, still authenticated by archive signatures and signed package
# hashes. Hosted runners have certificates and continue using HTTPS.
if [[ "$host" == false && ! -s "/etc/ssl/certs/ca-certificates.crt" ]]; then
  archive="${archive/https:/http:}"
  security="${security/https:/http:}"
  scheme=http
else
  scheme=https
fi

workspace="$(mktemp -d)"
trap 'rm -rf "$workspace"' EXIT
chmod 755 "$workspace"

prepare_source() {
  local directory="$workspace/$1" archive_uri="$2" security_uri="$3"
  mkdir -p "$directory/lists/partial"
  chmod 755 "$directory" "$directory/lists" "$directory/lists/partial"
  source_file="$directory/ubuntu.sources"
  lists_dir="$directory/lists"
  cat > "$source_file" <<EOF
Types: deb
URIs: $archive_uri
Suites: $VERSION_CODENAME $VERSION_CODENAME-updates $VERSION_CODENAME-backports
Components: main restricted universe multiverse
Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg

Types: deb
URIs: $security_uri
Suites: $VERSION_CODENAME-security
Components: main restricted universe multiverse
Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg
EOF
  chmod 644 "$source_file"
}

acquire() {
  timeout --kill-after=5s "$1" bash "${BASH_SOURCE[0]}" --acquire \
    "$source_file" "$lists_dir" "${@:2}"
}

# Hosted setup steps run under a five-minute limit and fetch a small set. The
# machine image's desktop set is 622 packages (295 MB): a healthy primary took
# 59-84 s and the Azure mirror needs about five minutes, so give container
# builds room before failing over.
if [[ "$container" == true ]]; then
  primary_budget=180s
  fallback_budget=420s
else
  primary_budget=60s
  fallback_budget=120s
fi

prepare_source primary "$archive" "$security"
echo "Ubuntu acquisition: primary ($primary_budget budget)."
if acquire "$primary_budget" "$@"; then
  echo 'Ubuntu acquisition satisfied by primary.'
else
  primary_status=$?
  if [[ "$architecture" != amd64 ]]; then
    exit "$primary_status"
  fi
  echo "Ubuntu primary acquisition failed ($primary_status); trying fixed Azure mirror ($fallback_budget budget)." >&2
  prepare_source fallback "$scheme://azure.archive.ubuntu.com/ubuntu" "$scheme://azure.archive.ubuntu.com/ubuntu"
  acquire "$fallback_budget" "$@"
  echo 'Ubuntu acquisition satisfied by fallback (azure.archive.ubuntu.com).'
fi

# Never retry dpkg/package scripts through another source. --no-download keeps
# the real install from extending acquisition beyond its explicit time budget.
configure_apt "$source_file" "$lists_dir"
run_apt install --no-download -y "$@"

# The next container build step combines this winning source with its existing
# Debian Chromium list, then removes the temporary sources. Never change /etc/apt.
if [[ "$container" == true ]]; then
  cp "$source_file" "/tmp/nyxid-ubuntu.sources"
  echo 'Ubuntu winning source recorded for the Chromium build step.'
fi
