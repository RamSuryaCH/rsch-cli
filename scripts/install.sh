#!/bin/sh
# Install the latest (or a chosen) RSCH release for this machine.
#
#   curl -fsSL https://raw.githubusercontent.com/RamSuryaCH/rsch-cli/main/scripts/install.sh | sh
#
# Environment:
#   RSCH_VERSION       version to install, without the leading v (default: the latest published release)
#   RSCH_INSTALL_DIR   where to put the binary (default: $HOME/.local/bin)
#   RSCH_REPO          GitHub owner/name (default: RamSuryaCH/rsch-cli)
#   RSCH_RELEASE_BASE_URL   download base, for mirrors and tests (default: https://github.com/$RSCH_REPO/releases/download)
#
# The archive's SHA-256 is checked against the checksum file published next to it. That catches a damaged
# download. It does not prove who built the file, because both come from the same place. For that, build from source.
set -eu

repo=${RSCH_REPO:-RamSuryaCH/rsch-cli}
base=${RSCH_RELEASE_BASE_URL:-https://github.com/${repo}/releases/download}
dir=${RSCH_INSTALL_DIR:-${HOME}/.local/bin}
version=${RSCH_VERSION:-}

fail() { printf 'install: %s\n' "$1" >&2; exit 1; }

case "$(uname -s)" in
    Linux) os=linux ;;
    Darwin) os=macos ;;
    *) fail "unsupported operating system: $(uname -s). Build from source with cargo." ;;
esac
case "$(uname -m)" in
    x86_64 | amd64) arch=x86_64 ;;
    arm64 | aarch64) arch=aarch64 ;;
    *) fail "unsupported CPU: $(uname -m). Build from source with cargo." ;;
esac
label="${os}-${arch}"
[ "${label}" != "linux-aarch64" ] || fail "there is no prebuilt Linux arm64 release yet. Build from source with cargo."

command -v curl >/dev/null 2>&1 || fail "curl is required"
if command -v sha256sum >/dev/null 2>&1; then
    sha256() { sha256sum "$1" | awk '{print $1}'; }
elif command -v shasum >/dev/null 2>&1; then
    sha256() { shasum -a 256 "$1" | awk '{print $1}'; }
else
    fail "sha256sum or shasum is required to verify the download"
fi

if [ -z "${version}" ]; then
    version=$(curl -fsSL "https://api.github.com/repos/${repo}/releases/latest" | sed -n 's/.*"tag_name": *"v\{0,1\}\([^"]*\)".*/\1/p' | head -n 1)
    [ -n "${version}" ] || fail "could not find a published release for ${repo}. Set RSCH_VERSION, or build from source."
fi
case "${version}" in
    *[!0-9A-Za-z.-]* | "") fail "invalid version: ${version}" ;;
esac

name="rsch-${version}-${label}"
tmp=$(mktemp -d "${TMPDIR:-/tmp}/rsch-install.XXXXXX")
trap 'rm -rf -- "${tmp}"' EXIT INT TERM

printf 'Downloading %s ...\n' "${name}"
curl -fsSL -o "${tmp}/${name}.tar.gz" "${base}/v${version}/${name}.tar.gz" || fail "download failed: ${base}/v${version}/${name}.tar.gz"
curl -fsSL -o "${tmp}/${name}.tar.gz.sha256" "${base}/v${version}/${name}.tar.gz.sha256" || fail "checksum download failed"

expected=$(awk '{print $1}' "${tmp}/${name}.tar.gz.sha256")
actual=$(sha256 "${tmp}/${name}.tar.gz")
[ -n "${expected}" ] && [ "${expected}" = "${actual}" ] || fail "checksum mismatch. Nothing was installed."

tar -xzf "${tmp}/${name}.tar.gz" -C "${tmp}"
[ -f "${tmp}/${name}/rsch" ] || fail "the archive does not contain rsch"
mkdir -p "${dir}"
install -m 755 "${tmp}/${name}/rsch" "${dir}/rsch"
printf 'Installed %s\n' "${dir}/rsch"
"${dir}/rsch" --version
case ":${PATH}:" in
    *":${dir}:"*) ;;
    *) printf 'Add %s to your PATH to run `rsch`.\n' "${dir}" ;;
esac
