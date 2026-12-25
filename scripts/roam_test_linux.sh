#!/usr/bin/env bash
# Real Ethernet <-> Wi-Fi switching with the real programs: two network
# namespaces joined by two virtual cables, one named like Ethernet and one like
# Wi-Fi. Pulling a cable takes the interface down and its route away, just as a
# laptop does. Needs root. Prints a JSON summary; fails if anything is wrong.
#
#   sudo scripts/roam_test_linux.sh [rounds]
set -euo pipefail
cd "$(dirname "$0")/.."
ROUNDS=${1:-5}
BIN=${BIN:-target/release}
W=$(mktemp -d)
H=hwhost$$ C=hwlap$$
cleanup() {
  kill "${CPID:-}" "${HPID:-}" 2>/dev/null || true
  ip netns del $H 2>/dev/null || true
  ip netns del $C 2>/dev/null || true
  rm -rf "$W"
}
trap cleanup EXIT

ip netns add $H; ip netns add $C
# A "router": both cables end in one bridge on the host side.
ip -n $H link add br0 type bridge
ip -n $H addr add 192.168.77.1/24 dev br0
ip -n $H link set br0 up; ip -n $H link set lo up; ip -n $C link set lo up
i=0
for n in eth0 wlan0; do
  i=$((i + 1))
  ip -n $C link add $n type veth peer name p$n
  ip -n $C link set p$n netns $H
  ip -n $H link set p$n master br0; ip -n $H link set p$n up
  ip -n $C addr add 192.168.77.1$i/24 dev $n
done
on() {  # like DHCP plus route metrics: Ethernet is preferred while present
  ip -n $C link set "$1" up
  ip -n $C route replace 192.168.77.0/24 dev "$1" src 192.168.77.1$2 metric $((100 * $2))
  ip -n $C route del 192.168.77.0/24 dev "$1" metric 0 2>/dev/null || true
}
off() { ip -n $C link set "$1" down; }
on eth0 1; on wlan0 2

$BIN/homewire-host --dir "$W/h" init >/dev/null
$BIN/homewire-client --dir "$W/c" init >/dev/null
$BIN/homewire-client --dir "$W/c" trust add "$($BIN/homewire-host --dir "$W/h" fingerprint)" host
$BIN/homewire-host --dir "$W/h" trust add "$($BIN/homewire-client --dir "$W/c" fingerprint)" laptop
ip netns exec $H $BIN/homewire-host --dir "$W/h" run --source test >"$W/host.log" 2>&1 & HPID=$!
sleep 2
ip netns exec $C $BIN/homewire-client --dir "$W/c" connect 192.168.77.1 --headless --log-dir "$W/log" >"$W/client.log" 2>&1 & CPID=$!
sleep 6

for _ in $(seq "$ROUNDS"); do
  echo "unplug Ethernet, Wi-Fi is already up";      off eth0;             sleep 5
  echo "plug Ethernet back in";                     on eth0 1;            sleep 5
  echo "unplug Ethernet, Wi-Fi needs 3 s to join";  off wlan0; sleep 1; off eth0; sleep 3; on wlan0 2; sleep 5
  echo "back on Ethernet";                          on eth0 1;            sleep 4
done
# Everything off for longer than the connection survives.
echo "all links gone for 10 s"; off eth0; off wlan0; sleep 10; on eth0 1; on wlan0 2; sleep 6
kill -INT $CPID; wait $CPID || true
cp "$W/client.log" "${LOG:-/tmp/homewire-roam-client.log}"
cp "$W/log/homewire-client.jsonl" "${JSONL:-/tmp/homewire-roam.jsonl}"
$BIN/hwnet report "$W/log/homewire-client.jsonl"
python3 - "$W/log/homewire-client.jsonl" <<'P'
import json, sys, statistics as st
ev, sm = [], []
for l in open(sys.argv[1]):
    d = json.loads(l)
    (ev if "event" in d else sm).append(d.get("event", d))
gaps = [float(e["text"].split()[2]) for e in ev if e["text"].startswith("silence of")]
back = [float(e["text"].split()[2]) for e in ev if e["text"].startswith("back after")]
last = [s for s in sm if s["state"] == "connected"][-1]
out = {
  "link moves without disconnect": last["migrations"],
  "silences over 300 ms": gaps,
  "disconnects": last["disconnects"], "resumed": last["resumed"],
  "outages that needed a reconnect (ms)": back,
  "last reconnect (ms)": round(last["last_reconnect_ms"], 1),
  "final link": last["link_type"], "final fps": round(last["decode_fps"], 1),
}
print(json.dumps(out, indent=2))
ok = last["state"] == "connected" and last["link_type"] == "Ethernet" and last["disconnects"] == last["resumed"] and last["decode_fps"] > 5
sys.exit(0 if ok else 1)
P
