"""The part list during an update in which the controller reports part 1 as in use (order 2, 4, 3).
Run: QT_QPA_PLATFORM=offscreen python3 tests/gui/test_parts.py"""
import json, os, re, sys
here = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(here, "..", "..", "app"))
os.environ["QT_QPA_PLATFORM"] = "offscreen"
os.environ["XPADZAP_NO_POPUP"] = "1"
os.environ["XPADZAP_CORE"] = os.path.join(here, "fakecore.sh")
import main
from PyQt6.QtWidgets import QApplication

app = QApplication([])
w = main.XPadZapApp()
w.stage_n = w.stage_cur = w.stage_pct = 0
w.stage_failed = False
w.stage_done, w.stage_later = set(), set()
w.flash_buf, w.flash_next = "", 25

class Fake:
    def __init__(self): self.data = b""
    def readAllStandardOutput(self): d, self.data = self.data, b""; return d
fake = Fake()
def send(**e):
    fake.data = (json.dumps(e) + "\n").encode(); w.flash_read(fake)
def rows():
    return [re.sub("<[^>]+>", "", r) for r in w.stage_lbl.text().split("<br>")]
def block(no, done, total=100): send(event="block", stage_no=no, stage_count=3, done=done, total=total)

fails = []
def check(ok, what):
    print(("ok    " if ok else "FAIL  ") + what + ("" if ok else f"  {rows()} bar={w.pbar.value()}"))
    if not ok: fails.append(what)

w.pbar.setRange(0, 100)
send(event="start", stages=3, **{"from": "5.9", "to": "5.23"})
send(event="skipped", stage_no=1)
block(2, 50)
check("in use" in rows()[0] and "done" not in rows()[0], "a skipped part is not shown as done")
check("50%" in rows()[1] and "waiting" in rows()[2], "the part being written and the one waiting are right")
check(w.pbar.value() == 16, "progress counts only finished parts")
block(2, 100); send(event="matched", stage_no=2); send(event="skipped", stage_no=1); block(3, 50)
check("done" in rows()[1] and "50%" in rows()[2] and "in use" in rows()[0], "second round")
block(3, 100); send(event="matched", stage_no=3); block(1, 10)
check("10%" in rows()[0] and "done" in rows()[1] and "done" in rows()[2], "part 1 written last, others stay done")
check(w.pbar.value() == 70, "the bar does not go backwards")
sys.stdout.flush()
os._exit(1 if fails else 0)  # skip Qt teardown: the fake engine may still be running
