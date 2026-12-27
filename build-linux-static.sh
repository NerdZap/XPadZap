#!/bin/sh
# Static Linux engine for the GUI (default) or a standalone CLI.
# Needs rustup and zig (pip install ziglang). Works from any build machine.
set -eu
arch=x86_64
features=${FEATURES:-}
usage() { echo "Usage: $0 [--cli [x86_64|aarch64]]" >&2; exit 2; }
if [ "$#" -gt 0 ]; then
    [ "$1" = --cli ] && [ "$#" -le 2 ] || usage
    arch=${2-x86_64}
    case "$arch" in x86_64|aarch64) ;; *) usage ;; esac
    case "$features" in
      "") mode=read-only ;;
      flash) mode=flash ;;
      *) echo "For the CLI, leave FEATURES unset or use FEATURES=flash" >&2; exit 2 ;;
    esac
    features="headless${features:+,$features}"
    # Keep the engine used by build-gui.sh separate from the headless build.
    export CARGO_TARGET_DIR=target/cli/build/$mode
fi
target=$arch-unknown-linux-musl
rustup target add "$target"
work=$(mktemp -d)
trap 'rm -f "$work/cc" "$work/ar"; rmdir "$work"' EXIT
export ZIG_TARGET="$arch-linux-musl"
cat > "$work/cc" <<'EOF'
#!/bin/sh
# cc-rs may pass a Rust target triple. Zig needs its own spelling.
for a do
  shift
  case "$a" in --target=*|-target=*) ;; *) set -- "$@" "$a" ;; esac
done
exec python3 -m ziglang cc -target "$ZIG_TARGET" "$@"
EOF
printf '#!/bin/sh\nexec python3 -m ziglang ar "$@"\n' > "$work/ar"
chmod +x "$work/cc" "$work/ar"
upper=$(printf %s "$target" | tr '[:lower:]-' '[:upper:]_')
RUSTFLAGS="-C link-self-contained=no" \
TARGET_CC="$work/cc" TARGET_AR="$work/ar" \
env "CARGO_TARGET_${upper}_LINKER=$work/cc" \
cargo build --locked --release --target "$target" ${features:+--features "$features"}
engine=${CARGO_TARGET_DIR:-target}/$target/release/xpadzap
if [ "$#" -eq 0 ]; then
    ls -l "$engine"
else
    out=target/cli/$arch/$mode
    mkdir -p "$out"
    cp "$engine" "$out/xpadzap-cli"
    (
        cd "$out"
        if command -v sha256sum >/dev/null; then sha256sum xpadzap-cli
        else shasum -a 256 xpadzap-cli; fi > SHA256SUMS
    )
    ls -l "$out/xpadzap-cli"
fi
