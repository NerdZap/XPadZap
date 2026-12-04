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
shutil.rmtree(tmp, ignore_errors=True)
sys.exit(1 if fails else 0)
