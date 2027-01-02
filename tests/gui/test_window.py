"""Window tests with a fake engine (no controller needed). Run: QT_QPA_PLATFORM=offscreen python3 tests/gui/test_window.py"""
import os, re, sys, shutil, tempfile
here = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(here, "..", "..", "app"))
os.environ["QT_QPA_PLATFORM"] = "offscreen"
os.environ["XPADZAP_NO_POPUP"] = "1"
os.environ["XPADZAP_CORE"] = os.path.join(here, "fakecore.sh")
tmp = tempfile.mkdtemp(); os.environ["FAKE_DIR"] = tmp; os.environ["FAKE_FAILS"] = "2"
import main
from PyQt6.QtWidgets import QApplication
from PyQt6.QtCore import QTimer

app = QApplication([])
w = main.XPadZapApp(); w.show()
plain = lambda: re.sub("<[^>]+>", "", w.ctl_info.text())
seen = {}
def snap(name): seen[name] = (plain(), w.status_lbl.text(), (w.pbar.minimum(), w.pbar.maximum()))
poll = QTimer(); 
def watch():
    if "checking" not in seen and w.check_running():
        snap("checking")   # the first moment a check is actually running
poll.timeout.connect(watch); poll.start(100)
QTimer.singleShot(16000, lambda: snap("done"))
QTimer.singleShot(16500, app.quit)
app.exec()

fails = []
def check(ok, what):
    print(("ok    " if ok else "FAIL  ") + what)
    if not ok: fails.append(what)

check(w.windowTitle() == f"NerdZap - XPadZap v{main.APP_VERSION} ({main.APP_STAGE})", "window title shows version and stage")
check("checking" in seen and "Checking controller firmware" in seen["checking"][0] and seen["checking"][1] == "Checking controller firmware..." and seen["checking"][2] == (0, 0), "a check in progress is shown (text and moving bar)")
check("latest firmware" in seen["done"][0] and seen["done"][1] == "Ready" and seen["done"][2] == (0, 100), "result shown and indicator cleared")
times = [float(x) for x in open(os.path.join(tmp, "times")).read().split()]
gaps = [b - a for a, b in zip(times, times[1:])]
check(len(times) == 3, f"two failed tries then a good one (3 runs, got {len(times)})")
check(all(g >= 3.9 for g in gaps), f"each retry waits about 3 s after the last run ended (gaps {[round(g,1) for g in gaps]})")

def labels(pid, downgrade, versions, version, parts):
    """The Step 2 entries for a controller that reports an unfinished update."""
    d = dict(w.devices[0], pid=pid, downgrade=downgrade, offers=[{"file": v, "version": v, "direction": "", "downloaded": True, "corrupt": False} for v in versions])
    w.devices = [d]; w.sig = None
    w.exact = {main.dev_key(d): {"version": version, "unfinished": True, "parts": parts}}
    w.populate_versions()
    return [w.fw_drop.itemText(i) for i in range(w.fw_drop.count())]
part = lambda s, v: {"stage": s, "version": v}
got = labels("02ea", True, ["5.23.6", "3.1.1221"], "3.1.1221", [part(2, "3.1.1221"), part(3, "5.23.6")])
check(got == ["5.23.6 - Upgrade", "3.1.1221 - Partly installed"], f"unfinished One S upgrade does not call the old firmware the way to finish ({got})")
check("Update unfinished: part 2 is on 3.1.1221, part 3 is on 5.23.6" in plain(), "unfinished One S upgrade is shown")
got = labels("0b12", False, ["5.23.6", "5.13.3146"], "5.23.6", [part(2, "5.23.6"), part(3, "0.0.0")])
check(got == ["5.23.6 - Finish the update"], f"unfinished Series update is still offered as before ({got})")
shutil.rmtree(tmp, ignore_errors=True)
sys.exit(1 if fails else 0)
