#!/bin/bash
# Makes target/release/MVP-macOS-arm64.dmg: MVP.app with the player, libmpv, ffmpeg and every library they need, and a way to
# Applications beside it. What isn't ours comes from Homebrew: brew install mpv ffmpeg-full
# Written for the bash a Mac comes with, which is 3.2: it can't read a `case` or a text of several lines inside $( ).
set -euo pipefail

fail() { echo "$1" >&2; exit 1; }

[ "$(uname -s) $(uname -m)" = 'Darwin arm64' ] || fail 'Needs a Mac with Apple silicon'
next=$(cd "$(dirname "$0")/.." && pwd)
release=${CARGO_TARGET_DIR:-$next/target}/release
brew=$(cd "$(brew --prefix)" && pwd -P)
# Homebrew's usual ffmpeg has neither zscale nor libplacebo, which CTT Upscale is made of
full=$brew/opt/ffmpeg-full
libmpv=$brew/opt/mpv/lib/libmpv.2.dylib
for need in "$libmpv" "$full/bin/ffmpeg" "$full/bin/ffprobe"; do
    [ -f "$need" ] || fail "Missing: $need. Run: brew install mpv ffmpeg-full"
done
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cd "$next"
cargo build --release -p player
cargo run --release -p player --example icon -- "$work/MVP.iconset"

app=$release/MVP.app
inside=$app/Contents
libraries=$inside/Frameworks
# from a program, and from another library
from_program=@executable_path/../Frameworks
from_library=@loader_path

rm -rf "$app"
mkdir -p "$inside/MacOS" "$libraries" "$inside/Resources/vulkan/icd.d" "$inside/Resources/Licences"
iconutil -c icns -o "$inside/Resources/MVP.icns" "$work/MVP.iconset"
cp "$release/mvp" "$inside/MacOS/MVP"
cp "$full/bin/ffmpeg" "$full/bin/ffprobe" "$inside/MacOS/"

# What to call a library
own_name() { otool -D "$1" | sed 1d; }

# The libraries a file is linked with, by the names it has for them
references() {
    local own
    # a program has none
    own=$(own_name "$1")
    otool -L "$1" | sed -n -E 's/^[[:space:]]+(.*) \(compatibility version .*$/\1/p' | own=$own awk '$0 != ENVIRON["own"]'
}

# The folders in which it looks for those that begin with @rpath
rpaths() {
    otool -l "$1" | awk '$1 == "cmd" { here = ($2 == "LC_RPATH") } here && $1 == "path" { sub(/^ *path /, ""); sub(/ \(offset [0-9]+\)$/, ""); print }'
}

# The oldest macOS it runs on
oldest() {
    otool -l "$1" | awk '$1 == "cmd" { kind = $2 } kind == "LC_BUILD_VERSION" && $1 == "minos" || kind == "LC_VERSION_MIN_MACOSX" && $1 == "version" { print $2 }'
}

# These warn of the signature with every change. It is made anew at the end
quietly() { "$@" 2>"$work/said" || { cat "$work/said" >&2; exit 1; }; }

# The file that $1, as Homebrew has it, means by $2
meant() {
    local folder where path
    folder=$(dirname "$1")
    case $2 in
        @loader_path/* | @executable_path/*) path=$folder/${2#*/} ;;
        @rpath/*)
            # its own folder and Homebrew's come last, for a folder that only the machine had which built it
            while IFS= read -r where; do
                path=${where/#@loader_path/$folder}/${2#@rpath/}
                [ ! -f "$path" ] || break
            done < <(rpaths "$1"; echo "$folder"; echo "$brew/lib") ;;
        *) path=$2 ;;
    esac
    [ -f "$path" ] || fail "$1 needs $2, which isn't there"
    realpath "$path"
}

# What is in Frameworks by now, and where each came from
count=0
names=()
sources=()

# Puts the library $1 there, once, and leaves its name in `added`. $2 is for one that is opened by another name than its own
add() {
    local source name i
    source=$1
    case $source in
        # libmpv is linked with the usual ffmpeg. One set of its libraries is enough, and the other can do more
        "$brew"/Cellar/ffmpeg/*)
            source=$full/lib/$(basename "$(own_name "$1")")
            [ -f "$source" ] || fail "mpv wants an ffmpeg of another version than ffmpeg-full: $(basename "$1")"
            source=$(realpath "$source") ;;
    esac
    name=${2:-$(basename "$(own_name "$source")")}
    [ "$name" ] || name=$(basename "$source")
    added=$name
    i=0
    while [ "$i" -lt "$count" ]; do
        if [ "${names[i]}" = "$name" ]; then
            [ "${sources[i]}" = "$source" ] || fail "Two libraries are called $name: ${sources[i]} and $source"
            return
        fi
        i=$((i + 1))
    done
    names[count]=$name
    sources[count]=$source
    count=$((count + 1))
    cp "$source" "$libraries/$name"
}

# Has $1 in the bundle look there for its libraries. $2 is where it came from, $3 its way to them
relink() {
    local want path change
    chmod u+w "$1"
    change=(install_name_tool)
    while IFS= read -r want; do
        case $want in
            '' | /usr/lib/* | /System/*) continue ;;
            # libmpv is partly in Swift, whose libraries are the system's as well, though there is no file to be found
            @rpath/libswift*)
                change+=(-change "$want" "/usr/lib/swift/${want#@rpath/}")
                continue ;;
        esac
        path=$(meant "$2" "$want")
        add "$path"
        change+=(-change "$want" "$3/$added")
    done < <(references "$1")
    [ "${#change[@]}" -eq 1 ] || quietly "${change[@]}" "$1"
    # one at a time: some have the same one twice
    while path=$(rpaths "$1" | sed -n 1p) && [ "$path" ]; do
        quietly install_name_tool -delete_rpath "$path" "$1"
    done
}

relink "$inside/MacOS/MVP" "$release/mvp" "$from_program"
relink "$inside/MacOS/ffmpeg" "$(realpath "$full/bin/ffmpeg")" "$from_program"
relink "$inside/MacOS/ffprobe" "$(realpath "$full/bin/ffprobe")" "$from_program"
# this goes on for as long as they bring others along
at=0
while [ "$at" -lt "$count" ]; do
    name=${names[at]}
    relink "$libraries/$name" "${sources[at]}" "$from_library"
    quietly install_name_tool -id "$from_library/$name" "$libraries/$name"
    case $name in
        # these two open another one by its name once they run. Without SDL 3 even ffmpeg -version would end at once
        libSDL2-*) add "$(realpath "$brew/opt/sdl3/lib/libSDL3.dylib")" libSDL3.dylib ;;
        libvulkan.*) add "$(realpath "$brew/opt/molten-vk/lib/libMoltenVK.dylib")" libMoltenVK.dylib ;;
    esac
    at=$((at + 1))
done

# where Vulkan looks for its drivers in a bundle: CTT Upscale has a shader that wants it
sed -E 's|("library_path"[[:space:]]*:[[:space:]]*")[^"]*"|\1../../../Frameworks/libMoltenVK.dylib"|' \
    "$brew/opt/molten-vk/etc/vulkan/icd.d/MoltenVK_icd.json" > "$inside/Resources/vulkan/icd.d/MoltenVK_icd.json"
grep -q '"../../../Frameworks/libMoltenVK.dylib"' "$inside/Resources/vulkan/icd.d/MoltenVK_icd.json" || fail 'The file for the Vulkan driver looks different now'

# The licences of what is in here, and where its source is
cp scripts/licences.txt "$inside/Resources/Licences/licences.txt"
formulas=$(printf '%s\n' "${sources[@]}" | sed -n -E "s|^$brew/Cellar/([^/]+)/.*|\1|p" | sort -u)
for formula in $formulas; do
    mkdir "$inside/Resources/Licences/$formula"
    find "$(realpath "$brew/opt/$formula")" -maxdepth 1 -type f \( -iname 'licen[cs]e*' -o -iname 'copying*' -o -iname 'copyright*' -o -iname 'notice*' \) \
        -exec cp {} "$inside/Resources/Licences/$formula/" \;
    # some have none in the package
    rmdir "$inside/Resources/Licences/$formula" 2>/dev/null || true
done
# shellcheck disable=SC2086 # one word for each
brew info --json=v2 --formula $formulas |
    jq -r '.formulae[] | "\(.name) \(.installed[0].version // .versions.stable)\n  \(.license)\n  \(.homepage)\n  \(.urls.stable.url)\n"' \
        > "$inside/Resources/Licences/Libraries.txt"

# Homebrew builds for a version as a whole, 15 for one. A library that wasn't told so names the very machine it was built on, 15.8.2
system=$(for file in "$inside"/MacOS/* "$libraries"/*; do oldest "$file"; done | sort -n | tail -n 1)
version=$(awk -F '"' '/^version/ { print $2; exit }' player/Cargo.toml)
[ "$system" ] && [ "$version" ] || fail 'No version found'
system=${system%%.*}.0

# What a Mac may not have a name for yet: its type, the end of its name, and in words
imported() {
    while read -r type ending words; do
        cat <<TYPE
        <dict>
            <key>UTTypeIdentifier</key><string>$type</string>
            <key>UTTypeDescription</key><string>$words</string>
            <key>UTTypeConformsTo</key><array><string>public.movie</string></array>
            <key>UTTypeTagSpecification</key>
            <dict><key>public.filename-extension</key><array>$ending</array></dict>
        </dict>
TYPE
    done <<TYPES
org.matroska.mkv <string>mkv</string> Matroska Video
org.webmproject.webm <string>webm</string> WebM Video
com.adobe.flash.video <string>flv</string> Flash Video
org.xiph.ogv <string>ogv</string> Ogg Video
com.mvp.player.vob <string>vob</string> DVD Video
TYPES
}

# One type stands for all videos: whatever another player calls an .mkv, it is a kind of public.movie
cat > "$inside/Info.plist" <<END
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key><string>en</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleIdentifier</key><string>com.mvp.player</string>
    <key>CFBundleName</key><string>MVP</string>
    <key>CFBundleDisplayName</key><string>MVP</string>
    <key>CFBundleExecutable</key><string>MVP</string>
    <key>CFBundleIconFile</key><string>MVP</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.video</string>
    <key>LSMinimumSystemVersion</key><string>$system</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSDesktopFolderUsageDescription</key><string>To show and play the videos in it.</string>
    <key>NSDocumentsFolderUsageDescription</key><string>To show and play the videos in it.</string>
    <key>NSDownloadsFolderUsageDescription</key><string>To show and play the videos in it.</string>
    <key>NSNetworkVolumesUsageDescription</key><string>To show and play the videos on it.</string>
    <key>NSRemovableVolumesUsageDescription</key><string>To show and play the videos on it.</string>
    <key>CFBundleDocumentTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeName</key><string>Video</string>
            <key>CFBundleTypeRole</key><string>Viewer</string>
            <key>LSHandlerRank</key><string>Alternate</string>
            <key>LSItemContentTypes</key>
            <array>
                <string>public.movie</string>
                <string>org.matroska.mkv</string>
                <string>org.webmproject.webm</string>
                <string>com.adobe.flash.video</string>
                <string>org.xiph.ogv</string>
                <string>com.mvp.player.vob</string>
            </array>
        </dict>
    </array>
    <key>UTImportedTypeDeclarations</key>
    <array>
$(imported)
    </array>
</dict>
</plist>
END
plutil -lint "$inside/Info.plist"

# What $1 wants that is neither in the bundle nor the system's
strays() {
    { references "$1"; rpaths "$1"; } | while IFS= read -r path; do
        case $path in
            '' | /usr/lib/* | /System/*) ;;
            "$from_program"/* | "$from_library"/*) [ -f "$libraries/${path##*/}" ] || echo "${1##*/}: $path" ;;
            *) echo "${1##*/}: $path" ;;
        esac
    done
}
for file in "$inside"/MacOS/* "$libraries"/*; do strays "$file"; done > "$work/strays"
[ ! -s "$work/strays" ] || fail "Not in the bundle:
$(cat "$work/strays")"

# There is no certificate, but without any signature nothing runs on Apple silicon. From the inside out
for file in "$libraries"/* "$inside/MacOS/ffmpeg" "$inside/MacOS/ffprobe" "$app"; do
    quietly codesign --force --sign - --timestamp=none "$file"
done
codesign --verify --deep --strict --verbose=1 "$app"

# do they start with nothing but what is beside them, and what is it they load?
for tool in ffmpeg ffprobe; do
    loaded=$(DYLD_PRINT_LIBRARIES=1 "$inside/MacOS/$tool" -version 2>&1) || fail "$tool doesn't start: $loaded"
    ! printf '%s\n' "$loaded" | grep -F 'dyld[' | grep -F "$brew/" || fail "$tool has loaded something that isn't in the bundle"
done

mkdir "$work/image"
cp -R "$app" "$work/image/"
ln -s /Applications "$work/image/Applications"
image=$release/MVP-macOS-arm64.dmg
# now and then the system still has a hand on the image that is being made
for wait in 5 10 0; do
    if hdiutil create -volname MVP -srcfolder "$work/image" -fs HFS+ -format ULMO -ov "$image"; then
        break
    fi
    [ "$wait" -gt 0 ] || fail 'The disk image could not be made'
    sleep "$wait"
done
hdiutil verify -quiet "$image"

echo "MVP $version for macOS $system and later, with $count libraries. The largest, in KB:"
du -k "$inside"/MacOS/* "$libraries"/* | sort -rn | head -n 12 || true
du -sh "$app" "$image"
