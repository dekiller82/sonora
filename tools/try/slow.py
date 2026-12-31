"""Joins pairs of network namespaces with lines that delay every packet: slow.py <ms> <ns>:<dev>=<ns>:<dev>..."""
import collections, fcntl, os, select, struct, sys, time

wait, ends = float(sys.argv[1]) / 1000, {}


def tun(at):
    ns, dev = at.split(":")
    with open(f"/var/run/netns/{ns}") as f:
        os.setns(f.fileno(), os.CLONE_NEWNET)
    fd = os.open("/dev/net/tun", os.O_RDWR | os.O_NONBLOCK)
    fcntl.ioctl(fd, 0x400454CA, struct.pack("16sH", dev.encode(), 0x1001))  # TUNSETIFF, IFF_TUN | IFF_NO_PI
    return fd


for pair in sys.argv[2:]:
    a, b = map(tun, pair.split("="))
    ends[a], ends[b] = b, a
print("ready", flush=True)
queue = collections.deque()
while True:
    left = max(0, queue[0][0] - time.monotonic()) if queue else None
    for fd in select.select(list(ends), [], [], left)[0]:
        for _ in range(64):
            try:
                queue.append((time.monotonic() + wait, ends[fd], os.read(fd, 65536)))
            except OSError:
                break
    while queue and queue[0][0] <= time.monotonic():
        _, fd, b = queue.popleft()
        try:
            os.write(fd, b)
        except OSError:
            pass
