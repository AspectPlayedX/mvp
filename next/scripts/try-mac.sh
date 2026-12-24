#!/bin/bash
# try-mac.sh <image.dmg> <player for testing> <folder>: installs MVP from its disk image and tries all of it that a machine can try.
# What it finds, with pictures, goes to the folder. Every step is taken, whatever became of the one before; it fails at the end.
# For a machine that is thrown away afterwards: it puts clips into Movies, moves the pointer and writes settings.
# The player for testing is built with `cargo build -p player --features robot`.
# shellcheck disable=SC2329,SC2016 # the functions are what `check` and `note` are given, and jq has names with a $ of its own
set -uo pipefail

[ "${GITHUB_ACTIONS:-}" ] || { echo 'Only for a machine that is thrown away afterwards' >&2; exit 1; }
image=$1
tester=$2
mkdir -p "$3"
out=$(cd "$3" && pwd)
app=/Applications/MVP.app
robot=$out/robot/MVP.app
ffmpeg=$app/Contents/MacOS/ffmpeg
ffprobe=$app/Contents/MacOS/ffprobe
clips=$HOME/Movies
settings="$HOME/Library/Application Support/MVP/settings.txt"
log=$out/log.txt
failed=0

say() { echo "$*" | tee -a "$out/result.txt"; }
part() { say; say "== $*"; echo "== $*" >> "$log"; }
# check <what should be so> <command>: whether it is
check() {
    local what=$1
    shift
    echo "-- $what: $*" >> "$log"
    if "$@" >> "$log" 2>&1; then say "ok      $what"; else say "FAILED  $what"; failed=1; fi
}
# the same for what may well be otherwise on a machine without a graphics card or a person
note() {
    local what=$1
    shift
    echo "-- $what: $*" >> "$log"
    if "$@" >> "$log" 2>&1; then say "ok      $what"; else say "no      $what"; fi
}
# within <seconds> <command>: macOS has no `timeout`
within() { /usr/bin/perl -e 'alarm shift; exec @ARGV or exit 127' "$@"; }
# Waits until a command succeeds, at most so many seconds
until_true() {
    local most=$1
    shift
    while ! "$@" > /dev/null 2>&1; do
        most=$((most - 1))
        [ "$most" -gt 0 ] || return 1
        sleep 1
    done
}
screen() { within 20 screencapture -x "$out/$1.png" >> "$log" 2>&1 || say "no      picture of the screen: $1"; }
finish() {
    # what crashed, if anything did
    mkdir -p "$out/crashes"
    cp "$HOME"/Library/Logs/DiagnosticReports/*.ips "$out/crashes/" 2> /dev/null
    cp "$settings" "$out/settings.txt" 2> /dev/null
    rm -rf "$out/robot/MVP.app"
}
trap finish EXIT
touch "$out/began"

part 'This machine'
{ sw_vers; sysctl -n machdep.cpu.brand_string; jq --version; system_profiler SPDisplaysDataType; } 2>&1 | tee -a "$log"

part 'The disk image, installed as a person would'
mount=$out/mount
mkdir "$mount"
check 'the image opens' hdiutil attach -nobrowse -readonly -mountpoint "$mount" "$image"
check 'it has the way to Applications' test -d "$mount/Applications/Utilities"
rm -rf "$app"
check 'MVP is copied to Applications' cp -R "$mount/MVP.app" "$app"
hdiutil detach "$mount" >> "$log" 2>&1
rmdir "$mount"
check 'its signature holds' codesign --verify --deep --strict --verbose=2 "$app"
check 'its description is well-formed' plutil -lint "$app/Contents/Info.plist"
plutil -p "$app/Contents/Info.plist" >> "$log" 2>&1
# without a certificate it is refused, which is why a person has to allow it once
note 'it is accepted without being asked about' spctl --assess --type execute -vv "$app"
{
    echo 'Files that are named inside but not linked, so that they would be looked for while it runs:'
    # grep would take minutes for files without lines
    within 120 /usr/bin/perl -0777 -ne 'print "$&\n" while m{/(?:opt/homebrew|usr/local)/[A-Za-z0-9._/\@+-]*\.(?:dylib|so|conf|json)}g' "$app"/Contents/MacOS/* "$app"/Contents/Frameworks/* |
        sort | uniq -c | sort -rn | head -n 60
} >> "$log"

part 'ffmpeg and ffprobe'
tone() { echo "sine=frequency=$1:sample_rate=48000"; }
make() { within 120 "$ffmpeg" -hide_banner -nostdin -loglevel warning -y "$@"; }
replay="$clips/Replay 2026-12-20 21-14-08.mp4"
ace="$clips/Ace on Ascent.mp4"
owls="$clips/Night Owls.mkv"
scrim="$clips/Scrim.mov"
mkdir -p "$clips"
check 'a clip with two audio tracks' make -f lavfi -i testsrc2=size=1920x1080:rate=60 -f lavfi -i "$(tone 440)" -f lavfi -i "$(tone 880)" -map 0 -map 1 -map 2 -t 12 \
    -c:v libx264 -preset ultrafast -g 120 -pix_fmt yuv420p -c:a aac -metadata:s:a:0 title=Game -metadata:s:a:1 title=Microphone "$replay"
check 'a short one' make -f lavfi -i testsrc2=size=1280x720:rate=30 -f lavfi -i "$(tone 330)" -t 8 -c:v libx264 -preset ultrafast -g 60 -pix_fmt yuv420p -c:a aac "$ace"
# these two are played by the player as it is given away, so they have no sound
check 'one in H.265' make -f lavfi -i testsrc2=size=1920x1080:rate=30 -t 60 -c:v libx265 -preset ultrafast -x265-params log-level=error -pix_fmt yuv420p "$owls"
check 'one for QuickTime' make -f lavfi -i testsrc2=size=1920x1080:rate=30 -t 60 -c:v libx264 -preset ultrafast -pix_fmt yuv420p "$scrim"
length() { "$ffprobe" -v error -show_entries format=duration -of csv=p=0 "$1"; }
lasts() { length "$1" | awk -v least="$2" -v most="$3" '{ print; good = ($1 >= least && $1 <= most) } END { exit !good }'; }
check 'ffprobe reads their length' lasts "$replay" 11.8 12.3
has() { "$ffmpeg" -hide_banner "-$1" | awk -v name="$2" '$2 == name { found = 1 } END { exit !found }'; }
for name in libx264 libx265 libsvtav1 libvpx-vp9 aac libopus h264_videotoolbox hevc_videotoolbox; do check "encoder $name" has encoders $name; done
for name in zscale libplacebo loudnorm ebur128; do check "filter $name" has filters $name; done
encode() { make -f lavfi -i testsrc2=size=1280x720:rate=30 -t 2 -c:v "$@" -f null -; }
for name in h264_videotoolbox hevc_videotoolbox; do
    note "$name in hardware, which only a real Mac has for certain" encode $name -q:v 60
    note "$name with the same words, on the processor" encode $name -q:v 60 -allow_sw 1
done
note 'videos are decoded in hardware' make -hwaccel videotoolbox -hwaccel_output_format videotoolbox_vld -i "$owls" -frames:v 30 -f null -
note 'Vulkan, for FSRCNNX' make -init_hw_device vulkan -f lavfi -i testsrc2=size=320x180:rate=1 -vf format=yuv420p,libplacebo=w=640:h=360:format=yuv420p,format=yuv420p -frames:v 1 -f null -

part 'A script of clicks and keys'
mkdir -p "$out/robot"
cp -R "$app" "$robot"
cp "$tester" "$robot/Contents/MacOS/MVP"
linked=$(otool -L "$tester" | awk '/libmpv/ { print $1; exit }')
install_name_tool -change "$linked" @executable_path/../Frameworks/libmpv.2.dylib "$robot/Contents/MacOS/MVP" 2>> "$log"
plutil -replace CFBundleIdentifier -string com.mvp.player.robot "$robot/Contents/Info.plist"
check 'the player for testing is put together' codesign --force --sign - "$robot"

# The pictures the player has taken of itself, as files that anything can show
pictures() {
    local file size
    for file in "$1"/*.rgba; do
        [ -f "$file" ] || continue
        size=$(od -A n -t u4 -N 8 "$file" | awk '{ print $1 "x" $2 }')
        tail -c +9 "$file" | "$ffmpeg" -v error -y -f rawvideo -pixel_format rgba -video_size "$size" -i - -frames:v 1 "${file%.rgba}.png" >> "$log" 2>&1 && rm "$file"
    done
}
# play <name> [clip]: plays the script it is given in a window of its own. `say SCREEN name` in it takes a picture of the whole screen
play() {
    local name=$1 folder=$out/$1 line code
    shift
    mkdir -p "$folder"
    { cat; echo close; } > "$folder/steps.txt"
    within 120 env MVP_ROBOT="$folder/steps.txt" MVP_PLACE=40,60,960,540 RUST_BACKTRACE=1 MVP_MPV="log-file=$folder/mpv.log;msg-level=all=v" \
        "$robot/Contents/MacOS/MVP" "$@" 2>&1 | while IFS= read -r line; do
        echo "$line" >> "$folder/said.txt"
        case $line in 'SCREEN '*) screen "$name/screen-${line#SCREEN }" ;; esac
    done
    code=${PIPESTATUS[0]}
    pictures "$folder"
    check "$name: it ends by itself" test "$code" = 0
}
# told <name> <question>: what the player said about itself, all of it in a list, as jq is asked
told() { sed -n 's/^STATE //p' "$out/$1/said.txt" | tee -a "$log" | jq -s -e "$2"; }

play start <<END
wait 3
look first
say SCREEN first
wait 1.5
directory $clips
settle
wait 2.5
look folder
state
$(if [ "$(find "$clips" -mindepth 1 -maxdepth 1 -type d)" ]; then echo 'key ArrowDown'; else echo 'wait 0.1'; fi)
wait 0.4
key ArrowDown
wait 0.4
look focus
key Enter
settle
wait 1
look opened
state
END
check 'the start page lists the clips' told start '.[0].listed | length == 4'
check 'one opens from there' told start '.[1].loaded'

play playing "$replay" <<'END'
settle
wait 1.5
state
move 480 200
wait 0.7
look controls
say SCREEN controls
wait 1.5
key Space
wait 0.6
state
key ArrowRight
wait 0.5
look paused
key F
wait 3
state
look full
say SCREEN full
wait 1.5
key F
wait 3
state
right 480 200
wait 0.7
look menu
say SCREEN menu
wait 1.5
point Audio
wait 0.7
look menu-audio
key Escape
key Escape
wait 0.4
size 480 300
wait 0.8
open settings
wait 0.9
look small
say SCREEN small
wait 1.5
key Escape
size 960 540
wait 0.8
END
check 'it plays' told playing '.[0].loaded and .[0].position > 0.3 and (.[0].paused | not) and .[0].error == ""'
check 'Space pauses' told playing '.[1].paused'
check 'full screen and back' told playing '.[2].fullscreen and (.[3].fullscreen | not)'
note 'it decodes in hardware' grep -q 'Using hardware decoding' "$out/playing/mpv.log"
grep -h -E 'GL_(VERSION|RENDERER|VENDOR)|hardware decoding|Using.*VO|Could not|rror' "$out/playing/mpv.log" | sort | uniq -c | head -n 40 >> "$log"

play dialogs "$replay" <<'END'
settle
wait 1
key Space
open settings
wait 0.9
look settings
key Escape
wait 0.3
key F1
wait 0.9
look shortcuts
key Escape
wait 0.3
open fit
wait 1.5
look fit
key Escape
wait 0.3
open share
wait 0.9
look share
key Escape
wait 0.3
open blur
wait 0.9
look blur
key Escape
wait 0.3
open upscale
wait 0.9
look upscale
key Escape
wait 0.3
open vertical
wait 1.5
look vertical
key Escape
wait 0.3
open volume
wait 0.9
look volume
key Escape
wait 0.3
open look
wait 1.5
look visual
key Escape
wait 0.3
open features
wait 0.9
look features
state
key Escape
END
check 'every dialog opens' told dialogs '.[0].panel == "features"'
check 'keys go by their names on a Mac' grep -q '⌘' "$out/dialogs/shortcuts.json"

# what has been made since the file $1, the latest first
made() { find "$clips" -type f -newer "$1" ! -name '.*' -print0 | xargs -0 ls -t; }
touch "$out/before"
sleep 1
play trim "$ace" <<'END'
settle
wait 1
key Space
key T
key ArrowRight
key ArrowRight
settle
key T
wait 1
look marked
state
key Enter
settle 60
wait 0.6
look cut
state
key T
key ArrowRight
key ArrowRight
settle
key T
wait 0.5
key E
wait 1.2
look export
key Enter
settle 60
wait 0.6
look exported
state
END
check 'a stretch is marked' told trim '.[0].trim != null'
made "$out/before" > "$out/trim/made.txt"
check 'it is cut, and exported' test "$(wc -l < "$out/trim/made.txt")" -ge 2
while IFS= read -r file; do check "its length: ${file##*/}" lasts "$file" 0.9 4; done < "$out/trim/made.txt"

touch "$out/before"
sleep 1
mkdir -p "$(dirname "$settings")"
printf 'codec=h264\nhardware=true\nquality=40\n' > "$settings"
play recode "$replay" <<'END'
settle
wait 1
key Space
open recode
wait 3
look dialog
key Enter
settle 100
wait 0.6
look done
state
END
made "$out/before" | head -n 1 > "$out/recode/made.txt"
check 'a clip is encoded again' lasts "$(cat "$out/recode/made.txt")" 11.5 12.5
"$ffprobe" -v error -select_streams v -show_entries stream=codec_name,profile:stream_tags=encoder -of default=nw=1 "$(cat "$out/recode/made.txt")" > "$out/recode/encoder.txt" 2>> "$log"
note 'and by the hardware' grep videotoolbox "$out/recode/encoder.txt"

part 'Started by the system'
# launched <name> [file]: as Finder would start it, with a script
launched() {
    local name=$1 folder=$out/$1
    shift
    mkdir -p "$folder"
    { cat; echo close; } > "$folder/steps.txt"
    touch "$folder/out.txt" "$folder/said.txt"
    # one picture of the whole screen, where the script says SCREEN
    { until_true 50 grep -q '^SCREEN' "$folder/said.txt" && screen "$name/screen"; } &
    within 60 open -n -W --env MVP_ROBOT="$folder/steps.txt" --env MVP_PLACE=40,60,960,540 --env RUST_BACKTRACE=1 --stdout "$folder/out.txt" --stderr "$folder/said.txt" -a "$robot" "$@" >> "$log" 2>&1
    check "$name: it ends by itself" test "$?" = 0
    pkill -9 -f "$robot"
    pictures "$folder"
}
launched given "$ace" <<'END'
settle
wait 1
state
look given
key Ctrl+Backspace
wait 3
look deleted
state
key Ctrl+Z
wait 3
settle
look restored
state
open settings
wait 1
tap Set As Default
wait 2.5
say SCREEN
look default
state
END
check 'the file it was started for is open' told given '.[0].loaded and .[0].clip == "Ace on Ascent"'
check 'it goes to the Trash' told given '.[1].clip != "Ace on Ascent"'
check 'and comes back' test -f "$ace"
check 'nothing went wrong meanwhile' told given '.[2] | .error == "" and (.toast | contains("Not ") or contains("Denied") or contains("Failed") | not)'
note 'it can be made the default for videos' told given '.[3].toast | contains("Default For Videos")'
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -dump 2> /dev/null | grep -A 45 'com.mvp.player' | head -n 150 > "$out/launch-services.txt"
for file in "$owls" "$scrim" "$ace"; do mdls -name kMDItemContentType "$file" >> "$log" 2>&1; done

part 'MVP itself, with files, the pointer and keys from outside'
osascript -e 'set volume output muted true' >> "$log" 2>&1
player() { pgrep -x MVP | head -n 1; }
runs() { [ "$(player)" ]; }
is_gone() { ! runs; }
# a file that plays is one the player has open
plays() { lsof -a -p "$(player)" -- "$1"; }
check 'open -a starts it' within 30 open -a "$app" "$owls"
check 'and it plays the file it was given' until_true 20 plays "$owls"
first=$(player)
sleep 2
screen mvp-first
check 'a second file goes to the player that runs' within 30 open -a "$app" "$scrim"
check 'and plays there' until_true 15 plays "$scrim"
screen mvp-second
check 'a second player started in a terminal hands its file over' within 20 "$app/Contents/MacOS/MVP" "$owls"
check 'which then plays' until_true 15 plays "$owls"
check 'all that was one player' test "$(player)" = "$first"

cat > "$out/pointer.js" <<'END'
// bounds | click x y [times] | drag x y by-x by-y: in MVP's window, from its top left corner, or its right edge below 0
ObjC.import('CoreGraphics')
const windows = () => ObjC.deepUnwrap(ObjC.castRefToObject($.CGWindowListCopyWindowInfo($.kCGWindowListOptionOnScreenOnly, 0)))
function bounds() {
    const ours = windows().filter(w => w.kCGWindowOwnerName == 'MVP' && w.kCGWindowLayer == 0).map(w => w.kCGWindowBounds)
    return ours.sort((a, b) => b.Width * b.Height - a.Width * a.Height)[0]
}
function send(kind, x, y, times) {
    const event = $.CGEventCreateMouseEvent($(), kind, { x: x, y: y }, 0)
    $.CGEventSetIntegerValueField(event, 1, times)
    $.CGEventPost(0, event)
    delay(0.04)
}
function run(words) {
    const window = bounds()
    if (!window) return 'no window'
    const [x, y, a, b] = words.slice(1).map(Number)
    const at = [window.X + (x < 0 ? window.Width + x : x), window.Y + y]
    const [move, down, up, pull] = [5, 1, 2, 6]
    if (words[0] == 'click') {
        send(move, ...at, 0)
        delay(0.3)
        for (let n = 1; n <= (a || 1); n++) { send(down, ...at, n); send(up, ...at, n) }
    }
    if (words[0] == 'drag') {
        send(move, ...at, 0)
        send(down, ...at, 1)
        for (let n = 1; n <= 10; n++) send(pull, at[0] + a * n / 10, at[1] + b * n / 10, 1)
        send(up, at[0] + a, at[1] + b, 1)
    }
    if (words[0] != 'bounds') delay(1.2)
    return JSON.stringify(bounds() || null)
}
END
pointer() { within 20 osascript -l JavaScript "$out/pointer.js" "$@" 2>> "$log" | tee -a "$log"; }
# whether two answers of `pointer` differ as jq is asked, with $a before and $b after
differ() { jq -n -e --argjson a "$1" --argjson b "$2" "$3"; }
before=$(pointer bounds)
echo "the window: $before" >> "$log"
after=$(pointer drag 600 20 30 24)
note 'the title strip moves the window' differ "$before" "$after" '($b.X - $a.X | . > 20 and . < 40) and ($b.Y - $a.Y | . > 14 and . < 34) and $a.Width == $b.Width'
before=$after
after=$(pointer drag 600 200 30 24)
note 'the picture does not' differ "$before" "$after" '$a == $b'
after=$(pointer click 600 20 2)
note 'a double-click on it fills the screen' differ "$before" "$after" '$b.Width > $a.Width'
screen mvp-zoomed
after=$(pointer click 600 20 2)
note 'another brings it back' differ "$before" "$after" '($b.Width - $a.Width | . > -3 and . < 3)'
pointer click 480 200 > /dev/null
screen mvp-clicked
type_in() { within 20 osascript -e "tell application \"System Events\" to $1"; }
note 'Command-C is typed' type_in 'keystroke "c" using command down'
sleep 1.5
note 'and the clip is on the clipboard' osascript -e 'POSIX path of (the clipboard as «class furl»)'
note 'Command-comma is typed' type_in 'keystroke "," using command down'
sleep 1.5
screen mvp-settings
note 'Escape is typed' type_in 'key code 53'
sleep 1
# beside the system's three buttons, where its own title bar would be
pointer click 100 24 > /dev/null
is_closed() { ! plays "$owls"; }
note 'the way back in the title strip can be clicked' until_true 5 is_closed
screen mvp-back
note 'Command-M is typed' type_in 'keystroke "m" using command down'
sleep 1.5
note 'and puts the window into the Dock' test "$(pointer bounds)" = 'no window'
within 20 open -a "$app"
sleep 1.5
note 'from where it comes back' test "$(pointer bounds)" != 'no window'
pointer click 25 24 > /dev/null
note 'its red button closes it' until_true 8 is_gone
if runs; then
    note 'it quits when it is asked to' within 20 osascript -e 'tell application id "com.mvp.player" to quit'
fi
check 'it is gone' until_true 10 is_gone
if runs; then kill -9 "$(player)"; fi
check 'and has written down where its window was' grep -q '^window=' "$settings"

check 'it starts without a file' within 30 open -a "$app"
# by then the clips on the page have been read, for the pointer to look through them
sleep 40
screen mvp-start
used() { ps -o cputime= -p "$(player)" | awk -F '[:.]' '{ print ($1 * 60 + $2) * 100 + $3 }'; }
from=$(used)
sleep 5
to=$(used)
say "        at rest it used $((to - from)) hundredths of a second in five"
note 'at rest it does nothing' test $((to - from)) -le 10
within 20 sample "$(player)" 5 -file "$out/rest.txt" >> "$log" 2>&1
note 'Command-Q is typed' type_in 'keystroke "q" using command down'
check 'and quits it' until_true 10 is_gone
if runs; then kill -9 "$(player)"; fi
check 'nothing has crashed' test -z "$(find "$HOME/Library/Logs/DiagnosticReports" -name '*MVP*' -newer "$out/began" 2> /dev/null)"

say
if [ "$failed" = 0 ]; then say 'Everything that has to be so is.'; else say 'Not everything is as it has to be: see above, and log.txt.'; fi
exit "$failed"
