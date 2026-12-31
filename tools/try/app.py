"""Uses the app by hand, and takes a picture of each step: app.py windows|android PICTURE_FOLDER"""
import re, subprocess, sys, time
import xml.etree.ElementTree as xml

system, folder = sys.argv[1:]
step = 0

if system == "windows":
    import pyautogui

    pyautogui.FAILSAFE = False

    def tap(x, y):
        pyautogui.click(x, y)

    def write(text):
        pyautogui.write(text, interval=0.05)

    def enter():
        pyautogui.press("enter")

    def tab():
        pyautogui.press("tab")
        time.sleep(0.5)

    def picture(path):
        pyautogui.screenshot(path)

    size = pyautogui.size()
    address = "127.0.0.1"
else:

    def adb(*a):
        return subprocess.run(["adb", *a], check=True, capture_output=True).stdout

    def tap(x, y):
        adb("shell", "input", "tap", str(x), str(y))

    def write(text):
        for c in text:  # all at once is faster than any keyboard, and letters get lost
            adb("shell", "input", "text", c.replace(" ", "%s"))

    def enter():
        adb("shell", "input", "keyevent", "66")

    def picture(path):
        with open(path, "wb") as f:
            f.write(adb("exec-out", "screencap", "-p"))

    def nodes():
        adb("shell", "uiautomator", "dump", "/sdcard/ui.xml")
        for n in xml.fromstring(adb("exec-out", "cat", "/sdcard/ui.xml")).iter("node"):
            label = "FIELD" if n.get("class") == "android.widget.EditText" else " ".join((n.get("content-desc") or n.get("text") or "").split())
            if label:
                yield label, [int(v) for v in re.findall(r"\d+", n.get("bounds"))]

    def press(label, last=False):
        """Taps what a screen reader calls by this name."""
        for _ in range(10):
            found = [b for n, b in nodes() if n.startswith(label)]
            if found:
                a, b, c, d = found[-1 if last else 0]
                return tap((a + c) // 2, (b + d) // 2)
            time.sleep(1)
        print("NOT FOUND", label, "in", [n for n, _ in nodes()])

    def state():
        t = adb("shell", "dumpsys", "media_session").decode()
        t = t[t.find("app.sonora.sonora/") :]
        return re.search(r"state=(\w+)\(\d+\), position=(\d+)", t).groups(), re.search(r"description=(.*)", t)[1]

    size = adb("shell", "wm", "size").decode().split()[-1]
    address = "10.0.2.2"


def look(name, wait=2.0):
    global step
    time.sleep(wait)
    step += 1
    picture(f"{folder}/{step:02}-{name}.png")


print("screen", size)
look("start", 12)
if system == "windows":
    tab()  # to the server found on this network, or else to the address
    write(address)
    enter()
    look("server", 4)
    tab()  # to "Use a password instead"
    enter()
    time.sleep(2)
    tab()
else:
    press("FIELD")
    write(address)
    enter()
    look("server", 4)
    press("Use a password instead")
    time.sleep(2)
    press("FIELD")
write("tester")
tab() if system == "windows" else enter()
write("correct horse")
look("password", 1)
enter()
look("home", 8)

if system == "windows":
    tap(150, 332)
    look("album", 3)
    tap(386, 398)
    look("playing", 6)
else:
    print([n for n, _ in nodes()])
    press("Ünder (Glass)", last=True)
    look("album", 3)
    print([n for n, _ in nodes()])
    press("Download")
    press("No")  # looking for new versions, which the app asks after a while
    time.sleep(1)
    press("Play")
    look("playing", 6)
    print(state())
    x, y = (int(v) for v in size.split("x"))
    tap(x // 3, y * 873 // 1000)  # screen readers get no answer while things move
    look("player", 3)
    adb("shell", "input", "keyevent", "3")
    time.sleep(5)
    print("in the background", state())
    adb("shell", "cmd", "statusbar", "expand-notifications")
    look("notification", 2)
    adb("shell", "cmd", "statusbar", "collapse")
    adb("shell", "input", "keyevent", "87")
    time.sleep(3)
    print("next from a headset", state())
    subprocess.run(["pkill", "-x", "sonora-server"], check=True)
    time.sleep(2)
    adb("shell", "input", "keyevent", "87")
    time.sleep(4)
    print("next without the server", state())
    adb("shell", "am", "start", "-n", "app.sonora.sonora/.MainActivity")
    look("offline", 4)
    adb("shell", "am", "force-stop", "app.sonora.sonora")
    adb("shell", "am", "start", "-W", "-n", "app.sonora.sonora/.MainActivity")
    look("restarted-offline", 10)
    adb("shell", "input", "keyevent", "126")
    time.sleep(3)
    print("goes on after a restart", state())
