# ShellX Drive: stop with a readable message on a system that is too old for this build.
# Without it the program fails to load and a start from the desktop shows nothing.
# Sourced by the AppImage start script (bash, set -e) before any bundled library is used.
drive_minimum_glibc=2.39
drive_glibc=$(getconf GNU_LIBC_VERSION 2>/dev/null || true)
drive_glibc=${drive_glibc##* }
if [ -n "$drive_glibc" ] && [ "$(printf '%s\n' "$drive_minimum_glibc" "$drive_glibc" | sort -V | head -n 1)" != "$drive_minimum_glibc" ]; then
    drive_message="This version of ShellX Drive needs Ubuntu 24.04, Debian 13 or newer (glibc $drive_minimum_glibc; this computer has $drive_glibc), so it cannot start here.

Version 0.1.15 stays available on the releases page. Download it again and do not install the update on this computer:
https://github.com/martinsbrezauckis/shellx-drive/releases"
    printf '%s\n' "$drive_message" >&2
    if command -v zenity >/dev/null 2>&1; then
        zenity --error --width=480 --title="ShellX Drive" --text="$drive_message" || true
    elif command -v kdialog >/dev/null 2>&1; then
        kdialog --title "ShellX Drive" --error "$drive_message" || true
    elif command -v notify-send >/dev/null 2>&1; then
        notify-send --urgency=critical "ShellX Drive cannot start" "$drive_message" || true
    elif command -v xmessage >/dev/null 2>&1; then
        xmessage -center "$drive_message" || true
    fi
    exit 1
fi
unset drive_minimum_glibc drive_glibc
