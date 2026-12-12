#!/usr/bin/env bash
# Package a built `rsch` binary into a release archive plus a SHA-256 checksum file.
#
#   scripts/package.sh <binary> <version> <label> [out_dir]
#
# <version> is semver without the leading v (for example 0.2.0). <label> is <os>-<arch>, such as
# linux-x86_64 or macos-aarch64. Writes <out_dir>/rsch-<version>-<label>.tar.gz and .tar.gz.sha256.
set -euo pipefail

if (($# < 3 || $# > 4)); then
    printf 'usage: %s <binary> <version> <label> [out_dir]\n' "$0" >&2
    exit 2
fi
binary=$1
version=$2
label=$3
out_dir=${4:-dist}
repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)

[[ -f "${binary}" && -x "${binary}" ]] || { printf 'not an executable file: %s\n' "${binary}" >&2; exit 1; }
[[ "${version}" =~ ^[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z.-]+)?$ ]] || { printf 'invalid version: %s\n' "${version}" >&2; exit 1; }
[[ "${label}" =~ ^[a-z0-9]+-[a-z0-9_]+$ ]] || { printf 'invalid label (expected <os>-<arch>): %s\n' "${label}" >&2; exit 1; }

if command -v sha256sum >/dev/null 2>&1; then
    sha256() { sha256sum "$1" | awk '{print $1}'; }
else
    sha256() { shasum -a 256 "$1" | awk '{print $1}'; }
fi

name="rsch-${version}-${label}"
stage=$(mktemp -d "${TMPDIR:-/tmp}/rsch-package.XXXXXX")
trap 'rm -rf -- "${stage}"' EXIT
mkdir -p "${stage}/${name}" "${out_dir}"
install -m 755 "${binary}" "${stage}/${name}/rsch"
for f in LICENSE NOTICE README.md; do
    cp "${repo_root}/${f}" "${stage}/${name}/${f}"
done

archive="${out_dir}/${name}.tar.gz"
tar -C "${stage}" -czf "${archive}" "${name}"
printf '%s  %s\n' "$(sha256 "${archive}")" "${name}.tar.gz" > "${archive}.sha256"
printf '%s\n%s\n' "${archive}" "${archive}.sha256"
