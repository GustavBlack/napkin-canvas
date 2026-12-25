#!/bin/sh
# Builds what a release offers for download, into target/release-files: the app as a zip, and
# SHA256SUMS. It puts nothing on GitHub: .github/workflows/release.yml does, for a pushed tag.
set -eu
cd "$(dirname "$0")/.."
name="Napkin Canvas"
scripts/build-app.sh

fail() {
	echo "error: $*" >&2
	exit 1
}
plist="target/$name.app/Contents/Info.plist"
version=$(plutil -extract CFBundleShortVersionString raw "$plist")
macos=$(plutil -extract LSMinimumSystemVersion raw "$plist")
grep -q "^	needs=${macos%.0} " install.sh || fail "the app needs macOS $macos, and install.sh asks for another one"

out=target/release-files
zip="Napkin-Canvas-$version-macos-arm64.zip"
rm -rf "$out"
mkdir -p "$out"
# Without the last three, ditto adds a ._ file for each file that has an extended attribute.
ditto -c -k --keepParent --norsrc --noextattr --noacl "target/$name.app" "$out/$zip"
(cd "$out" && shasum -a 256 "$zip" >SHA256SUMS)

# What a person gets out of the zip.
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
ditto -x -k "$out/$zip" "$work"
[ "$(ls -A "$work")" = "$name.app" ] || fail "the zip holds more than the app"
[ -z "$(find "$work" -name '._*' -o -name .DS_Store)" ] || fail "the zip holds files of the Finder"
codesign --verify --deep --strict "$work/$name.app"
diff -r "target/$name.app" "$work/$name.app"
[ "$("$work/$name.app/Contents/MacOS/napkin" --version)" = "napkin $version" ] || fail "the app in the zip does not run"

echo "Built $out/$zip"
cat "$out/SHA256SUMS"
