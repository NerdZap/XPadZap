#!/bin/sh
# Run after building both CLI variants. No hardware, firmware, systemd or sudo needed.
set -eu
dir=${1:-target/cli/x86_64}
ro=$dir/read-only/xpadzap-cli
rw=$dir/flash/xpadzap-cli
work=$(mktemp -d)
trap 'rm -f "$work/systemd-inhibit" "$work/called" "$work/out"; rmdir "$work"' EXIT
export XPZ_TEST_DIR="$work"
cat > "$work/systemd-inhibit" <<'EOF'
#!/bin/sh
echo "$@" > "$XPZ_TEST_DIR/called"
[ "${DENY:-0}" = 0 ] || exit 1
exec /bin/cat
EOF
chmod +x "$work/systemd-inhibit"
export PATH="$work:$PATH"
fail() { echo "$*" >&2; exit 1; }
reject() {
    if "$@" > "$work/out" 2>&1; then fail "unexpected success: $*"; fi
}
"$ro" --help > "$work/out"
grep -q 'Read-only build' "$work/out"
"$rw" --help > "$work/out"
grep -q 'Firmware writing enabled' "$work/out"
reject "$ro" flash "$work/missing" --expect 1.2.3
grep -q 'cannot write firmware' "$work/out"
reject "$rw" flash "$work/missing" --expect 1.2.3 --dry-run
grep -q 'could not read the file' "$work/out"
reject "$rw" flash "$work/missing" --expect --dry-run --expect 1.2.3
grep -q 'needs a version' "$work/out"
reject "$rw" flash "$work/missing" --expect 1.2.3 --expect 1.2.4
grep -q 'repeated argument' "$work/out"
[ ! -e "$work/called" ] || fail "unexpected sleep lock"
DENY=1 reject "$rw" flash "$work/missing" --expect 1.2.3
grep -q 'Could not block sleep' "$work/out"
grep -q -- '--what=sleep:idle --mode=block' "$work/called"
"$rw" check-sleep
reject "$rw" flash "$work/missing" --expect 1.2.3
grep -q 'could not read the file' "$work/out"
echo "CLI checks passed"
