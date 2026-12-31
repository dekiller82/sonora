#!/bin/bash
# Tries the direct connection between two pretend networks on this computer: nat.sh <home> <phone> [v6]
# Kinds: cone (usual home router), symmetric (a new port for every destination).
# REMEMBER=right: the app remembers where the server is, and there is no note for it. REMEMBER=old: it remembers another
# port, although it said otherwise. MOVE=1: the home gets another outside address after the server started.
# RESTART=5: the server starts again after that many seconds, and the app comes when the server is ready for it, or
# LATER seconds after the start. SLOW=60: every packet takes that many ms. NODES=400 DEAD=30: size of the BitTorrent
# network, and how many percent of it do not answer.
# Needs root. Everything is inside network namespaces, so nothing reaches the real network.
set -u
T=${TRY:-target/debug/examples/try}; D=$(mktemp -d); N=t$$
ns() { ip netns exec "$N$1" "${@:2}"; }
end() { for n in net hr h pr p; do ip netns pids "$N$n" 2>/dev/null | xargs -r kill; ip netns del "$N$n" 2>/dev/null; done; }
trap 'end; [ -n "${LINE:-}" ] && kill $LINE' EXIT
for n in net hr h pr p; do ip netns add "$N$n"; ns $n ip link set lo up; ns $n sysctl -qw net.ipv4.ip_forward=1; [ "${3:-}" = v6 ] && ns $n sysctl -qw net.ipv6.conf.all.forwarding=1; done
wire() { ip link add "$2" netns "$N$1" type veth peer name "$4" netns "$N$3"; ns "$1" ip link set "$2" up; ns "$3" ip link set "$4" up; }
if [ -n "${SLOW:-}" ]; then
  python3 "$(dirname "$0")/slow.py" "$SLOW" "${N}hr:wan=${N}net:home" "${N}pr:wan=${N}net:mobile" > "$D/slow" &
  LINE=$!
  for _ in $(seq 50); do [ -s "$D/slow" ] && break; sleep .1; done
  for w in "hr wan" "net home" "pr wan" "net mobile"; do ns ${w% *} ip link set ${w#* } up; done
else
  wire hr wan net home; wire pr wan net mobile
fi
wire h eth hr lan; wire p eth pr lan
ns net ip route add local 198.18.0.0/16 dev lo
ns net ip addr add 203.0.113.1/30 dev home; ns hr ip addr add 203.0.113.2/30 dev wan; ns hr ip route add default via 203.0.113.1
ns net ip addr add 203.0.113.5/30 dev mobile; ns pr ip addr add 203.0.113.6/30 dev wan; ns pr ip route add default via 203.0.113.5
ns hr ip addr add 192.168.1.1/24 dev lan; ns h ip addr add 192.168.1.10/24 dev eth; ns h ip route add default via 192.168.1.1
ns pr ip addr add 10.9.0.1/24 dev lan; ns p ip addr add 10.9.0.2/24 dev eth; ns p ip route add default via 10.9.0.1
router() { # namespace kind
  local how=masquerade; [ "$2" = symmetric ] && how="masquerade random,fully-random"
  ns "$1" nft -f - <<R
table inet r {
  chain out { type nat hook postrouting priority 100; meta nfproto ipv4 oifname wan $how; }
  chain in { type filter hook input priority 0; iifname wan ct state established,related accept; iifname wan drop; }
  chain through { type filter hook forward priority 0; policy drop; ct state established,related accept; iifname lan accept; }
}
R
}
router hr "$1"; router pr "$2"
if [ "${3:-}" = v6 ]; then
  ns net ip addr add 2a00:1::1/64 dev home nodad; ns hr ip addr add 2a00:1::2/64 dev wan nodad; ns hr ip -6 route add default via 2a00:1::1; ns net ip -6 route add 2a00:10::/64 via 2a00:1::2
  ns net ip addr add 2a00:2::1/64 dev mobile nodad; ns pr ip addr add 2a00:2::2/64 dev wan nodad; ns pr ip -6 route add default via 2a00:2::1; ns net ip -6 route add 2a00:20::/64 via 2a00:2::2
  ns hr ip addr add 2a00:10::1/64 dev lan nodad; ns h ip addr add 2a00:10::10/64 dev eth nodad; ns h ip -6 route add default via 2a00:10::1
  ns pr ip addr add 2a00:20::1/64 dev lan nodad; ns p ip addr add 2a00:20::2/64 dev eth nodad; ns p ip -6 route add default via 2a00:20::1
fi
ns net "$T" dht 198.18.0.1 "${NODES:-20}" > "$D/dht" 2>&1 &
for _ in $(seq 300); do [ -s "$D/dht" ] && break; sleep .1; done
if [ -n "${DEAD:-}" ]; then
  sleep 2
  gone=$(shuf -i 2-"$NODES" -n $((NODES * DEAD / 100)) | awk '{ printf "%s198.18.%d.%d", (NR > 1 ? ", " : ""), $1 / 256, $1 % 256 }')
  ns net nft -f - <<< "table ip g { set gone { type ipv4_addr; elements = { $gone }; }; chain c { type filter hook input priority 0; ip daddr @gone drop; }; }"
fi
[ -n "${REMEMBER:-}" ] && export KNOW=1
ns h "$T" server "$D/door" "$(head -1 "$D/dht")" > "$D/server" 2>&1 &
for _ in $(seq 100); do grep -q told=true "$D/server" && break; sleep .1; done
if [ -n "${MOVE:-}" ]; then
  ns net ip addr add 203.0.113.9/30 dev home; ns hr ip addr flush dev wan; ns hr ip addr add 203.0.113.10/30 dev wan; ns hr ip route add default via 203.0.113.9
  sleep "$MOVE"
fi
if [ -n "${RESTART:-}" ]; then
  cp "$D/door.spot" "$D/spot" 2>/dev/null
  pkill -f "$T server $D/door"; sleep "$RESTART"
  ns h "$T" server "$D/door" "$(head -1 "$D/dht")" > "$D/server" 2>&1 &
  if [ -n "${LATER:-}" ]; then sleep "$LATER"; else for _ in $(seq 300); do grep -q told=true "$D/server" && break; sleep .1; done; fi
  mv "$D/spot" "$D/door.spot" 2>/dev/null
fi
[ "${REMEMBER:-}" = old ] && sed -i -E 's/("at":\["[0-9.]+):[0-9]+/\1:1234/' "$D/door.spot"
ns p timeout 60 "$T" phone "$D/door" "$(head -1 "$D/dht")" ${REMEMBER:+"$D/door.spot"} > "$D/phone" 2>&1
echo "== home=$1 phone=$2 ${3:-}"; grep -v "^$" "$D/server" | tail -${LINES_SHOWN:-2}; cat "$D/phone"
