#!/bin/sh
# Installs the player for the current user, no root needed: the program, its icon, and an entry in the applications menu that
# also puts it under "Open with". --uninstall takes all of that back; the settings stay.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
data=${XDG_DATA_HOME:-$HOME/.local/share}
settings=${XDG_CONFIG_HOME:-$HOME/.config}/mvp
program=$HOME/.local/bin/mvp
icon=$data/icons/hicolor/scalable/apps/mvp.svg
entry=$data/applications/mvp.desktop

# keep in step with shell::TYPES
types='video/mp4;video/x-matroska;video/quicktime;video/x-msvideo;video/vnd.avi;video/webm;video/x-m4v;video/x-ms-wmv;video/x-flv;video/mpeg;video/mp2t;video/3gpp;video/ogg;video/x-ogm+ogg;'

has() { command -v "$1" >/dev/null 2>&1; }
fail() { echo "$1" >&2; exit 1; }

# desktops look for new entries themselves, but some only after a while
refresh() {
    if has update-desktop-database; then update-desktop-database -q "$data/applications" || true; fi
    if has gtk-update-icon-cache; then gtk-update-icon-cache -qtf "$data/icons/hicolor" 2>/dev/null || true; fi
}

# never half a file, and one that is running can be replaced
put() {
    mkdir -p "$(dirname "$2")"
    { cp "$1" "$2.new" && chmod "$3" "$2.new" && mv -f "$2.new" "$2"; } || { rm -f "$2.new"; exit 1; }
}

how() {
    case " $(. /etc/os-release 2>/dev/null && echo "${ID:-} ${ID_LIKE:-}") " in
        *' debian '* | *' ubuntu '*) echo 'Run: sudo apt install libmpv2 ffmpeg xdg-utils' ;;
        *' fedora '*) echo 'Turn On RPM Fusion (rpmfusion.org/Configuration), Then Run: sudo dnf install --allowerasing mpv-libs ffmpeg xdg-utils' ;;
        *' arch '*) echo 'Run: sudo pacman -S --needed mpv ffmpeg xdg-utils' ;;
        *' suse '* | *' opensuse '*) echo 'Run: sudo zypper install libmpv2 xdg-utils opi && opi codecs' ;;
        *) echo 'Needed: libmpv 2, FFmpeg And xdg-utils' ;;
    esac
}

[ "$(id -u)" != 0 ] || fail 'Run Without Sudo'

case ${1:-} in
    '') ;;
    --uninstall)
        rm -f "$program" "$icon" "$entry"
        refresh
        echo "Removed, Settings Stay In $settings"
        exit ;;
    *) fail 'Usage: install.sh [--uninstall]' ;;
esac

# beside this script in the download, two folders away in the repository
from=$here/mvp
[ -f "$from" ] || from=$here/../target/release/mvp
[ -f "$from" ] || fail 'MVP Not Found, Build It First: cargo build --release -p player'

# nothing has changed yet when one of these ends it. The player shows them too, when it updates itself
missing=$(LC_ALL=C ldd "$from" 2>&1) || fail 'Not For This System'
case $missing in
    *GLIBC_*'not found'*) fail 'Linux Too Old: Ubuntu 24.04 Or Newer Needed' ;;
    *'not found'*) fail "Missing: $(echo "$missing" | sed -n 's/^[[:space:]]*\([^ ]*\) => not found.*/\1/p' | sort -u | tr '\n' ' ')
$(how)" ;;
esac

put "$from" "$program" 755
put "$here/mvp.svg" "$icon" 644
# In quotes only where the path needs them: outside the big desktops xdg-open takes them for a part of the name. Within them
# four signs mean something.
case $program in
    *[!A-Za-z0-9/._-]*) run=\"$(printf %s "$program" | sed 's/[\\"`$]/\\\\&/g; s/%/%%/g')\" ;;
    *) run=$program ;;
esac
new=$(mktemp)
cat > "$new" <<END
[Desktop Entry]
Type=Application
Name=MVP
GenericName=Video Player
Exec=$run %f
Icon=mvp
Categories=AudioVideo;Video;Player;
MimeType=$types
StartupNotify=false
StartupWMClass=mvp
END
put "$new" "$entry" 644
rm -f "$new"
# the old names go now that the new ones are there, and the default follows
if has xdg-mime && [ "$(xdg-mime query default video/mp4 2>/dev/null)" = mvp-next.desktop ]; then
    (IFS=';'; xdg-mime default mvp.desktop $types) || true
fi
rm -f "$HOME/.local/bin/mvp-next" "$data/icons/hicolor/scalable/apps/mvp-next.svg" "$data/applications/mvp-next.desktop"
refresh

echo 'Installed'
if ! has ffmpeg || ! has ffprobe; then echo "FFmpeg Missing, Needed For Cutting And Sharing: $(how)"; fi
