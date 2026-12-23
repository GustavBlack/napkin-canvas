#!/bin/sh
# Builds "Napkin Canvas.app": the napkin binary with an icon and an Info.plist, to
# double-click, keep in the Dock or put in /Applications.
#
#   scripts/build-app.sh [-o DIR] [-b BINARY]
#
#   -o DIR      where to put the app (default: target)
#   -b BINARY   wrap this napkin binary instead of building one
#
# The app is signed for this Mac only ("ad hoc"), not notarized.
set -eu

name="Napkin Canvas"
out=""
binary=""
while getopts "o:b:h" flag; do
	case "$flag" in
	o) out=$OPTARG ;;
	b) binary=$OPTARG ;;
	h)
		sed -n '2,10s/^# \{0,1\}//p' "$0"
		exit 0
		;;
	*) exit 2 ;;
	esac
done

if [ "$(uname)" != Darwin ]; then
	echo "error: the app can only be built on a Mac" >&2
	exit 1
fi

# Paths given on the command line are relative to where the script was called.
absolute() { case "$1" in /*) echo "$1" ;; *) echo "$PWD/$1" ;; esac; }
[ -z "$out" ] || out=$(absolute "$out")
[ -z "$binary" ] || binary=$(absolute "$binary")
cd "$(dirname "$0")/.."
target=${CARGO_TARGET_DIR:-$PWD/target}
[ -n "$out" ] || out=$target
if [ -z "$binary" ]; then
	cargo build --release --package canvas-cli
	binary=$target/release/napkin
fi
version=$("$binary" --version | awk '{ print $2 }')

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
app="$work/$name.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$work/AppIcon.iconset"
cp "$binary" "$app/Contents/MacOS/napkin"
sed "s/@VERSION@/$version/g" packaging/macos/Info.plist >"$app/Contents/Info.plist"
plutil -lint -s "$app/Contents/Info.plist"

for size in 16 32 128 256 512; do
	for scale in 1 2; do
		pixels=$((size * scale))
		suffix=""
		[ "$scale" = 1 ] || suffix="@2x"
		sips -s format png -z "$pixels" "$pixels" packaging/macos/icon.svg \
			--out "$work/AppIcon.iconset/icon_${size}x${size}$suffix.png" >/dev/null
	done
done
iconutil -c icns "$work/AppIcon.iconset" -o "$app/Contents/Resources/AppIcon.icns"

# Without a signature of its own macOS would ask again for access to Documents after every
# launch. This one needs no developer account.
codesign --force --sign - "$app"

mkdir -p "$out"
rm -rf "$out/$name.app"
mv "$app" "$out/"
echo "Built $out/$name.app ($version)"
echo "Open it:    open \"$out/$name.app\""
echo "Install it: cp -R \"$out/$name.app\" /Applications/"
