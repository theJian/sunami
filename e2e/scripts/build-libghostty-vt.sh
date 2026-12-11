#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
E2E_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
CACHE_DIR="${E2E_DIR}/.cache"

DEFAULT_URL="https://github.com/ghostty-org/ghostty/releases/download/tip/libghostty-vt-source.tar.gz"
DEFAULT_SHA256="a110fe870c350e3df397d7a379f36fc121006409924bd3e48e34dd7e4e374040"

TARBALL_URL="${LIBGHOSTTY_VT_TARBALL_URL:-${DEFAULT_URL}}"
EXPECTED_SHA256="${LIBGHOSTTY_VT_SHA256:-}"
if [ -z "${EXPECTED_SHA256}" ] && [ "${TARBALL_URL}" = "${DEFAULT_URL}" ]; then
  EXPECTED_SHA256="${DEFAULT_SHA256}"
fi

TARBALL="${CACHE_DIR}/libghostty-vt-source.tar.gz"
SRC_DIR="${LIBGHOSTTY_VT_SRC:-${CACHE_DIR}/libghostty-vt-src}"
OUT_DIR="${LIBGHOSTTY_VT_PREFIX:-${CACHE_DIR}/libghostty-vt-out}"
ZIG_BIN="${ZIG:-zig}"
STAMP_FILE="${OUT_DIR}/.build-stamp"

mkdir -p "${CACHE_DIR}"

if [ -z "${LIBGHOSTTY_VT_SRC:-}" ]; then
  need_download=0
  if [ ! -f "${TARBALL}" ]; then
    need_download=1
  elif [ -n "${EXPECTED_SHA256}" ]; then
    actual_sha="$(shasum -a 256 "${TARBALL}" | awk '{print $1}')"
    if [ "${actual_sha}" != "${EXPECTED_SHA256}" ]; then
      echo "Cached tarball SHA-256 mismatch (${actual_sha} != ${EXPECTED_SHA256}); re-downloading." >&2
      need_download=1
    fi
  fi

  if [ "${need_download}" -eq 1 ]; then
    tmp_tar="${TARBALL}.tmp.$$"
    rm -f "${tmp_tar}"
    curl -fsSL -o "${tmp_tar}" "${TARBALL_URL}"
    mv "${tmp_tar}" "${TARBALL}"
  fi

  actual_sha="$(shasum -a 256 "${TARBALL}" | awk '{print $1}')"
  if [ -n "${EXPECTED_SHA256}" ] && [ "${actual_sha}" != "${EXPECTED_SHA256}" ]; then
    echo "ERROR: libghostty-vt-source.tar.gz SHA-256 mismatch!" >&2
    echo "  expected: ${EXPECTED_SHA256}" >&2
    echo "  actual:   ${actual_sha}" >&2
    echo "If upstream tip rotated, set LIBGHOSTTY_VT_SHA256=${actual_sha} after inspecting release changes." >&2
    exit 1
  fi

  if [ ! -f "${SRC_DIR}/build.zig" ] || [ "${FORCE_EXTRACT:-0}" = "1" ]; then
    stage_dir="${CACHE_DIR}/libghostty-vt-stage.$$"
    rm -rf "${stage_dir}" "${SRC_DIR}"
    mkdir -p "${stage_dir}"
    tar -xzf "${TARBALL}" -C "${stage_dir}"

    if [ -f "${stage_dir}/build.zig" ]; then
      mv "${stage_dir}" "${SRC_DIR}"
    else
      shopt -s nullglob dotglob
      entries=("${stage_dir}"/*)
      shopt -u nullglob dotglob
      if [ "${#entries[@]}" -eq 1 ] && [ -f "${entries[0]}/build.zig" ]; then
        mv "${entries[0]}" "${SRC_DIR}"
        rmdir "${stage_dir}"
      else
        echo "ERROR: Could not locate build.zig inside ${TARBALL}" >&2
        ls -la "${stage_dir}" >&2
        rm -rf "${stage_dir}"
        exit 1
      fi
    fi
  fi
fi

if [ ! -f "${SRC_DIR}/build.zig" ]; then
  echo "ERROR: Expected build.zig at ${SRC_DIR}/build.zig" >&2
  exit 1
fi

build_key="${SRC_DIR}:${actual_sha:-local}:$("${ZIG_BIN}" version)"
if [ -f "${OUT_DIR}/include/ghostty/vt.h" ] && [ -f "${OUT_DIR}/lib/libghostty-vt.a" ] && [ "${FORCE_BUILD:-0}" != "1" ]; then
  if [ -f "${STAMP_FILE}" ] && [ "$(cat "${STAMP_FILE}")" = "${build_key}" ]; then
    echo "libghostty-vt already built at ${OUT_DIR}"
    exit 0
  fi
fi

rm -rf "${OUT_DIR}"
mkdir -p "${OUT_DIR}"

(
  cd "${SRC_DIR}"
  "${ZIG_BIN}" build \
    --prefix "${OUT_DIR}" \
    -Demit-lib-vt \
    -Doptimize=ReleaseFast \
    -Dsimd=true \
    -Demit-xcframework=false
)

if [ ! -f "${OUT_DIR}/include/ghostty/vt.h" ] || [ ! -f "${OUT_DIR}/lib/libghostty-vt.a" ]; then
  echo "ERROR: Missing expected libghostty-vt build outputs in ${OUT_DIR}" >&2
  exit 1
fi

printf '%s\n' "${build_key}" > "${STAMP_FILE}"
echo "Built libghostty-vt at ${OUT_DIR}"
if [ -f "${OUT_DIR}/lib/pkgconfig/libghostty-vt-static.pc" ]; then
  echo "--- libghostty-vt-static.pc ---"
  cat "${OUT_DIR}/lib/pkgconfig/libghostty-vt-static.pc"
fi
