#!/usr/bin/env bash
# The libraries an .rpm needs, for cargo-generate-rpm (build-packages.sh passes it as
# --auto-req). Reads the package's file paths, one per line, and prints one requirement
# per line, the way rpm's own dependency generator (elfdeps) writes them:
#   libgtk-4.so.1()(64bit)           a library the program links to
#   libc.so.6(GLIBC_2.39)(64bit)     a symbol version it needs from that library
#
# Only the libraries the program itself names (ELF "NEEDED") count. cargo-generate-rpm's
# own method asks ldd, which also lists every library underneath, by the names of the
# system the package was built on (Ubuntu's libjpeg.so.8, libbz2.so.1.0): Fedora and
# openSUSE ship those under other names and refused the package.
#
# The symbol versions carry the minimum glibc (2.39, from the Ubuntu 24.04 build), so an
# older system refuses the package instead of installing a program that cannot start.

set -euo pipefail
export LC_ALL=C

while IFS= read -r file; do
    [[ -f $file ]] || continue
    # ELF files only: they start with 0x7f "ELF".
    [[ $(head -c 4 "$file" | od -An -c | tr -d ' ') == '177ELF' ]] || continue
    readelf --dynamic "$file" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1()(64bit)/p'
    # Version needs: "File: libc.so.6" lines, each followed by its "Name: GLIBC_2.34" ones.
    readelf --version-info --wide "$file" | awk '
        /\.gnu\.version_r/ { needs = 1; next }
        /^Version/ { needs = 0 }
        needs && /File:/ { for (i = 1; i <= NF; i++) if ($i == "File:") library = $(i + 1) }
        needs && /Name:/ { for (i = 1; i <= NF; i++) if ($i == "Name:") print library "(" $(i + 1) ")(64bit)" }'
done | sort -u
