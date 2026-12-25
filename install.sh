#!/bin/sh
# Installs Napkin Canvas on a Mac, or updates it:
#
#   curl -fsSL https://raw.githubusercontent.com/rassul-red/napkin-canvas/main/install.sh | sh
#
# It downloads the newest release from GitHub, checks it, puts "Napkin Canvas.app" into /Applications
# (or into ~/Applications, if you may not write there) and links the command `napkin` into ~/.local/bin.
# It does not use sudo and changes no setting of macOS.
#
# For tests: NAPKIN_DOWNLOAD is where the files of a release are (an address or a folder),
# NAPKIN_APP_DIR stands for /Applications and NAPKIN_BIN_DIR for ~/.local/bin.
set -eu

say() { printf '%s\n' "$*"; }

stop() {
	say "Napkin Canvas was not installed: $*" >&2
	exit 1
}

fetch() {
	curl -fsSL --proto '=https,file' --proto-redir '=https' -o "$work/$1" "$from/$1" ||
		stop "could not download $from/$1"
}

tidy() {
	# Stopped between the two moves: the old copy goes back.
	if [ ! -e "$app" ] && [ -e "$work/old.app" ]; then mv "$work/old.app" "$app" || return; fi
	rm -rf "$work"
}

# An earlier `napkin` that was built or copied by hand, not another program of that name.
is_napkin() { [ -f "$1" ] && file -b "$1" | grep -q Mach-O && LC_ALL=C grep -q napkin-canvas "$1"; }

main() {
	needs=15 # macOS, as the program itself says: scripts/release.sh compares the two.
	from=${NAPKIN_DOWNLOAD:-https://github.com/rassul-red/napkin-canvas/releases/latest/download}
	case "$from" in /*) from="file://$from" ;; esac
	apps=${NAPKIN_APP_DIR:-/Applications}
	bin=${NAPKIN_BIN_DIR:-$HOME/.local/bin}

	[ "$(uname -s)" = Darwin ] || stop "the app is for Macs. The README says what runs on Linux."
	# In a terminal under Rosetta, uname calls an Apple Silicon Mac x86_64 too.
	[ "$(uname -m)" = arm64 ] || [ "$(sysctl -n hw.optional.arm64 2>/dev/null)" = 1 ] ||
		stop "it needs a Mac with Apple Silicon (M1 or later), and this one has an Intel processor."
	macos=$(sw_vers -productVersion)
	[ "${macos%%.*}" -ge "$needs" ] || stop "it needs macOS $needs or later, and this Mac has macOS $macos."

	if [ ! -d "$apps" ] || [ ! -w "$apps" ]; then
		say "You may not write to $apps, so the app goes to $HOME/Applications."
		apps=$HOME/Applications
		mkdir -p "$apps"
	fi
	app="$apps/Napkin Canvas.app"
	# Beside the app, so that the new copy takes the old one's place in one step.
	work=$(mktemp -d "$apps/.napkin-canvas.XXXXXX") || stop "could not write to $apps."
	trap tidy EXIT
	trap 'exit 1' HUP INT TERM

	say "Downloading Napkin Canvas…"
	fetch SHA256SUMS
	zip=$(sed -n 's/^[0-9a-f]\{64\}  \(Napkin-Canvas-[0-9A-Za-z.-]*-macos-arm64\.zip\)$/\1/p' "$work/SHA256SUMS")
	[ -n "$zip" ] || stop "$from/SHA256SUMS names no app."
	fetch "$zip"
	(cd "$work" && grep -F "  $zip" SHA256SUMS | shasum -a 256 -c - >/dev/null 2>&1) ||
		stop "the checksum of $zip is wrong. The download may be damaged: try again."
	ditto -x -k "$work/$zip" "$work/new"
	new="$work/new/Napkin Canvas.app"
	codesign --verify --deep --strict "$new" 2>/dev/null || stop "the signature of the app in $zip is not valid."
	version=$(plutil -extract CFBundleShortVersionString raw "$new/Contents/Info.plist")

	updated=""
	if [ -e "$app" ] || [ -L "$app" ]; then
		mv "$app" "$work/old.app" || stop "could not replace $app. Move it to the Trash and run this again."
		updated=yes
	fi
	mv "$new" "$app"
	say "Installed Napkin Canvas $version: $app"
	if [ -n "$updated" ] && lsof -t "$work/old.app/Contents/MacOS/napkin" >/dev/null 2>&1; then
		say "The version before is still running. Quit the app and open it again to use the new one."
	fi

	program="$app/Contents/MacOS/napkin"
	link="$bin/napkin"
	if [ -e "$link" ] && [ ! -L "$link" ] && ! is_napkin "$link"; then
		say "$link is another program and was left alone. The command is $program"
	elif mkdir -p "$bin" && ln -sfh "$program" "$link"; then
		say "Linked the command napkin: $link"
		case ":$PATH:" in
		*":$bin:"*) ;;
		*)
			say "$bin is not on your PATH yet. To add it in zsh, and then open a new terminal:"
			say "  echo 'export PATH=\"$bin:\$PATH\"' >> ~/.zprofile"
			;;
		esac
	else
		say "Could not write $link. The command is $program"
	fi

	say ""
	say "Next:"
	say "  1. Open the app:      open \"$app\""
	say "  2. Connect an agent:  press \"Copy for any agent\" in the app and paste the text into the agent's chat."
}

# Last, so that a download that was cut off runs nothing.
main "$@"
