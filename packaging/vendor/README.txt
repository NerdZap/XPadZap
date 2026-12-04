Libraries taken from Debian 12 (bookworm) instead of the build machine, because the build machine's copies (Ubuntu 24.04)
need glibc 2.38 while these need 2.33 or less. All are from deb.debian.org.

libxcb-cursor.so.0       libxcb-cursor0_0.1.4-1_amd64.deb      sha256 a4b3c32dc008275ffcacccc1c77c030f01aad38e232e05d5ad116b76656c607c   (MIT, libxcb-cursor.COPYRIGHT)
libxkbcommon.so.0        libxkbcommon0_1.5.0-1_amd64.deb       sha256 e3fe045b9a33a101de1c5a912a4a10928db055c3f68930f47eccbb44d7c7d54e   (MIT, libxkbcommon.COPYRIGHT)
libxkbcommon-x11.so.0    libxkbcommon-x11-0_1.5.0-1_amd64.deb  sha256 9b34d760f0ca0f125419a6becc6492c489f0371953ef42caad3401199a497ff5   (same package family and licence)

libxkbcommon and libxkbcommon-x11 MUST be the same version and MUST be bundled together: the x11 part uses the other's internals.
(A bundled x11 part on top of a newer system libxkbcommon crashed on the Steam Deck: TEST-21 segfault in xkb_state_update_mask.)
Qt's X11 plugin needs libxcb-cursor and many systems do not install it, so the app carries its own.
