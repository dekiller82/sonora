"""Uses the app by hand, and takes a picture of each step: app.py windows|android PICTURE_FOLDER"""
import subprocess, sys, time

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
        adb("shell", "input", "text", text.replace(" ", "%s"))

    def enter():
        adb("shell", "input", "keyevent", "66")

    def picture(path):
        with open(path, "wb") as f:
            f.write(adb("exec-out", "screencap", "-p"))

    size = adb("shell", "wm", "size").decode().split()[-1]
    address = "10.0.2.2"


def look(name, wait=2.0):
    global step
    time.sleep(wait)
    step += 1
    picture(f"{folder}/{step:02}-{name}.png")


print("screen", size)
look("start", 12)
write(address)
enter()
look("server", 4)
write("tester")
enter()
write("correct horse")
enter()
look("home", 8)
