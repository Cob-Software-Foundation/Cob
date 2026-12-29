#!/usr/bin/env bash
# Builds and packages Cob for one target. Run ./install-deps first.
#
#   ./build.sh --<os> --<arch>
#
#   os:   --linux --windows --darwin       (--macos = --darwin)
#   arch: --amd64 --386 --arm64 --arm      (--arm32 = --arm)
#
# Windows and macOS are cross-compiled from Linux (mingw-w64 / llvm-mingw, and
# zig through cargo-zigbuild with a macOS SDK), so any Linux machine can build
# every target. Supported: linux amd64 386 arm64 arm | windows amd64 386 arm64 |
# darwin arm64 amd64.
#
# COB_SKIP_ZIG=1 skips bundling zig (quick local builds).
#
# Result, in dist/:
#   cob-<os>-<arch>.zip                    the release package (+ .sha256, .hashfrag)
#   cob-<os>-<arch>-symbols.zip            debug symbols, kept out of the package
#   cob-enterprise-<os>-<arch>[-symbols].zip   the licence-gated build, only when
#                                          keys/drm_pubkeys.txt exists
#   cob-*-embed*-<os>-<arch>.zip           the embeddable packages (full builds)
set -euo pipefail
cd "$(dirname "$0")"
# shellcheck source=tools/ci/portable.sh
. tools/ci/portable.sh

ZIG_VERSION="${ZIG_VERSION:-0.16.0}"            # the zig that is bundled for popcorn_comp
CACHE="${COB_BUILD_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/cob-build}"
COMMIT="${GITHUB_SHA:-$(git rev-parse HEAD 2>/dev/null || echo unknown)}"

die() { echo "build.sh: $*" >&2; exit 1; }
usage() { sed -n '2,/^set -euo/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//'; }

OS="" ARCH=""
for a in "$@"; do
  case "$a" in
    --linux|--windows) OS="${a#--}" ;;
    --darwin|--macos) OS="darwin" ;;
    --amd64|--386|--arm64|--arm) ARCH="${a#--}" ;;
    --arm32) ARCH="arm" ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; die "unknown option: $a" ;;
  esac
done
[ -n "$OS" ] && [ -n "$ARCH" ] || { usage >&2; die "both an OS and an architecture are required"; }

# ---- the target table -----------------------------------------------------------------
# RT = Rust target ("" = the machine's own), ZIG = the zig build bundled for the
# target, FULL = also build the raylib module (barn) and the embeddable packages.
EXE_SUF="" RT="" FULL=0 ZIG_EXT="tarxz"
case "$OS/$ARCH" in
  linux/amd64)   ARCHIVE=cob-linux-amd64;   ZIG=x86_64-linux;    FULL=1; NATIVE=x86_64 ;;
  linux/386)     ARCHIVE=cob-linux-386;     ZIG=x86-linux;       RT=i686-unknown-linux-gnu ;;
  linux/arm64)   ARCHIVE=cob-linux-arm64;   ZIG=aarch64-linux;   NATIVE=aarch64 ;;
  linux/arm)     ARCHIVE=cob-linux-arm32;   ZIG=arm-linux;       RT=armv7-unknown-linux-gnueabihf ;;
  windows/amd64) ARCHIVE=cob-windows-amd64; ZIG=x86_64-windows;  RT=x86_64-pc-windows-gnu;      FULL=1; ZIG_EXT=zip; EXE_SUF=.exe ;;
  windows/386)   ARCHIVE=cob-windows-386;   ZIG=x86-windows;      RT=i686-pc-windows-gnu;        FULL=1; ZIG_EXT=zip; EXE_SUF=.exe ;;
  windows/arm64) ARCHIVE=cob-windows-arm64; ZIG=aarch64-windows; RT=aarch64-pc-windows-gnullvm; FULL=1; ZIG_EXT=zip; EXE_SUF=.exe ;;
  darwin/arm64)  ARCHIVE=cob-darwin-arm64;  ZIG=aarch64-macos;   RT=aarch64-apple-darwin;       FULL=1 ;;
  darwin/amd64)  ARCHIVE=cob-darwin-amd64;  ZIG=x86_64-macos;    RT=x86_64-apple-darwin;        FULL=1 ;;
  *) die "unsupported target: $OS/$ARCH" ;;
esac
# targets with no Rust target build natively, so the machine has to be that arch
if [ -z "$RT" ] && [ "$(uname -m)" != "${NATIVE:-}" ]; then
  die "$OS/$ARCH builds natively: run it on a ${NATIVE:-?} machine (this one is $(uname -m))"
fi
[ "$(uname -s)" = "Linux" ] || die "build on Linux (Windows and macOS targets are cross-compiled from it)"

mkdir -p dist
export PATH="$HOME/.local/bin:$HOME/.cargo/bin:$PATH"
[ -d "$CACHE/llvm-mingw/bin" ] && export PATH="$CACHE/llvm-mingw/bin:$PATH"

# ---- per-target compilers, linkers and symbol tools ---------------------------------
TARGETARG=()
[ -n "$RT" ] && TARGETARG=(TARGET="$RT")

pick() { for t in "$@"; do command -v "$t" >/dev/null 2>&1 && { echo "$t"; return; }; done; echo "$1"; }

# Cargo reads CARGO_TARGET_<TRIPLE>_LINKER; the `cc` crate (which compiles SQLite
# for pantry) reads CC_<triple>. The Makefile's install_bin splits debug symbols
# out of every binary, which needs binutils that match the target.
case "$RT" in
  x86_64-apple-darwin|aarch64-apple-darwin)
    # zig compiles and links (cargo-zigbuild replaces `cargo build`); $SDKROOT is the
    # macOS SDK. "unpacked" split-debuginfo keeps the object files dsymutil needs
    # afterwards to build the .dSYM symbol bundles. A fixed minimum macOS version
    # keeps the binaries from needing the newest release.
    if [ -z "${SDKROOT:-}" ]; then
      SDKROOT="$(compgen -G "$CACHE/macos-sdk/MacOSX*.sdk" | head -n 1 || true)"
    fi
    [ -n "${SDKROOT:-}" ] && [ -d "$SDKROOT" ] || die "no macOS SDK: run ./install-deps --darwin (or set SDKROOT)"
    export SDKROOT MACOSX_DEPLOYMENT_TARGET=11.0
    export CARGO_SUBCMD=zigbuild CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO=unpacked
    DSYMUTIL="$(pick dsymutil-18 llvm-dsymutil-18 dsymutil)"; export DSYMUTIL
    STRIP="$(pick llvm-strip-18 llvm-strip)"; export STRIP ;;
  armv7-unknown-linux-gnueabihf)
    export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER=arm-linux-gnueabihf-gcc
    export CC_armv7_unknown_linux_gnueabihf=arm-linux-gnueabihf-gcc
    export OBJCOPY=arm-linux-gnueabihf-objcopy STRIP=arm-linux-gnueabihf-strip ;;
  x86_64-pc-windows-gnu)
    export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
    export CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc
    OBJCOPY="$(pick x86_64-w64-mingw32-objcopy objcopy)"; export OBJCOPY
    STRIP="$(pick x86_64-w64-mingw32-strip strip)"; export STRIP ;;
  i686-pc-windows-gnu)
    export CARGO_TARGET_I686_PC_WINDOWS_GNU_LINKER=i686-w64-mingw32-gcc
    export CC_i686_pc_windows_gnu=i686-w64-mingw32-gcc
    OBJCOPY="$(pick i686-w64-mingw32-objcopy objcopy)"; export OBJCOPY
    STRIP="$(pick i686-w64-mingw32-strip strip)"; export STRIP ;;
  aarch64-pc-windows-gnullvm)
    export CARGO_TARGET_AARCH64_PC_WINDOWS_GNULLVM_LINKER=aarch64-w64-mingw32-clang
    export CC_aarch64_pc_windows_gnullvm=aarch64-w64-mingw32-clang
    export AR_aarch64_pc_windows_gnullvm=llvm-ar
    OBJCOPY="$(pick llvm-objcopy aarch64-w64-mingw32-objcopy)"; export OBJCOPY
    STRIP="$(pick llvm-strip aarch64-w64-mingw32-strip)"; export STRIP ;;
esac

# ---- compile ------------------------------------------------------------------------------
echo "==> building $ARCHIVE (rust target: ${RT:-native})"

# the free tools + the standard library (porch cornmath kernels almanac granary pantry)
# in bin/ and bin/lib/
make cob_interp farmer popcorn_comp cob_crash stdlib ${TARGETARG[@]+"${TARGETARG[@]}"}

if [ "$FULL" = 1 ]; then
  # barn (raylib) needs a display stack on Linux, so only the full builds have it
  make stdlib-barn ${TARGETARG[@]+"${TARGETARG[@]}"}
  make embed ${TARGETARG[@]+"${TARGETARG[@]}"} EMBED_SUF="-$OS-$ARCH"
  cp bin/cob-*-embed-*.zip dist/
fi

cp "bin/cob_interp${EXE_SUF}"   "dist/cob${EXE_SUF}"
cp "bin/farmer${EXE_SUF}"       "dist/farmer${EXE_SUF}"
cp "bin/popcorn_comp${EXE_SUF}" "dist/popcorn_comp${EXE_SUF}"
# the crash reporter: cob launches it (from its own folder) when it crashes
cp "bin/cob_crash${EXE_SUF}"    "dist/cob_crash${EXE_SUF}"

# license-gated builds, only once the maintainer has committed the PUBLIC key
ENT="cob-enterprise-$OS-$ARCH"
if [ -f keys/drm_pubkeys.txt ]; then
  mkdir -p dist/enterprise
  make enterprise ${TARGETARG[@]+"${TARGETARG[@]}"}
  cp "bin/cob_interp_enterprise${EXE_SUF}"   "dist/enterprise/cob${EXE_SUF}"
  cp "bin/popcorn_comp_enterprise${EXE_SUF}" "dist/enterprise/popcorn_comp${EXE_SUF}"
  if [ "$FULL" = 1 ]; then
    make embed ${TARGETARG[@]+"${TARGETARG[@]}"} ENT_SUF=_enterprise EMBED_SUF="_enterprise-$OS-$ARCH"
    cp bin/cob-*-embed_enterprise-*.zip dist/
  fi
fi

# ---- debug symbols: their own archive, never inside the release zip -------------------------
[ -n "$(ls bin/symbols 2>/dev/null)" ] || die "no debug symbols were produced (bin/symbols is empty: objcopy/dsymutil missing?)"
pack_symbols() {  # pack_symbols <symbols dir> <archive name>
  local d="$1" name="$2"
  rm -rf "symstage/$name"; mkdir -p "symstage/$name"
  cp -R "$d"/. "symstage/$name/"
  {
    echo "Debug symbols for ${name%-symbols} (commit ${COMMIT})"
    echo "File names are the build outputs: cob_interp.* belongs to cob${EXE_SUF} in the release zip,"
    echo "the others keep their names (popcorn_comp, farmer, cob_crash, lib*/porch/... modules)."
    echo "Linux/Windows: <name>.debug (GNU debug files, matched by .gnu_debuglink); macOS: <name>.dSYM."
  } > "symstage/$name/SYMBOLS-README.txt"
  (cd symstage && mkzip "../dist/$name.zip" "$name")
}
pack_symbols bin/symbols "$ARCHIVE-symbols"
if [ -d bin/symbols-enterprise ]; then
  pack_symbols bin/symbols-enterprise "$ENT-symbols"
fi

# ---- bundle zig, so a downloaded Cob compiles with nothing else installed --------------------
# (COB_SKIP_ZIG=1 leaves it out, for quick local builds.)
rm -rf "staging/$ARCHIVE"; mkdir -p "staging/$ARCHIVE"
if [ "${COB_SKIP_ZIG:-0}" = 1 ]; then
  echo "==> COB_SKIP_ZIG=1: not bundling zig"
else
  ZIG_BASENAME="zig-${ZIG}-${ZIG_VERSION}"
  if [ "$ZIG_EXT" = "zip" ]; then ZIG_FILE="${ZIG_BASENAME}.zip"; else ZIG_FILE="${ZIG_BASENAME}.tar.xz"; fi
  echo "==> fetching https://ziglang.org/download/${ZIG_VERSION}/${ZIG_FILE}"
  curl -fsSL -o "$ZIG_FILE" "https://ziglang.org/download/${ZIG_VERSION}/${ZIG_FILE}"
  rm -rf zig_extracted; mkdir -p zig_extracted
  if [ "$ZIG_EXT" = "zip" ]; then unzip_to "$ZIG_FILE" zig_extracted; else tar xf "$ZIG_FILE" -C zig_extracted; fi
  mkdir -p "staging/$ARCHIVE/zig"
  mv "zig_extracted/${ZIG_BASENAME}"/* "staging/$ARCHIVE/zig/"
  rm -rf "$ZIG_FILE" zig_extracted
fi

# ---- the release package ----------------------------------------------------------------------
cp "dist/cob${EXE_SUF}" "dist/farmer${EXE_SUF}" "dist/popcorn_comp${EXE_SUF}" "staging/$ARCHIVE/"
cp dist/cob_crash* "staging/$ARCHIVE/"

# The standard library (shuck porch, cornmath, ...): one shared library per
# module plus its .cob wrapper, found in lib/ next to the binary.
cp -R bin/lib "staging/$ARCHIVE/lib"

if [ -d legal ]; then
  mkdir -p "staging/$ARCHIVE/legal"
  cp -R legal/* "staging/$ARCHIVE/legal/"
fi

# the docs, next to the program
mkdir -p "staging/$ARCHIVE/docs"
curl -fsSL -o "staging/$ARCHIVE/docs/index.html" "https://github.com/Cob-Software-Foundation/Cob-Docs/raw/refs/heads/main/index.html"

# the main repository licence(s)
find . -maxdepth 1 -iname "license*" -exec cp {} "staging/$ARCHIVE/" \;

(cd staging && mkzip "../dist/$ARCHIVE.zip" "$ARCHIVE")

# ---- the enterprise package (same files + the licence-gated programs) -------------------------
if [ -f keys/drm_pubkeys.txt ]; then
  rm -rf "staging/$ENT"; mkdir -p "staging/$ENT"
  cp -R "staging/$ARCHIVE"/. "staging/$ENT/"
  cp "dist/enterprise/cob${EXE_SUF}"          "staging/$ENT/cob${EXE_SUF}"
  cp "dist/enterprise/popcorn_comp${EXE_SUF}" "staging/$ENT/popcorn_comp${EXE_SUF}"
  {
    echo "Cob Enterprise build"
    echo "===================="
    echo "cob and popcorn_comp in this archive need a valid license: a cob.lic file, or an"
    echo "online activation key (the program asks for it the first time you run it)."
    echo "Put cob.lic next to the program, or set the COB_LICENSE environment variable."
    echo "No license? Use the free build: https://cob.pixel-pulse.dev/download.html"
  } > "staging/$ENT/ENTERPRISE-README.txt"
  (cd staging && mkzip "../dist/$ENT.zip" "$ENT")
fi

# ---- checksums (the release job merges the .hashfrag files) ------------------------------------
(
  cd dist
  hash_one() { sha256 "$1" > "$1.sha256"; sha256 "$1" > "$1.hashfrag"; }
  hash_one "$ARCHIVE.zip"
  hash_one "$ARCHIVE-symbols.zip"
  for f in cob-*-embed-"$OS-$ARCH".zip "$ENT.zip" cob-*-embed_enterprise-"$OS-$ARCH".zip; do
    [ -e "$f" ] && hash_one "$f"
  done
  true
)

echo "==> done: $ARCHIVE"
ls -la dist/
