#!/bin/sh
# `napkin serve` answers when Blood's pool has a single place to run, as on a computer with one processor: nothing that
# only waits may keep it. Needs target/release/napkin: scripts/build.sh
set -eu
cd "$(dirname "$0")/.."
port="${1:-4423}"
most="${2:-3}" # seconds for each step
napkin="${NAPKIN:-target/release/napkin}"
dir=$(mktemp -d)
pid=""
trap 'kill -9 $pid 2>/dev/null || true; rm -rf "$dir"' EXIT
fail() { echo "$1" >&2; cat "$dir/log" >&2; exit 1; }
call() { curl -fsS -m "$most" -X POST -H 'Content-Type: application/json' -d "$2" "http://127.0.0.1:$port/api/$1"; }
cp -R examples/demo-deck "$dir/deck"
export NAPKIN_HOME="$dir/home" BLOOD_THREADS=1
for round in 1 2 3; do
	rm -f "$dir/log" # that of the round before says "http://" already
	"$napkin" serve "$dir/deck" --port "$port" >"$dir/log" 2>&1 &
	pid=$!
	for _ in $(seq 100); do
		! grep -qs "http://" "$dir/log" || break
		sleep 0.02
	done
	call artboard.list '{}' >/dev/null || fail "round $round: no first answer in $most s"
	# Twenty pictures at once, before anything is loaded
	shots=""
	for i in $(seq 20); do
		card=$(echo "1A 1B 1C 1D" | cut -d ' ' -f $((i % 4 + 1)))
		call artboard.shot "{\"cardId\":\"$card\",\"scale\":0.$((i + 10))}" >"$dir/shot$i" &
		shots="$shots $!"
	done
	for shot in $shots; do wait "$shot" || fail "round $round: a picture did not come in $most s"; done
	# Somebody listens and somebody waits
	curl -sN -m 20 "http://127.0.0.1:$port/api/events" >"$dir/events" &
	listener=$!
	curl -s -m 20 -X POST -H 'Content-Type: application/json' -d '{"seconds":15}' "http://127.0.0.1:$port/api/events.wait" >"$dir/waited" &
	waiter=$!
	sleep 0.3
	for _ in 1 2 3; do call board.get '{}' >/dev/null || fail "round $round: no answer in $most s beside clients that wait"; done
	kill "$listener" "$waiter" 2>/dev/null || true
	code=0
	"$napkin" shot examples/demo-deck/01-cover.html -o "$dir/a.png" >/dev/null || code=$?
	[ "$code" = 0 ] || fail "round $round: napkin shot ended with $code"
	kill -TERM "$pid"
	wait "$pid" || fail "round $round: did not end in order"
	pid=""
done
echo "ok: answers with one place to run"
