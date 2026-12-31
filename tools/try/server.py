"""Sets up a running server and uses it like an app: server.py MUSIC_FOLDER [ADDRESS]"""
import hashlib, json, os, sys, time, urllib.request, urllib.error

folder = os.path.abspath(sys.argv[1])
base = (sys.argv[2] if len(sys.argv) > 2 else "http://127.0.0.1:4747") + "/api/v1"
token = ""


def ask(method, path, body=None, raw=False, headers=None):
    h = {"content-type": "application/json", **(headers or {})}
    if token:
        h["authorization"] = "Bearer " + token
    r = urllib.request.Request(base + path, None if body is None else json.dumps(body).encode(), h, method=method)
    with urllib.request.urlopen(r, timeout=30) as f:
        data = f.read()
    return data if raw else (json.loads(data) if data else None)


def until(what, check, seconds=60):
    end = time.time() + seconds
    while time.time() < end:
        try:
            if v := check():
                return v
        except urllib.error.URLError:
            pass
        time.sleep(0.5)
    sys.exit("gave up waiting: " + what)


until("server answers", lambda: ask("GET", "/server"))
token = ask("POST", "/setup", {"username": "tester", "password": "correct horse", "server_name": "Test server"})["token"]
for name, kind in (("Music", "music"), ("Books", "audiobook")):
    ask("POST", "/admin/libraries", {"name": name, "path": os.path.join(folder, name), "kind": kind})
until("all files found", lambda: ask("GET", "/admin/status")["tracks"] == 4)
tracks = ask("GET", "/library")["tracks"]
print("address for apps:", ask("GET", "/admin/status")["network"]["home"])
print(len(tracks), "tracks:", sorted(t["title"] for t in tracks))
for t in tracks:
    if t["title"].startswith("Söng"):
        n = t["title"][-1]
        with open(os.path.join(folder, "Music", "Bløssom", "Ünder (Glass)", f"0{n} Söng {n}.flac"), "rb") as f:
            want = f.read()
        got = ask("GET", f"/tracks/{t['id']}/stream", raw=True)
        assert hashlib.sha256(got).digest() == hashlib.sha256(want).digest(), "the stream differs from the file"
        part = ask("GET", f"/tracks/{t['id']}/stream", raw=True, headers={"range": "bytes=1000-1999"})
        assert part == want[1000:2000], "the wrong part of the file"
        assert len(until("waveform", lambda: ask("GET", f"/tracks/{t['id']}/waveform", raw=True))) > 100
print("streams are identical to the files, and waveforms are there")

# A new file shows up by itself.
album = os.path.join(folder, "Music", "Bløssom", "Ünder (Glass)")
with open(os.path.join(album, "01 Söng 1.flac"), "rb") as a, open(os.path.join(album, "04 new.flac"), "wb") as b:
    b.write(a.read())
until("the new file is found", lambda: ask("GET", "/admin/status")["tracks"] == 5)
print("a new file was found by itself")
