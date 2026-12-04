#!/bin/sh
# Builds a fully static Linux binary (no glibc, no libusb, no OpenSSL): runs on any x86_64 distribution.
# Needs: rust (with the musl target) and zig (pip install ziglang). Works from any build machine.
set -e
rustup target add x86_64-unknown-linux-musl
cat > /tmp/xpadzap-cc.sh <<'EOF'
#!/bin/sh
args=""
for a in "$@"; do
  case "$a" in --target=*|-target=*) ;; *) args="$args '$(printf %s "$a" | sed "s/'/'\\\\''/g")'" ;; esac
done
eval exec python3 -m ziglang cc -target x86_64-linux-musl $args
EOF
printf '#!/bin/sh\nexec python3 -m ziglang ar "$@"\n' > /tmp/xpadzap-ar.sh
chmod +x /tmp/xpadzap-cc.sh /tmp/xpadzap-ar.sh
RUSTFLAGS="-C link-self-contained=no" \
CC_x86_64_unknown_linux_musl=/tmp/xpadzap-cc.sh AR_x86_64_unknown_linux_musl=/tmp/xpadzap-ar.sh \
CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=/tmp/xpadzap-cc.sh \
cargo build --release --target x86_64-unknown-linux-musl ${FEATURES:+--features $FEATURES}
ls -l target/x86_64-unknown-linux-musl/release/xpadzap
