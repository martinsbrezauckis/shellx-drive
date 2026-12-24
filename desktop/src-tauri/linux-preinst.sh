#!/bin/sh
# The 0.1.15 app installs an update with `dpkg -i`, which unpacks a package before it looks at
# Depends. Without this check a too old system would lose its working version.
set -e

case "$1" in
    install | upgrade)
        glibc=$(getconf GNU_LIBC_VERSION 2>/dev/null || true)
        glibc=${glibc##* }
        # A version that cannot be read is refused too: only "new enough" may replace the working version.
        case "$glibc" in [0-9]*) ;; *) glibc=0 ;; esac
        if ! dpkg --compare-versions "$glibc" ge 2.39; then
            [ "$glibc" != 0 ] || glibc="an unknown version"
            echo "ShellX Drive Desktop needs Ubuntu 24.04, Debian 13 or newer (glibc 2.39; this system has $glibc)." >&2
            echo "Nothing was changed. Version 0.1.15 stays available on the releases page." >&2
            exit 1
        fi
        ;;
esac
exit 0
