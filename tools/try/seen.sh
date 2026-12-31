#!/bin/bash
# Counts how many computers of a pretend BitTorrent network see the server's address: seen.sh <minutes> [server command]
# Needs root, ip and tcpdump. Everything is inside network namespaces, so nothing reaches the real network.
set -u
T=${TRY:-target/debug/examples/try}; M=$1; COUNT=${COUNT:-400}; D=$(mktemp -d); N=s$$
ns() { ip netns exec "$N$1" "${@:2}"; }
end() { for n in net h; do ip netns pids "$N$n" | xargs -r kill; ip netns del "$N$n"; done; }
trap end EXIT
for n in net h; do ip netns add "$N$n"; ns $n ip link set lo up; done
ip link add wan netns "${N}h" type veth peer name home netns "${N}net"
ns h ip addr add 203.0.113.2/30 dev wan; ns h ip link set wan up; ns net ip addr add 203.0.113.1/30 dev home; ns net ip link set home up
ns h ip route add default via 203.0.113.1
ns net ip route add local 198.18.0.0/16 dev lo
ns net "$T" dht 198.18.0.1 "$COUNT" > "$D/dht" 2>&1 &
for _ in $(seq 300); do [ -s "$D/dht" ] && break; sleep .2; done
ns h tcpdump -lnnttq -i wan "udp and src 203.0.113.2" > "$D/sent" 2>/dev/null &
sleep 1; START=$(date +%s)
ns h "$T" "${2:-server}" "$D/door" "$(head -1 "$D/dht")" > "$D/server" 2>&1 &
sleep "$((M * 60))"
awk -v s="$START" -v m="$M" '{ split($5, a, "."); ip = a[1]"."a[2]"."a[3]"."a[4]; t = $1 - s; n++; all[ip] = 1; if (t > 300) late[ip] = 1; if (t > m * 60 - 600) last[ip] = 1 }
  END { for (i in all) x++; for (i in late) y++; for (i in last) z++; print n " packets; computers that saw the address: " x " in all, " y+0 " after the first 5 minutes, " z+0 " in the last 10 minutes" }' "$D/sent"
