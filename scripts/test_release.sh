#!/usr/bin/env bash
# Tests scripts/package.sh and scripts/install.sh against a real binary and a local HTTP server.
#   scripts/test_release.sh [path-to-rsch-binary]     (default: target/release/rsch)
set -euo pipefail
repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
binary=${1:-${repo_root}/target/release/rsch}
[[ -x "${binary}" ]] || { printf 'build first: cargo build --release (missing %s)\n' "${binary}" >&2; exit 1; }
command -v python3 >/dev/null || { printf 'skipped: python3 is needed for the local download server\n'; exit 0; }

work=$(mktemp -d "${TMPDIR:-/tmp}/rsch-release-test.XXXXXX")
server_pid=''
cleanup() { [[ -z "${server_pid}" ]] || kill "${server_pid}" 2>/dev/null || true; rm -rf -- "${work}"; }
trap cleanup EXIT

pass=0
ok() { pass=$((pass + 1)); printf 'ok   %s\n' "$1"; }
die() { printf 'FAIL %s\n' "$1" >&2; exit 1; }

case "$(uname -s)" in Linux) os=linux ;; Darwin) os=macos ;; *) printf 'skipped: unsupported OS\n'; exit 0 ;; esac
case "$(uname -m)" in x86_64 | amd64) arch=x86_64 ;; arm64 | aarch64) arch=aarch64 ;; *) printf 'skipped: unsupported CPU\n'; exit 0 ;; esac
label="${os}-${arch}"
version=$("${binary}" --version | awk '{print $2}')

# --- package.sh
"${repo_root}/scripts/package.sh" "${binary}" "${version}" "${label}" "${work}/dist" >/dev/null
archive="${work}/dist/rsch-${version}-${label}.tar.gz"
[[ -f "${archive}" && -f "${archive}.sha256" ]] || die "package.sh did not write the archive and checksum"
ok "package.sh writes an archive and a checksum"
listing=$(tar -tzf "${archive}")
for f in rsch LICENSE NOTICE README.md; do grep -q "/${f}\$" <<<"${listing}" || die "archive is missing ${f}"; done
ok "archive contains the binary, LICENSE, NOTICE and README"
[[ "$(awk '{print $2}' "${archive}.sha256")" == "rsch-${version}-${label}.tar.gz" ]] || die "checksum file names the wrong archive"
ok "checksum file names the archive (no path)"

for bad in "1.0" "v1.0.0" "1.0.0;rm" ""; do
    if "${repo_root}/scripts/package.sh" "${binary}" "${bad}" "${label}" "${work}/x" >/dev/null 2>&1; then die "package.sh accepted version '${bad}'"; fi
done
if "${repo_root}/scripts/package.sh" "${binary}" "${version}" "Linux" "${work}/x" >/dev/null 2>&1; then die "package.sh accepted a bad label"; fi
if "${repo_root}/scripts/package.sh" "${work}/nope" "${version}" "${label}" "${work}/x" >/dev/null 2>&1; then die "package.sh accepted a missing binary"; fi
ok "package.sh rejects bad versions, labels and a missing binary"

# --- install.sh against a local server laid out like GitHub release downloads: /v<version>/<file>
mkdir -p "${work}/site/v${version}"
cp "${work}/dist/"* "${work}/site/v${version}/"
port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')
(cd "${work}/site" && exec python3 -m http.server "${port}" --bind 127.0.0.1 >/dev/null 2>&1) &
server_pid=$!
for _ in $(seq 1 50); do curl -fs "http://127.0.0.1:${port}/" >/dev/null 2>&1 && break; sleep 0.1; done
export RSCH_RELEASE_BASE_URL="http://127.0.0.1:${port}"

out=$(RSCH_VERSION="${version}" RSCH_INSTALL_DIR="${work}/bin" sh "${repo_root}/scripts/install.sh" 2>&1) || die "install failed: ${out}"
[[ -x "${work}/bin/rsch" ]] || die "install.sh did not install the binary"
[[ "$("${work}/bin/rsch" --version)" == "rsch ${version}" ]] || die "installed binary reports the wrong version"
ok "install.sh downloads, verifies and installs a working binary"

# a tampered archive must be rejected and must not replace an installed binary
mkdir -p "${work}/bin2"; printf '#!/bin/sh\necho old\n' > "${work}/bin2/rsch"; chmod +x "${work}/bin2/rsch"
printf 'tampered' >> "${work}/site/v${version}/rsch-${version}-${label}.tar.gz"
if out=$(RSCH_VERSION="${version}" RSCH_INSTALL_DIR="${work}/bin2" sh "${repo_root}/scripts/install.sh" 2>&1); then die "install.sh accepted a tampered archive"; fi
grep -q "checksum mismatch" <<<"${out}" || die "wrong error for a tampered archive: ${out}"
[[ "$("${work}/bin2/rsch")" == "old" ]] || die "a failed install replaced the existing binary"
ok "install.sh rejects a tampered archive and leaves the existing binary alone"

if out=$(RSCH_VERSION="9.9.9" RSCH_INSTALL_DIR="${work}/bin3" sh "${repo_root}/scripts/install.sh" 2>&1); then die "install.sh succeeded for a version that does not exist"; fi
[[ ! -e "${work}/bin3/rsch" ]] || die "installed something for a missing version"
ok "install.sh fails cleanly for a version that is not published"

if RSCH_VERSION='1.0.0/../../x' RSCH_INSTALL_DIR="${work}/bin4" sh "${repo_root}/scripts/install.sh" >/dev/null 2>&1; then die "install.sh accepted a path in the version"; fi
ok "install.sh rejects a version containing path characters"

printf '\n%d release checks passed (%s)\n' "${pass}" "${label}"
