#!/usr/bin/env bash
# Build ShuttleSCP as Linux system packages:
#   dist/ShuttleSCP-<version>-amd64.deb     (Debian, Ubuntu and their derivatives)
#   dist/ShuttleSCP-<version>-x86_64.rpm    (Fedora, openSUSE)
#
# Unlike the AppImage, a package carries only ShuttleSCP's own files and uses the
# system's GTK. The libraries it needs are read from the built program: cargo-deb
# ("$auto", through Debian's dpkg-shlibdeps) and rpm-find-requires.sh write them
# as the package's dependencies, so `apt install ./file.deb` or `dnf install ./file.rpm`
# fetch GTK 4 when it is missing, and refuse a system whose GTK is older than 4.12.
# Which files go where is set in crates/shuttlescp-gtk/Cargo.toml
# ([package.metadata.deb] and [package.metadata.generate-rpm]).
#
# The program is built here, on Ubuntu 24.04 in the release workflow (glibc 2.39), so
# both packages need glibc 2.39 or newer: Ubuntu 24.04, Debian 13, Fedora 40, openSUSE
# Tumbleweed and later. Older systems use the AppImage.
# packaging/linux/test-packages.sh installs both packages on clean systems.
#
# Needs: cargo install cargo-deb cargo-generate-rpm
#
# Usage: packaging/linux/build-packages.sh
#   SKIP_BUILD=1   use the existing target/release/shuttlescp instead of building it

set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
DIST="$ROOT/dist"
CRATE="$ROOT/crates/shuttlescp-gtk"

# The version, from the workspace's Cargo.toml (the one place it is set).
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -n 1)
DEB="$DIST/ShuttleSCP-$VERSION-amd64.deb"
RPM="$DIST/ShuttleSCP-$VERSION-x86_64.rpm"
echo "==> Building ShuttleSCP $VERSION as .deb and .rpm packages"

# 1. The program, optimised. --locked builds exactly the dependency versions in
#    Cargo.lock, as tested.
if [[ -z "${SKIP_BUILD:-}" ]]; then
    (cd "$ROOT" && cargo build --release --locked -p shuttlescp)
fi
BINARY="$ROOT/target/release/shuttlescp"
[[ -x "$BINARY" ]] || { echo "error: $BINARY not found" >&2; exit 1; }

# 2. The packages, from that program. Both tools write under target/; the files are
#    then given the release's names (the tools' own names differ from each other).
mkdir -p "$DIST"
rm -f "$DEB" "$RPM"
(cd "$ROOT" && cargo deb --locked -p shuttlescp --no-build --output "$DEB")
#    The .rpm's dependencies come from rpm-find-requires.sh, not the tool's own method
#    (see that script for why).
(cd "$ROOT" && cargo generate-rpm -p "$CRATE" --output "$RPM" \
    --auto-req "$ROOT/packaging/linux/rpm-find-requires.sh")

for package in "$DEB" "$RPM"; do
    [[ -f "$package" ]] || { echo "error: $package was not made" >&2; exit 1; }
    echo "==> Made $package ($(du -h "$package" | cut -f1))"
done
