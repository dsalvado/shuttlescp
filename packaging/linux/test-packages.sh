#!/usr/bin/env bash
# Install the .deb and .rpm packages on clean systems and check that they work.
#
# For each system, in a fresh container, as a user would:
#   1. install the package with the system's package manager, which must fetch GTK 4 and
#      the other libraries itself (the images have no GTK);
#   2. check the files are in place and that the program finds every library;
#   3. start it on a virtual X display and wait for its window. A home-folder launcher
#      entry left by a deleted AppImage is put there first: the packaged app must remove
#      it, and must not write its own (the package installs one for everyone);
#   4. remove the package again.
# On a system whose GTK is older than 4.12 the install must be refused instead.
#
# Usage: packaging/linux/test-packages.sh [system...]
#   system   any of the names below (default: all of them)
#   Uses dist/ShuttleSCP-<version>-amd64.deb and -x86_64.rpm (build-packages.sh).

set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -n 1)
DEB="$ROOT/dist/ShuttleSCP-$VERSION-amd64.deb"
RPM="$ROOT/dist/ShuttleSCP-$VERSION-x86_64.rpm"
WAIT_SECONDS=30

# name -> image, package, and whether it must install ("works") or be refused.
declare -A IMAGE=(
    [ubuntu-24.04]=ubuntu:24.04 [debian-13]=debian:13 [ubuntu-22.04]=ubuntu:22.04
    [fedora]=fedora:latest [opensuse]=opensuse/tumbleweed:latest
)
declare -A EXPECT=(
    [ubuntu-24.04]=works [debian-13]=works [ubuntu-22.04]=refused
    [fedora]=works [opensuse]=works
)
ORDER=(ubuntu-24.04 debian-13 fedora opensuse ubuntu-22.04)

# Per package manager: install the display tools, install the package, remove it.
apt_steps='
    export DEBIAN_FRONTEND=noninteractive
    tools() { apt-get update -qq && apt-get install -qq -y --no-install-recommends xvfb x11-utils >/dev/null; }
    add() { apt-get install -y --no-install-recommends "$1"; }
    has_gtk() { dpkg -s libgtk-4-1 >/dev/null 2>&1; }
    drop() { apt-get remove -y shuttlescp >/dev/null; }'
# Fedora's container lacks the OpenGL ES library GTK's renderer loads, which every Fedora
# desktop has (the other images get it with their display tools).
dnf_steps='
    tools() { dnf install -y -q xorg-x11-server-Xvfb xwininfo libglvnd-gles >/dev/null; }
    add() { dnf install -y "$1"; }
    has_gtk() { rpm -q gtk4 >/dev/null 2>&1; }
    drop() { dnf remove -y -q shuttlescp >/dev/null; }'
zypper_steps='
    tools() { zypper -n -q install xorg-x11-server-Xvfb xwininfo >/dev/null; }
    add() { zypper -n install --allow-unsigned-rpm "$1"; }
    has_gtk() { rpm -q libgtk-4-1 >/dev/null 2>&1; }
    drop() { zypper -n -q remove shuttlescp >/dev/null; }'

# What runs inside each container; $PACKAGE and $EXPECT come from docker run -e.
check='
    set -uo pipefail
    fail() { echo "  FAIL  $*"; exit 1; }
    ok() { echo "  ok    $*"; }
    has_gtk && fail "the clean image already has GTK 4"
    tools || fail "cannot install the display tools"

    if [[ $EXPECT == refused ]]; then
        if add "$PACKAGE" >/tmp/install.log 2>&1; then fail "the package installed"; fi
        grep -q "libgtk-4-1" /tmp/install.log || { tail -n 15 /tmp/install.log; fail "refused, but not for GTK"; }
        ok "refused: $(grep -m1 -o "Depends: libgtk-4-1[^ ]* ([^)]*)" /tmp/install.log || echo "GTK 4 too old")"
        exit 0
    fi

    add "$PACKAGE" >/tmp/install.log 2>&1 || { tail -n 20 /tmp/install.log; fail "the install failed"; }
    has_gtk || fail "GTK 4 was not installed with the package"
    ok "installed, with GTK 4 fetched by the package manager"
    for file in /usr/bin/shuttlescp /usr/share/applications/io.github.dsalvado.ShuttleSCP.desktop \
        /usr/share/icons/hicolor/scalable/apps/io.github.dsalvado.ShuttleSCP.svg \
        /usr/share/metainfo/io.github.dsalvado.ShuttleSCP.metainfo.xml /usr/share/shuttlescp/help/index.html; do
        [[ -f $file ]] || fail "missing $file"
    done
    ok "files in place"
    missing=$(ldd /usr/bin/shuttlescp | grep "not found")
    [[ -z $missing ]] || fail "libraries not found: $missing"
    ok "every library found"

    export HOME=/home/test
    entry=$HOME/.local/share/applications/io.github.dsalvado.ShuttleSCP.desktop
    mkdir -p "$(dirname "$entry")"
    printf "[Desktop Entry]\nType=Application\nName=ShuttleSCP\nExec=\"%s\"\n" "$HOME/Gone.AppImage" >"$entry"
    Xvfb :99 -screen 0 1280x800x24 >/dev/null 2>&1 &
    export DISPLAY=:99
    sleep 1
    LANG=C LC_ALL=C /usr/bin/shuttlescp >/tmp/app.log 2>&1 &
    app=$!
    for _ in $(seq 1 '"$WAIT_SECONDS"'); do
        if xwininfo -root -tree 2>/dev/null | grep -q "\"ShuttleSCP\""; then
            ok "the ShuttleSCP window appeared"
            sleep 1
            kill $app 2>/dev/null
            [[ -e $entry ]] && fail "the stale launcher entry was not removed"
            [[ -e $HOME/.local/share/icons/hicolor/scalable/apps/io.github.dsalvado.ShuttleSCP.svg ]] \
                && fail "it wrote an icon into the home folder"
            ok "stale home-folder entry removed, nothing written there"
            drop || fail "the package could not be removed"
            [[ -e /usr/bin/shuttlescp ]] && fail "/usr/bin/shuttlescp is still there"
            ok "removed"
            exit 0
        fi
        kill -0 $app 2>/dev/null || { tail -n 20 /tmp/app.log; fail "ShuttleSCP exited"; }
        sleep 1
    done
    tail -n 20 /tmp/app.log
    fail "no ShuttleSCP window after '"$WAIT_SECONDS"' seconds"
'

systems=("$@")
[[ ${#systems[@]} -gt 0 ]] || systems=("${ORDER[@]}")
failed=()
for name in "${systems[@]}"; do
    image=${IMAGE[$name]:?unknown system $name (one of: ${ORDER[*]})}
    case $image in
        ubuntu:* | debian:*) package=$DEB steps=$apt_steps ;;
        fedora:*) package=$RPM steps=$dnf_steps ;;
        opensuse/*) package=$RPM steps=$zypper_steps ;;
    esac
    [[ -f $package ]] || { echo "error: $package not found (run build-packages.sh)" >&2; exit 1; }
    echo "==> $name ($image): $(basename "$package") should be ${EXPECT[$name]/works/installed}"
    docker pull -q "$image" >/dev/null
    if ! docker run --rm -e EXPECT="${EXPECT[$name]}" -e PACKAGE="/pkg/$(basename "$package")" \
        -v "$package:/pkg/$(basename "$package"):ro" "$image" bash -c "$steps$check"; then
        failed+=("$name")
    fi
done

if [[ ${#failed[@]} -gt 0 ]]; then
    echo "==> FAILED on: ${failed[*]}"
    exit 1
fi
echo "==> All passed: ${systems[*]}"
