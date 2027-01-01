#!/bin/sh
# umbra-own-path.sh <folder>: builds umbra-own-path and the installs around it in an existing folder:
# plain, a symlinked bin link, an app bundle, the same bytes in a second folder, and one inside a workspace.
set -eu
src=$(cd "$(dirname "$0")" && pwd -P); top=$(cd "$1" && pwd -P)
for d in plain other link pkg Demo.app ws; do [ ! -e "$top/$d" ] || { echo "exists: $top/$d"; exit 1; }; done
cc="clang -arch arm64 -Wall -O1 -DTOP=\"$top\""
fill() { # <exe dir> <lib dir> <resource dir> <rpath> <install prefix> <text>
  mkdir -p "$1" "$2" "$3"
  for l in sib loader rpath; do $cc -dynamiclib -DTEXT="\"$l library of $6\"" -install_name "$5/lib$l.dylib" "$src/umbra-own-path-lib.c" -o "$2/lib$l.dylib"; done
  $cc -framework CoreFoundation -Wl,-rpath,"$4" "$src/umbra-own-path.c" -o "$1/app"
  $cc -framework CoreFoundation -Wl,-rpath,"$4" -DLINKED "$src/umbra-own-path.c" "$2/libsib.dylib" -o "$1/linked"
  $cc -framework CoreFoundation -DSIBLING='"sib"' "$src/umbra-own-path.c" -o "$1/sib"
  $cc -framework CoreFoundation -DSIBLING='"hard"' "$src/umbra-own-path.c" -o "$1/hard"
  $cc -dynamiclib -DEARLY -DTEXT="\"early library of $6\"" -install_name "$5/libearly.dylib" "$src/umbra-own-path-lib.c" -o "$2/libearly.dylib"
  $cc -framework CoreFoundation -DEARLY "$src/umbra-own-path.c" -Wl,-needed_library,"$2/libearly.dylib" -o "$1/early"
  codesign -f -s - --options runtime "$1/hard" 2>/dev/null
  echo "resource of $6" > "$3/data.txt"
}
fill "$top/plain" "$top/plain" "$top/plain/resources" @executable_path @executable_path plain
fill "$top/pkg" "$top/pkg" "$top/pkg/resources" @executable_path @executable_path pkg
mkdir -p "$top/link/bin"; ln -s ../../pkg/app "$top/link/bin/app"; ln -s ../../pkg/linked "$top/link/bin/linked"
fill "$top/Demo.app/Contents/MacOS" "$top/Demo.app/Contents/Frameworks" "$top/Demo.app/Contents/Resources" @executable_path/../Frameworks @executable_path/../Frameworks Demo
f="$top/Demo.app/Contents/Frameworks/Demo.framework/Versions/A"; mkdir -p "$f"
$cc -dynamiclib -DTEXT='"framework of Demo"' -install_name @rpath/Demo.framework/Demo "$src/umbra-own-path-lib.c" -o "$f/Demo"
ln -s Versions/A/Demo "$top/Demo.app/Contents/Frameworks/Demo.framework/Demo"
cat > "$top/Demo.app/Contents/Info.plist" <<'P'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>check.siblings.demo</string><key>CFBundleExecutable</key><string>app</string><key>CFBundlePackageType</key><string>APPL</string></dict></plist>
P
# Like plain/early, with its library named by a full path: it starts even if it is told a wrong place.
$cc -dynamiclib -DEARLY -DTEXT='"early library of plain"' -install_name "$top/plain/libfull.dylib" "$src/umbra-own-path-lib.c" -o "$top/plain/libfull.dylib"
$cc -framework CoreFoundation -DEARLY "$src/umbra-own-path.c" -Wl,-needed_library,"$top/plain/libfull.dylib" -o "$top/plain/earlyfull"
# Same bytes and name as plain/app, another folder, other resource text.
mkdir -p "$top/other/resources"; cp "$top/plain/app" "$top/other/app"; echo "resource of other" > "$top/other/resources/data.txt"
cmp "$top/plain/app" "$top/other/app"
# A script whose interpreter is the program, a shell script that runs the sibling.
printf '#!%s paths\n' "$top/plain/app" > "$top/plain/tool"
printf '#!/bin/sh\necho "routed: shell runs $0"\n"$(dirname "$0")/sib" from-shell\necho "routed: shell saw $?"\n' > "$top/plain/tool.sh"
chmod 755 "$top/plain/tool" "$top/plain/tool.sh"
# An install inside a workspace. libalt.dylib is what the run writes over a library; the host files must stay as built.
w="$top/ws/pkg"
fill "$w" "$w" "$w/resources" @executable_path @executable_path "the host"
mkdir -p "$top/ws/share"; echo "share of the host" > "$top/ws/share/data.txt"
$cc -dynamiclib -DTEXT='"library of the run"' -install_name @executable_path/libsib.dylib "$src/umbra-own-path-lib.c" -o "$w/libalt.dylib"
$cc -dynamiclib -DTEXT='"abs library of the host"' -install_name "$w/libabs.dylib" "$src/umbra-own-path-lib.c" -o "$w/libabs.dylib"
$cc -framework CoreFoundation -DLINKED "$src/umbra-own-path.c" "$w/libabs.dylib" -o "$w/linkedabs"
$cc -dynamiclib -DTEXT='"keep library of the host"' -install_name @executable_path/libkeep.dylib "$src/umbra-own-path-lib.c" -o "$w/libkeep.dylib"
cp "$w/libkeep.dylib" "$top/plain/libkeep.dylib"
mkdir "$w/sub"; $cc -dynamiclib -DTEXT='"sub library of the host"' -install_name @executable_path/libsib.dylib "$src/umbra-own-path-lib.c" -o "$w/sub/libsib.dylib"
$cc -dynamiclib -DTEXT='"loader library of the host"' -install_name @loader_path/libloader.dylib "$src/umbra-own-path-lib.c" -o "$w/libloader.dylib"
$cc -dynamiclib -DTEXT='"rpath library of the host"' -install_name @rpath/librpath.dylib "$src/umbra-own-path-lib.c" -o "$w/librpath.dylib"
$cc -framework CoreFoundation -DLINKED "$src/umbra-own-path.c" "$w/libloader.dylib" -o "$w/linkedloader"
$cc -framework CoreFoundation -DLINKED "$src/umbra-own-path.c" "$w/librpath.dylib" -rpath @executable_path -o "$w/linkedrpath"
mv "$w/linkedabs" "$w/linkedfull"
# Names for a search: a link to itself, and a link to a library of the system that is a file on the disk.
# A workspace has no links.
ln -s looped.dylib "$top/plain/looped.dylib"
ln -s /usr/lib/libobjc-trampolines.dylib "$top/link/libsystem.dylib"
ln -s ../ws/pkg/libsib.dylib "$top/link/libalias.dylib"
ln -s /dev/null "$top/link/libdevice.dylib"
mkfifo "$top/link/libpipe.dylib"
ln -s ../ws/pkg "$top/link/folder"
