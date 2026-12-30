#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIST_DIR="${ROOT_DIR}/dist"
TARGET_ARG="${1:-linux}"

usage() {
    echo "Usage: bash scripts/package-release.sh [linux|windows|all]" >&2
}

if [[ "$#" -gt 1 ]]; then
    usage
    exit 1
fi

case "${TARGET_ARG}" in
    linux|windows|all) ;;
    *)
        usage
        exit 1
        ;;
esac

VERSION="$(awk -F'"' '/^version = / { print $2; exit }' "${ROOT_DIR}/Cargo.toml")"
if [[ -z "${VERSION}" ]]; then
    echo "Error: could not read version from Cargo.toml" >&2
    exit 1
fi

stage_common() {
    local stage_dir="$1"
    cp "${ROOT_DIR}/.env.example" "${stage_dir}/.env.example"
    cp "${ROOT_DIR}/README.md" "${stage_dir}/README.md"

    mkdir -p "${stage_dir}/bin"
    cat > "${stage_dir}/bin/README.txt" <<'EOF'
Place portable sidecar binaries in this folder:
- Linux:   yt-dlp, ffmpeg
- Windows: yt-dlp.exe, ffmpeg.exe

flexible-social-dl automatically checks bin/ beside the executable (and the
working directory's bin/) before falling back to system PATH. You can also
override either path via YTDLP_PATH or FFMPEG_PATH in .env.
EOF

    mkdir -p "${stage_dir}/extension"
    cp -R "${ROOT_DIR}/extension/." "${stage_dir}/extension/"
    find "${stage_dir}/extension" -type f -name '*.test.mjs' -delete
}

build_linux() {
    local pkg_name="flexible-social-dl-${VERSION}-linux-x86_64"
    local stage_dir="${DIST_DIR}/${pkg_name}"
    local archive="${DIST_DIR}/${pkg_name}.tar.gz"

    echo "Building Linux release (${pkg_name})..."
    (cd "${ROOT_DIR}" && cargo build --release)

    rm -rf "${stage_dir}" "${archive}"
    mkdir -p "${stage_dir}"
    cp "${ROOT_DIR}/target/release/flexible-social-dl" "${stage_dir}/flexible-social-dl"
    stage_common "${stage_dir}"

    tar -C "${DIST_DIR}" -czf "${archive}" "${pkg_name}"
    echo "Created ${archive}"
}

build_windows() {
    if ! command -v cargo >/dev/null 2>&1 || ! cargo xwin --version >/dev/null 2>&1; then
        echo "Error: cargo-xwin is required to build Windows releases (cargo xwin --version failed)." >&2
        exit 1
    fi

    local pkg_name="flexible-social-dl-${VERSION}-windows-x86_64"
    local stage_dir="${DIST_DIR}/${pkg_name}"
    local archive="${DIST_DIR}/${pkg_name}.zip"

    echo "Building Windows release (${pkg_name})..."
    (cd "${ROOT_DIR}" && cargo xwin build --release --target x86_64-pc-windows-msvc)

    rm -rf "${stage_dir}" "${archive}"
    mkdir -p "${stage_dir}"
    cp "${ROOT_DIR}/target/x86_64-pc-windows-msvc/release/flexible-social-dl.exe" "${stage_dir}/flexible-social-dl.exe"
    stage_common "${stage_dir}"

    if command -v zip >/dev/null 2>&1; then
        (cd "${DIST_DIR}" && zip -rq "${pkg_name}.zip" "${pkg_name}")
        echo "Created ${archive}"
    elif command -v python3 >/dev/null 2>&1; then
        (cd "${DIST_DIR}" && python3 -m zipfile -c "${pkg_name}.zip" "${pkg_name}")
        echo "Created ${archive}"
    else
        echo "Warning: neither 'zip' nor 'python3' found; staged directory kept at ${stage_dir}" >&2
    fi
}

mkdir -p "${DIST_DIR}"

case "${TARGET_ARG}" in
    linux)
        build_linux
        ;;
    windows)
        build_windows
        ;;
    all)
        build_linux
        build_windows
        ;;
esac
