# XPadZap

Xbox controller firmware tool by [NerdZap](https://nerdzap.com). Linux first (Steam Deck / SteamOS included), macOS later.

**Status: Alpha (v0.1.1).** Written and tested by one person on his own controllers; see TESTED.md for exactly what has been done on real hardware.

## Layout
- `src/`: the Rust engine (`xpadzap-core` in the app). `api.rs` (commands the app uses), `proto.rs` (update protocol and read-only probe), `link.rs` / `usb.rs` (USB), `image.rs` (firmware file format and checks), `known.rs` (models and what is allowed for each), `catalogue.rs` (Microsoft's file list), `pad.rs` (controller tester), `gip.rs` (framing).
- `app/main.py`: the PyQt6 window; it runs the engine and reads its JSON lines.
- `packaging/70-xpadzap.rules`: USB permissions for the supported controllers only. The same text is built into `app/main.py` (`UDEV_RULE_BODY`, installed by the window's setup button); `tests/gui/test_compat.py` fails if the two differ.
- `packaging/vendor/`: the one library taken from an older system (libxcb-cursor); see its README.
- `packaging/check-glibc-floor.sh`: build gate; fails when anything in the app needs a newer glibc / C++ runtime than the stated minimum.
- `tests/golden`: packet captures the protocol tests replay.

## Engine commands the app uses
    xpadzap status            connected controllers, what each can install, what is already downloaded
    xpadzap version           exact firmware version read from the controller (read-only; the controller restarts afterwards)
    xpadzap download <file>   one firmware file, JSON progress, verified against the hash in its name
    xpadzap manual <file.bin> is this file usable for the connected controller
    xpadzap flash <file.bin> --expect A.B.C   write (test builds only)
    xpadzap pad [pid]         controller tester (JSON in/out)

## Building
Test build (writing firmware compiled in): `FEATURES=flash ./build-linux-static.sh && ./build-gui.sh`. Check before packaging:
`target/x86_64-unknown-linux-musl/release/xpadzap status` must show `"flash_enabled":true`.
Without `FEATURES=flash` the engine cannot write firmware and the app says so.
`build-gui.sh` builds the one-file app from `app/xpadzap-gui.spec`, which leaves out the libraries every desktop already has and uses the vendored libxcb-cursor, then runs the gate: the minimum is glibc 2.34 (what the PyQt6 wheel itself needs). If the gate fails, a library from the build machine slipped in: check `app/dist/bundle-binaries.txt`.
Libraries from `packaging/vendor/` are old Debian builds; `libxkbcommon` and `libxkbcommon-x11` are a matched pair and must both be bundled (the gate checks this). A bundled x11 part on a newer system libxkbcommon crashed on the Steam Deck (TEST-21).
Testing on other systems without other machines: debootstrap a minimal Debian 12 / 13 root (`debootstrap --variant=minbase` plus xvfb, xauth and Qt's usual X libraries, but NOT libxcb-cursor0), mount /proc and /dev into it, run the app with `xvfb-run` inside `chroot`, and check `startup.log` and that it is still running after 14 s (exit 124 from `timeout`). To imitate a rolling distro, drop a newer `libxkbcommon.so.0` (e.g. 1.13) into the root: the old TEST-21 build segfaults there, the fixed one starts.
Tests: `env -u HTTPS_PROXY -u HTTP_PROXY -u https_proxy -u http_proxy cargo test --features flash` (the engine honours proxy settings, so a proxy in your shell would send the local test servers through it); window tests: `QT_QPA_PLATFORM=offscreen python3 tests/gui/test_window.py` and `.../test_compat.py`. Needs rust, the musl target and `pip install ziglang`; the app needs `pip install PyQt6 pyinstaller`.
Run the window from source: `python3 app/main.py` (finds `target/debug/xpadzap`, or set `XPADZAP_CORE`).

## Standalone Linux CLI

[HEADLESS.md](HEADLESS.md) covers building and running the CLI. The `headless` feature adds the sleep lock independently of `flash`. The GUI manages its own lock. On Linux, run the engine tests above with `--features headless,flash` as well. After building both CLI variants, run `tests/cli.sh` (on ARM64, `tests/cli.sh target/cli/aarch64`). It uses a fake sleep helper and a missing file, so no controller is needed.

## Versions
One number: `APP_VERSION` in `app/main.py` must equal `version` in `Cargo.toml` (`build-gui.sh` stops if they differ). The window title and About both show `v<number> (<APP_STAGE>)`.

## Notes on the container format
256+-byte header (`rdhm`), a table of stages (address, length, version), then the raw stage data (every stage must start after the table). See `src/image.rs`.
Flash protocol (decoded from captures): per 4 KB block the host sends the target address; the device answers with the SHA-1 of what it already holds and the host skips blocks that already match; stages are written in order with a commit and a restart between them.
