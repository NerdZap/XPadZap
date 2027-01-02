import sys
import os
import json
import subprocess
import shutil
import time
import signal
import threading
import re
import html
from PyQt6.QtWidgets import (QApplication, QMainWindow, QLabel, QVBoxLayout, QWidget, QPushButton,
                             QLineEdit, QHBoxLayout, QFileDialog, QComboBox, QGroupBox, QCheckBox,
                             QProgressBar, QMessageBox, QGraphicsOpacityEffect, QTextEdit, QInputDialog, QDialog,
                             QScrollArea, QStackedWidget, QFrame)
from PyQt6.QtCore import Qt, QTimer, QPropertyAnimation, QObject, QUrl, pyqtSlot, QProcess, QSize, QByteArray, QRectF, QPointF, QProcessEnvironment
from PyQt6.QtGui import QIcon, QPixmap, QPainter, QDesktopServices, QColor, QPen, QBrush, QPolygonF

APP_VERSION = "0.1.1"
APP_STAGE = "Alpha"   # Alpha or Beta; shown in the window title and in About, next to the version
APP_TITLE = f"NerdZap - XPadZap v{APP_VERSION} ({APP_STAGE})"
RECOVERY_URL = "https://nerdzap.com/tools/xpadzap-info/#recovery"
CONTACT_URL = "https://nerdzap.com/contact/"
GOOD_INTENT = ("XPadZap has been developed with good intentions, as a free tool for the Linux community. "
               "I can't take responsibility for what happens to your controller, but I'm doing my best to make something good and useful.")
TOOL_URL = "https://nerdzap.com/tools/xpadzap/"


def get_resource_path(relative_path):
    """Absolute path to a bundled resource: works for dev and for PyInstaller."""
    try:
        base_path = sys._MEIPASS
    except Exception:
        base_path = os.path.dirname(os.path.abspath(__file__))
    return os.path.join(base_path, relative_path)


def xpadzap_data_dir():
    """Where XPadZap keeps its files (firmware, logs). Same rule as the engine: XDG_DATA_HOME if set and not empty."""
    xdg = os.environ.get("XDG_DATA_HOME", "").strip()
    if xdg:
        return os.path.join(xdg, "xpadzap")
    return os.path.join(os.path.expanduser("~"), ".local", "share", "xpadzap")


def system_env():
    """Environment for launching the system's own tools (xdg-open, systemd-inhibit, pkexec). PyInstaller points
    LD_LIBRARY_PATH at its bundled libraries, which makes system tools crash or silently fail: restore the user's
    original value. Qt and Python settings meant for this app are removed so they cannot leak into other programs."""
    env = os.environ.copy()
    orig = env.pop("LD_LIBRARY_PATH_ORIG", None)
    if orig:
        env["LD_LIBRARY_PATH"] = orig
    else:
        env.pop("LD_LIBRARY_PATH", None)
    for k in ("QT_PLUGIN_PATH", "QT_QPA_PLATFORM_PLUGIN_PATH", "QT_QPA_PLATFORM", "QT_QPA_PLATFORMTHEME",
              "QT_SCALE_FACTOR", "PYTHONHOME", "PYTHONPATH"):
        env.pop(k, None)
    return env


def qprocess_system_env():
    """system_env() as a QProcessEnvironment, for QProcess children that run the system's own tools."""
    qenv = QProcessEnvironment()
    for k, v in system_env().items():
        qenv.insert(k, v)
    return qenv


def is_steamos():
    try:
        with open("/etc/os-release") as f:
            return any(ln.strip().strip('"').lower() == "id=steamos" for ln in f)
    except Exception:
        return False


UDEV_RULE_NAME = "70-xpadzap.rules"
UDEV_RULE_BODY = (
    "# XPadZap: let the logged-in user talk to the Xbox controllers it knows over raw USB (and only those: keyboards, mice and\n"
    "# other Microsoft devices are not touched).\n"
    "# \"uaccess\" gives the active desktop user access on systemd and elogind systems (including SteamOS and Bazzite).\n"
    "# Product ids: 02ea One S, 0b12 Series X|S, 0b00 Elite Series 2, 0b0a Adaptive Controller, 0b17 / 0b1a / 0b32 other accessories.\n"
    "SUBSYSTEM==\"usb\", ENV{DEVTYPE}==\"usb_device\", ATTR{idVendor}==\"045e\", "
    "ATTR{idProduct}==\"02ea|0b00|0b0a|0b12|0b17|0b1a|0b32\", TAG+=\"uaccess\", MODE=\"0660\"{GROUP}\n"
)


def udev_rule_text(for_install=True):
    """The USB permission rule. The same text ships on the website as 70-xpadzap.rules (a test keeps them identical).
    Only on systems without logind/elogind, where 'uaccess' does nothing, a plugdev group is added if that group exists."""
    group = ""
    if for_install and not shutil.which("loginctl"):
        try:
            import grp
            grp.getgrnam("plugdev")
            group = ', GROUP="plugdev"'
        except Exception:
            pass
    return UDEV_RULE_BODY.replace("{GROUP}", group)


UDEV_APPLY_CMD = ("install -m 0644 \"$1\" /etc/udev/rules.d/" + UDEV_RULE_NAME +
                  " && udevadm control --reload && udevadm trigger --subsystem-match=usb --attr-match=idVendor=045e")


def battery_state():
    """(status, percent) of the laptop/handheld battery, or (None, None) on a desktop."""
    base = "/sys/class/power_supply"
    try:
        for n in os.listdir(base):
            d = os.path.join(base, n)
            with open(d + "/type") as f:
                if f.read().strip() != "Battery":
                    continue
            with open(d + "/status") as f:
                st = f.read().strip()
            with open(d + "/capacity") as f:
                return st, int(f.read().strip())
    except Exception:
        pass
    return None, None


def inhibit_prefix():
    """Command prefix that stops the computer sleeping or going idle while the update runs (empty if not possible)."""
    exe = shutil.which("systemd-inhibit")
    if not exe:
        return []
    base = [exe, "--what=sleep:idle", "--who=XPadZap", "--why=Updating controller firmware"]
    try:
        if subprocess.run(base + ["true"], timeout=4, capture_output=True, env=system_env()).returncode == 0:
            return base
    except Exception:
        pass
    return []


def core_path():
    """The XPadZap engine (Rust). Bundled next to the app; XPADZAP_CORE overrides for development."""
    for p in (os.environ.get("XPADZAP_CORE"), get_resource_path("xpadzap-core"),
              os.path.join(os.path.dirname(os.path.abspath(__file__)), "xpadzap-core"),
              os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "target", "release", "xpadzap"),
              os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "target", "debug", "xpadzap")):
        if p and os.path.isfile(p):
            return p
    return None


class LinkOpener(QObject):
    """Opens every http/https link in the app with the user's normal environment."""
    @pyqtSlot(QUrl)
    def open_url(self, url):
        target = url.toString()
        if not shutil.which("xdg-open"):
            self.cannot_open(target, "this system has no browser launcher (xdg-open)")
            return
        try:
            subprocess.Popen(["xdg-open", target], env=system_env(), stdin=subprocess.DEVNULL,
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
        except Exception as e:
            self.cannot_open(target, str(e))

    def cannot_open(self, target, why):
        print(f"Could not open link {target}: {why}")
        QMessageBox.information(None, "Open This Link Yourself",
                                f"XPadZap could not open your browser ({html.escape(why)}).<br><br>Please open this address yourself:<br><br><b>{html.escape(target)}</b>")


LEVEL_TEXT = {"verified": "", "limited": "", "unverified": "", "unsupported": "not supported yet"}
UNV_LEVELS = ("unverified", "limited")   # models XPadZap has not been proven on; the engine adds its own checks for these
BEER_PAGE = "https://www.buymeacoffee.com/nerdzap"


class BeerButton(QPushButton):
    """The persistent 'Buy me a beer' button: a plain yellow button that opens the Buy Me a Coffee page. It makes no network request."""
    H = 34

    def __init__(self):
        super().__init__("Buy me a beer")
        self.setCursor(Qt.CursorShape.PointingHandCursor)
        self.setFixedHeight(self.H)
        self.setToolTip("Buy me a beer (opens Buy Me a Coffee)")
        self.setStyleSheet("QPushButton { background-color: #FFDD00; color: #000; border-radius: 8px; padding: 0 14px; font-weight: 700; }"
                           "QPushButton:hover { background-color: #ffe94d; }")
        self.clicked.connect(lambda: QDesktopServices.openUrl(QUrl(BEER_PAGE)))


class ClickLabel(QLabel):
    """A wrapped label that toggles its checkbox when the text (not a link) is clicked."""
    def __init__(self, cb, text):
        super().__init__(text)
        self.cb = cb
        self.over_link = False
        self.setCursor(Qt.CursorShape.PointingHandCursor)
        self.linkHovered.connect(lambda u: setattr(self, "over_link", bool(u)))

    def mouseReleaseEvent(self, e):
        try:
            if not self.over_link and self.cb.isEnabled():
                self.cb.toggle()
        finally:
            super().mouseReleaseEvent(e)


def dev_key(d):
    """Identity of one controller connection (model + USB bus). The address is left out on purpose: a port reset can change it."""
    return (d.get("pid"), d.get("bus"))


def version_direction(current, target):
    """'upgrade' / 'downgrade' / 'same' from the controller's version and the target's A.B.C ('' if unreadable).
    Both full (5.23.6) -> compared in full. If only the USB major.minor is known (5.23), only that part is compared."""
    try:
        c = tuple(int(x) for x in str(current).split("."))
        t = tuple(int(x) for x in str(target).split("."))
    except Exception:
        return ""
    n = min(len(c), len(t), 3)
    if n < 2:
        return ""
    c, t = c[:n], t[:n]
    return "upgrade" if t > c else "downgrade" if t < c else "same"


DIR_TEXT = {"upgrade": "Upgrade", "downgrade": "Downgrade", "same": "Currently installed"}


class PadView(QWidget):
    """Draws the controller and lights up whatever is pressed or moved."""
    FACE = {"A": ("#3fb950", 0, 1), "B": ("#f85149", 1, 0), "X": ("#58a6ff", -1, 0), "Y": ("#d29922", 0, -1)}

    def __init__(self):
        super().__init__()
        self.state = {"buttons": [], "lx": 0, "ly": 0, "rx": 0, "ry": 0, "lt": 0, "rt": 0, "dx": 0, "dy": 0}
        self.setMinimumSize(460, 270)

    def set_state(self, st):
        self.state = st
        self.update()

    def paintEvent(self, _):
        p = QPainter(self)
        p.setRenderHint(QPainter.RenderHint.Antialiasing)
        w, h = self.width(), self.height()
        k = min(w / 460.0, h / 270.0)
        p.translate((w - 460 * k) / 2, (h - 270 * k) / 2)
        p.scale(k, k)
        st = self.state
        down = set(st["buttons"])
        edge, off, hot = QColor("#30363d"), QColor("#161b22"), QColor("#e67e22")
        f = p.font(); f.setPixelSize(12); p.setFont(f)

        def shape(name, x, y, rw, rh, label, round_=6):
            on = name in down
            p.setPen(QPen(hot if on else edge, 2))
            p.setBrush(QBrush(hot if on else off))
            p.drawRoundedRect(QRectF(x, y, rw, rh), round_, round_)
            p.setPen(QColor("#000" if on else "#8b949e"))
            p.drawText(QRectF(x, y, rw, rh), Qt.AlignmentFlag.AlignCenter, label)

        # triggers (fill shows how far they are pressed)
        for x, key, label in ((40, "lt", "LT"), (310, "rt", "RT")):
            p.setPen(QPen(edge, 2)); p.setBrush(QBrush(off)); p.drawRoundedRect(QRectF(x, 8, 110, 16), 5, 5)
            p.setPen(Qt.PenStyle.NoPen); p.setBrush(QBrush(hot)); p.drawRoundedRect(QRectF(x, 8, 110 * st[key], 16), 5, 5)
            p.setPen(QColor("#c9d1d9")); p.drawText(QRectF(x, 8, 110, 16), Qt.AlignmentFlag.AlignCenter, f"{label} {int(st[key] * 100)}%")
        shape("LB", 40, 30, 110, 22, "LB")
        shape("RB", 310, 30, 110, 22, "RB")

        def stick(cx, cy, vx, vy, name):
            on = name in down
            p.setPen(QPen(hot if on else edge, 3)); p.setBrush(QBrush(off)); p.drawEllipse(QRectF(cx - 36, cy - 36, 72, 72))
            p.setPen(Qt.PenStyle.NoPen); p.setBrush(QBrush(hot if on else QColor("#8b949e")))
            p.drawEllipse(QRectF(cx + vx * 26 - 10, cy + vy * 26 - 10, 20, 20))
            p.setPen(QColor("#8b949e")); p.drawText(QRectF(cx - 36, cy + 38, 72, 16), Qt.AlignmentFlag.AlignCenter, name)
        stick(110, 108, st["lx"], st["ly"], "LS")
        stick(290, 200, st["rx"], st["ry"], "RS")

        # d-pad
        cx, cy = 170, 200
        for dx, dy in ((0, -1), (0, 1), (-1, 0), (1, 0)):
            on = (dx and st["dx"] == dx) or (dy and st["dy"] == dy)
            p.setPen(QPen(hot if on else edge, 2)); p.setBrush(QBrush(hot if on else off))
            p.drawRoundedRect(QRectF(cx + dx * 24 - 11, cy + dy * 24 - 11, 22, 22), 4, 4)

        # face buttons
        for name, (col, dx, dy) in self.FACE.items():
            on = name in down
            x, y = 352 + dx * 26, 108 + dy * 26
            p.setPen(QPen(QColor(col), 2)); p.setBrush(QBrush(QColor(col) if on else off))
            p.drawEllipse(QRectF(x - 13, y - 13, 26, 26))
            p.setPen(QColor("#000" if on else col)); p.drawText(QRectF(x - 13, y - 13, 26, 26), Qt.AlignmentFlag.AlignCenter, name)

        # centre buttons
        shape("View", 160, 100, 58, 26, "View", 13)
        shape("Menu", 242, 100, 58, 26, "Menu", 13)
        shape("Guide", 203, 56, 54, 30, "Xbox", 15)
        p.end()


class PadTester(QDialog):
    """Live controller test with vibration, like the Xbox Accessories app."""

    def __init__(self, parent, core, pid):
        super().__init__(parent)
        self.setWindowTitle("Test Controller")
        self.core = core
        self.pid = pid
        self.buf = ""
        self.can_rumble = False
        self.waiting = False
        self.last_detail = ""
        self.closing = False
        v = QVBoxLayout(self)
        self.view = PadView()
        v.addWidget(self.view, 1)
        self.info = QLabel("Starting...")
        self.info.setWordWrap(True)
        self.info.setStyleSheet("color: #8b949e;")
        v.addWidget(self.info)
        row = QHBoxLayout()
        self.vib = QPushButton("Vibrate")
        self.left = QPushButton("Left motor")
        self.right = QPushButton("Right motor")
        close = QPushButton("Close")
        for b in (self.vib, self.left, self.right):
            b.setEnabled(False)
            row.addWidget(b)
        row.addStretch()
        row.addWidget(close)
        v.addLayout(row)
        self.vib.clicked.connect(lambda: self.rumble(52000, 52000))
        self.left.clicked.connect(lambda: self.rumble(52000, 0))
        self.right.clicked.connect(lambda: self.rumble(0, 52000))
        close.clicked.connect(self.close)
        self.proc = QProcess(self)
        self.proc.readyReadStandardOutput.connect(self.read)
        self.proc.finished.connect(self.ended)
        self.retry = QTimer(self)
        self.retry.setInterval(1000)
        self.retry.timeout.connect(self.try_start)
        self.try_start()
        self.resize(520, 400)

    def try_start(self):
        """(Re)start the reader. Used at the start and again every second while the controller is unplugged."""
        if self.closing or self.proc.state() != QProcess.ProcessState.NotRunning:
            return
        self.buf = ""
        self.proc.start(self.core, ["pad", self.pid] if self.pid else ["pad"])

    def rumble(self, strong, weak):
        cmd = json.dumps({"rumble": {"strong": strong, "weak": weak, "ms": 500}}) + "\n"
        self.proc.write(cmd.encode())

    def read(self):
        self.buf += bytes(self.proc.readAllStandardOutput()).decode("utf-8", "replace")
        while "\n" in self.buf:
            ln, self.buf = self.buf.split("\n", 1)
            try:
                j = json.loads(ln)
            except Exception:
                continue
            if "state" in j:
                self.view.set_state(j["state"])
            elif j.get("event") == "ready":
                self.waiting = False
                self.retry.stop()
                self.can_rumble = bool(j.get("rumble"))
                for b in (self.vib, self.left, self.right):
                    b.setEnabled(self.can_rumble)
                log = getattr(self.parent(), "log", None)
                if callable(log):
                    log(f"Test Controller is reading {j.get('name', 'a controller')} ({j.get('path', '?')}, {j.get('pid', '?')})")
                msg = f"Reading: {j.get('name', 'controller')}. Press buttons and move the sticks."
                if not self.can_rumble:
                    msg += " Vibration is not available on this connection."
                missing = [str(x) for x in (j.get("missing") or [])]
                if callable(log):
                    log(f"Test Controller: input bus {j.get('bus', '?')}, keys the system reports for it: {j.get('keys', '?')}" + (f"; NOT reported: {', '.join(missing)}" if missing else ""))
                if missing:
                    msg += " The system's driver does not report " + ", ".join(missing) + " for this controller, so those cannot light up here. Unplug it, plug it back in and open this window again."
                self.info.setText(msg)
            elif j.get("event") == "unmapped_key":
                log = getattr(self.parent(), "log", None)
                if callable(log):
                    log(f"Test Controller: the controller sent a button code this window does not draw: 0x{j.get('code', '?')}")
            elif j.get("event") == "rumble_failed":
                self.info.setText("The controller did not accept the vibration command: " + j.get("text", ""))
            elif "error" in j:
                text = str(j["error"])
                text = text[:1].upper() + text[1:].rstrip(".") + ". This window keeps trying and will connect by itself."
                self.info.setText(text)
                self.waiting = True
                detail = str(j.get("detail", ""))
                log = getattr(self.parent(), "log", None)
                if detail and detail != self.last_detail and callable(log):
                    log("Test Controller couldn't find the controller: " + detail)
                self.last_detail = detail

    def ended(self, *_):
        if self.closing:
            return
        if not self.waiting:
            lost = self.info.text() or "The controller stopped answering."
            if lost.startswith("Starting"):
                lost = "Could not read the controller."
            self.info.setText(lost[:1].upper() + lost[1:].rstrip(".") + ". Plug it back in and this window will reconnect by itself.")
            self.waiting = True
        self.view.set_state({"buttons": [], "lx": 0, "ly": 0, "rx": 0, "ry": 0, "lt": 0, "rt": 0, "dx": 0, "dy": 0})
        for b in (self.vib, self.left, self.right):
            b.setEnabled(False)
        self.retry.start()

    def closeEvent(self, e):
        self.closing = True
        self.retry.stop()
        if self.proc.state() != QProcess.ProcessState.NotRunning:
            self.proc.write(b'{"quit":true}\n')
            if not self.proc.waitForFinished(500):
                self.proc.kill()
                self.proc.waitForFinished(500)
        e.accept()


class XPadZapApp(QMainWindow):
    def __init__(self):
        super().__init__()
        self.setWindowTitle(APP_TITLE)
        self.resize(640, 600)

        # drawn as a shape, not a character, so it never depends on an emoji font being installed
        pixmap = QPixmap(64, 64)
        pixmap.fill(Qt.GlobalColor.transparent)
        painter = QPainter(pixmap)
        painter.setRenderHint(QPainter.RenderHint.Antialiasing)
        painter.setPen(Qt.PenStyle.NoPen)
        painter.setBrush(QBrush(QColor("#f5a623")))
        painter.drawPolygon(QPolygonF([QPointF(37, 3), QPointF(13, 36), QPointF(29, 36),
                                       QPointF(25, 61), QPointF(51, 26), QPointF(35, 26)]))
        painter.end()
        self.setWindowIcon(QIcon(pixmap))

        self.devices = []
        self.check_proc = None
        self.fw_dir = ""
        self.status_proc = None
        self.dl_proc = None
        self.dl_buf = ""
        self.dl_file = None
        self.manual_result = None
        self.sig = None
        self.busy = False
        self.flash_proc = None
        self.flash_buf = ""
        self.flash_enabled = False

        self.setStyleSheet("""
            QMainWindow, QDialog, QMessageBox { background-color: #0b0e14; }
            QWidget { color: #c9d1d9; font-family: 'Segoe UI', sans-serif; font-size: 13px; }
            QGroupBox { border: 1px solid #30363d; border-radius: 8px; margin-top: 15px; font-weight: bold; color: #e67e22; }
            QGroupBox::title { subcontrol-origin: margin; left: 10px; padding: 0 5px; }
            QLineEdit { background-color: #161b22; border: 1px solid #30363d; padding: 6px; border-radius: 4px; color: #fff; }
            QPushButton { background-color: #e67e22; color: white; border-radius: 6px; padding: 8px 15px; font-weight: bold; border: 1px solid transparent; }
            QPushButton:hover { background-color: #f39c12; }
            QPushButton:pressed { background-color: #d35400; padding: 10px 13px; }
            QPushButton:disabled { background-color: #30363d; color: #8b949e; }
            QPushButton#startBtn { font-size: 16px; color: #000; background-color: #e67e22; }
            QPushButton#startBtn:hover { background-color: #f39c12; }
            QPushButton#startBtn:pressed { background-color: #d35400; padding-top: 10px; }
            QPushButton#startBtn:disabled { color: #fff; background-color: #30363d; }
            QPushButton#aboutBtn { background-color: #30363d; color: #c9d1d9; border-radius: 4px; padding: 4px 10px; font-weight: normal; }
            QPushButton#aboutBtn:hover { background-color: #4b535d; }
            QPushButton#aboutBtn:pressed { background-color: #21262d; }
            QPushButton.infoBtn { background-color: #30363d; color: #8b949e; border-radius: 10px; font-weight: bold; padding: 0; font-family: serif; }
            QPushButton.infoBtn:hover { background-color: #4b535d; color: #fff; }
            QComboBox { background-color: #161b22; border: 1px solid #30363d; padding: 5px; border-radius: 4px; color: #fff; min-width: 200px; }
            QComboBox QAbstractItemView { background-color: #161b22; selection-background-color: #e67e22; color: #fff; outline: 0; }
            QProgressBar { border: 1px solid #30363d; border-radius: 5px; text-align: center; background-color: #161b22; height: 14px; }
            QProgressBar::chunk { background-color: #e67e22; }
            QCheckBox { spacing: 8px; }
            QScrollArea { border: none; background: transparent; }
            QScrollArea > QWidget > QWidget { background: transparent; }
            QScrollBar:vertical { background: transparent; width: 10px; margin: 0; }
            QScrollBar::handle:vertical { background: #30363d; border-radius: 5px; min-height: 30px; }
            QScrollBar::handle:vertical:hover { background: #4b535d; }
            QScrollBar::add-line:vertical, QScrollBar::sub-line:vertical { height: 0; }
            QScrollBar::add-page:vertical, QScrollBar::sub-page:vertical { background: transparent; }
        """)

        self.central = QWidget()
        self.setCentralWidget(self.central)
        self.layout = QVBoxLayout(self.central)

        # HEADER
        header_h = QHBoxLayout()
        header_h.setContentsMargins(5, 0, 5, 0)
        logo_lbl = QLabel("<a href='https://nerdzap.com' style='text-decoration: none;'><span style='color: white;'>NERD</span><span style='color: #e67e22;'>ZAP</span></a>"
                          "<span style='color: #8b949e; font-size: 14px; font-weight: normal; letter-spacing: 0;'>&nbsp;&nbsp;XPadZap</span>")
        logo_lbl.setStyleSheet("font-size: 26px; font-weight: 900; font-family: 'Arial Black', 'Segoe UI Black', sans-serif; letter-spacing: -1px;")
        logo_lbl.setAlignment(Qt.AlignmentFlag.AlignLeft | Qt.AlignmentFlag.AlignVCenter)
        logo_lbl.setOpenExternalLinks(True)
        logo_lbl.setTextInteractionFlags(Qt.TextInteractionFlag.LinksAccessibleByMouse)
        about_b = QPushButton("About")
        about_b.setObjectName("aboutBtn")
        about_b.setFixedWidth(70)
        about_b.clicked.connect(self.show_about)
        header_h.addWidget(logo_lbl)
        header_h.addStretch()
        self.beer_b = BeerButton()
        header_h.addWidget(self.beer_b)
        header_h.addSpacing(8)
        header_h.addWidget(about_b)
        self.layout.addLayout(header_h)
        self.stack = QStackedWidget()
        self.setup_page = QWidget()
        s_layout = QVBoxLayout(self.setup_page)
        s_layout.setContentsMargins(0, 0, 4, 0)
        self.flash_banner = QLabel("<div style='font-size: 17px;'>DO NOT UNPLUG THE CONTROLLER</div>"
                                   "<div style='font-size: 13px;'>DO NOT CLOSE THIS WINDOW OR PUT THE DEVICE TO SLEEP</div>"
                                   "<div style='font-size: 11px; font-weight: normal;'>It takes a few minutes and the controller restarts several times.</div>")
        self.flash_banner.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self.flash_banner.setStyleSheet("background-color: #5c1111; color: #ffb4ae; border: 2px solid #f85149; border-radius: 6px; padding: 8px; font-weight: 900;")
        self.flash_banner.hide()
        
        self.resume_lbl = QLabel("")
        self.resume_lbl.setWordWrap(True)
        self.resume_lbl.setStyleSheet("background-color: #3d2a0a; color: #e3b341; border: 1px solid #e3b341; border-radius: 6px; padding: 6px;")
        self.resume_lbl.hide()
        s_layout.addWidget(self.resume_lbl)
        self.test_banner = QPushButton("Early software, use at your own risk. Click to read.")
        self.test_banner.setCursor(Qt.CursorShape.PointingHandCursor)
        self.test_banner.setFlat(True)
        self.test_banner.setToolTip("Open the early software notice again")
        self.test_banner.setStyleSheet("QPushButton { background-color: #3d1d0a; color: #e67e22; border: 1px solid #e67e22; border-radius: 6px; padding: 3px 8px; font-weight: bold; text-align: center; }"
                                       "QPushButton:hover { background-color: #4d2610; }")
        self.test_banner.clicked.connect(self.early_software_popup)
        self.test_banner.hide()
        s_layout.addWidget(self.test_banner)

        # STEP 1: controller
        ctl_g = QGroupBox("Step 1: Controller")
        ctl_v = QVBoxLayout()
        ctl_h = QHBoxLayout()
        self.ctl_drop = QComboBox()
        self.ctl_drop.addItem("Looking for controllers...")
        self.ctl_drop.currentIndexChanged.connect(self.populate_versions)
        self.refresh_b = QPushButton("Refresh")
        self.refresh_b.clicked.connect(self.poll_status)
        ctl_h.addWidget(self.ctl_drop, 4)
        ctl_h.addWidget(self.refresh_b, 1)
        self.ctl_info = QLabel("Plug your Xbox controller in with a USB cable.")
        self.ctl_info.setWordWrap(True)
        self.ctl_info.setTextFormat(Qt.TextFormat.RichText)
        self.ctl_info.setStyleSheet("color: #8b949e;")
        ctl_v.addLayout(ctl_h)
        info_h = QHBoxLayout()
        self.test_b = QPushButton("Test Controller")
        self.test_b.setEnabled(False)
        self.test_b.setToolTip("Check the buttons, sticks, triggers and vibration")
        self.test_b.clicked.connect(self.open_tester)
        btn_v = QVBoxLayout()
        btn_v.setSpacing(6)
        btn_v.addWidget(self.test_b)
        btn_v.addStretch(1)
        info_h.addWidget(self.ctl_info, 1)
        info_h.addLayout(btn_v)
        ctl_v.addLayout(info_h)
        self.exact_lbl = QLabel("<a href='read' style='color:#e67e22;'>Check the controller firmware again</a>")
        self.exact_lbl.setTextFormat(Qt.TextFormat.RichText)
        self.exact_lbl.setToolTip("Asks the controller for its full firmware version. The controller is restarted afterwards, so other programs can lose it for a few seconds.")
        self.exact_lbl.linkActivated.connect(lambda _u: self.read_exact_now(again=True))
        self.exact_lbl.hide()
        ctl_v.addWidget(self.exact_lbl)
        self.perm_btn = QPushButton("Allow XPadZap to use the controller (one-time setup)")
        self.perm_btn.setToolTip("Installs a small USB permission file (70-xpadzap.rules) for your Xbox controllers. You will be asked for your password.")
        self.perm_btn.clicked.connect(self.install_udev_rules)
        self.perm_btn.hide()
        ctl_v.addWidget(self.perm_btn)
        ctl_g.setLayout(ctl_v)
        s_layout.addWidget(ctl_g)

        # STEP 2: firmware version
        fw_g = QGroupBox("Step 2: Firmware Version")
        self.fw_g = fw_g
        fw_v = QVBoxLayout()
        fw_h = QHBoxLayout()
        self.fw_drop = QComboBox()
        self.fw_drop.addItem("Waiting for a controller...")
        self.fw_drop.currentIndexChanged.connect(self.on_version_changed)
        self.dl_btn = QPushButton("Download")
        self.dl_btn.setEnabled(False)
        self.dl_btn.clicked.connect(self.start_download)
        self.dl_btn.setToolTip("Download this firmware from Microsoft's server and check its checksum")
        self.ctl_drop.setToolTip("Xbox controllers connected by USB cable")
        self.fw_drop.setToolTip("Firmware versions this controller can use")
        self.fw_off = QLineEdit("Not used: you are installing your own file from Step 3")
        self.fw_off.setReadOnly(True)
        self.fw_off.hide()
        fw_h.addWidget(self.fw_drop, 4)
        fw_h.addWidget(self.fw_off, 4)
        fw_h.addWidget(self.dl_btn, 1)
        self.fw_note = QLabel("Files come straight from Microsoft's servers and are checked before they can be used.")
        self.fw_note.setWordWrap(True)
        self.fw_note.setStyleSheet("color: #8b949e; font-size: 11px; font-weight: normal;")
        fw_v.addLayout(fw_h)
        fw_v.addWidget(self.fw_note)
        fw_g.setLayout(fw_v)
        s_layout.addWidget(fw_g)

        # STEP 3: advanced manual file
        man_g = QGroupBox("Step 3: Your Own Firmware File (Advanced)")
        man_v = QVBoxLayout()
        man_top = QHBoxLayout()
        self.man_cb = QCheckBox("Use my own .bin file instead (Danger!)")
        self.man_cb.setStyleSheet("color: #8b949e; font-weight: normal; font-size: 11px;")
        self.man_cb.stateChanged.connect(self.handle_manual_toggle)
        man_info_b = QPushButton("i")
        man_info_b.setFixedSize(20, 20)
        man_info_b.setProperty("class", "infoBtn")
        man_info_b.clicked.connect(self.show_manual_info)
        man_top.addWidget(self.man_cb)
        man_top.addWidget(man_info_b)
        man_top.addStretch()
        man_h = QHBoxLayout()
        self.man_input = QLineEdit()
        self.man_input.setPlaceholderText("Select a firmware .bin file...")
        self.man_input.setReadOnly(True)
        self.man_browse = QPushButton("Browse")
        self.man_browse.clicked.connect(self.browse_manual)
        man_h.addWidget(self.man_input)
        man_h.addWidget(self.man_browse)
        self.man_result = QLabel("")
        self.man_result.setWordWrap(True)
        self.man_result.setTextFormat(Qt.TextFormat.RichText)
        man_v.addLayout(man_top)
        man_v.addLayout(man_h)
        man_v.addWidget(self.man_result)
        man_g.setLayout(man_v)
        s_layout.addWidget(man_g)
        self.man_input.setEnabled(False)
        self.man_browse.setEnabled(False)
        self.man_result.hide()

        # STEP 4: safety
        safe_g = QGroupBox("Step 4: Safety")
        safe_v = QVBoxLayout()
        safe_h = QHBoxLayout()
        self.ack_cb = QCheckBox()
        self.ack_cb.stateChanged.connect(self.check_ready_state)
        ack_txt = ClickLabel(self.ack_cb,
            "I understand this is early software. If something goes wrong during an update, my controller could stop working, and I accept the risk. "
            f"Don't unplug it or let anything interrupt the update. <a href='{RECOVERY_URL}' style='color:#e67e22;'>Recovery guide</a>")
        ack_txt.setWordWrap(True)
        ack_txt.setTextFormat(Qt.TextFormat.RichText)
        ack_txt.linkActivated.connect(lambda u: QDesktopServices.openUrl(QUrl(u)))
        ack_txt.setStyleSheet("font-weight: normal;")
        safe_info_b = QPushButton("i")
        safe_info_b.setFixedSize(20, 20)
        safe_info_b.setProperty("class", "infoBtn")
        safe_info_b.clicked.connect(self.show_risks)
        safe_h.addWidget(self.ack_cb, 0, Qt.AlignmentFlag.AlignTop)
        safe_h.addWidget(ack_txt, 1)
        safe_h.addWidget(safe_info_b, 0, Qt.AlignmentFlag.AlignTop)
        safe_v.addLayout(safe_h)
        safe_g.setLayout(safe_v)
        s_layout.addWidget(safe_g)

        s_layout.addStretch(1)

        self.scroll = QScrollArea()
        self.scroll.setWidgetResizable(True)
        self.scroll.setFrameShape(QFrame.Shape.NoFrame)
        self.scroll.setHorizontalScrollBarPolicy(Qt.ScrollBarPolicy.ScrollBarAlwaysOff)
        self.scroll.setWidget(self.setup_page)

        # PROGRESS PAGE (shown while the controller is being updated, like WinZapGo's dashboard)
        self.dash_page = QWidget()
        d_layout = QVBoxLayout(self.dash_page)
        d_layout.setContentsMargins(0, 0, 0, 0)
        d_layout.addWidget(self.flash_banner)
        d_layout.addStretch(1)
        self.dash_title = QLabel("")
        self.dash_title.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self.dash_title.setStyleSheet("font-size: 20px; font-weight: bold; color: #e67e22;")
        d_layout.addWidget(self.dash_title)
        self.dev_lbl = QLabel("")
        self.dev_lbl.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self.dev_lbl.setTextFormat(Qt.TextFormat.RichText)
        self.dev_lbl.setStyleSheet("font-size: 13px; color: #c9d1d9; margin-top: 4px;")
        d_layout.addWidget(self.dev_lbl)
        self.stage_lbl = QLabel("")
        self.stage_lbl.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self.stage_lbl.setTextFormat(Qt.TextFormat.RichText)
        self.stage_lbl.setStyleSheet("font-size: 14px; margin-top: 10px;")
        d_layout.addWidget(self.stage_lbl)
        self.elapsed_lbl = QLabel("")
        self.elapsed_lbl.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self.elapsed_lbl.setStyleSheet("color: #8b949e; font-size: 12px; margin-top: 8px;")
        d_layout.addWidget(self.elapsed_lbl)
        self.dash_test_b = QPushButton("Test Controller")
        self.dash_test_b.setFixedWidth(180)
        self.dash_test_b.clicked.connect(self.open_tester)
        self.dash_test_b.hide()
        d_layout.addWidget(self.dash_test_b, 0, Qt.AlignmentFlag.AlignCenter)
        d_layout.addStretch(1)
        self.log_box = QTextEdit()
        self.log_box.setReadOnly(True)
        self.log_box.setStyleSheet("background-color: #0d1117; color: #c9d1d9; font-family: monospace; font-size: 11px; border: 1px solid #30363d;")
        self.log_box.hide()
        d_layout.addWidget(self.log_box, 2)

        self.stack.addWidget(self.scroll)
        self.stack.addWidget(self.dash_page)
        self.layout.addWidget(self.stack, 1)

        # STATUS + PROGRESS + MAIN BUTTON (always visible)
        status_h = QHBoxLayout()
        status_h.addWidget(QLabel(""), 1)
        self.status_lbl = QLabel("Ready")
        self.status_lbl.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self.status_lbl.setWordWrap(True)
        status_h.addWidget(self.status_lbl, 4)
        right_h = QHBoxLayout()
        right_h.addStretch()
        self.term_btn = QPushButton("Show Log")
        self.term_btn.setStyleSheet("background: transparent; color: #8b949e; border: none; text-decoration: underline; font-weight: normal; font-size: 11px;")
        self.term_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self.term_btn.hide()
        self.term_btn.clicked.connect(self.toggle_log)
        right_h.addWidget(self.term_btn)
        status_h.addLayout(right_h, 1)
        self.layout.addLayout(status_h)
        self.pbar = QProgressBar()
        self.layout.addWidget(self.pbar)
        self.start_b = QPushButton("Install Firmware")
        self.start_b.setObjectName("startBtn")
        self.start_b.setFixedHeight(50)
        self.start_b.clicked.connect(self.on_start_clicked)
        self.layout.addWidget(self.start_b)
        self.start_mode = "install"
        self.dot_timer = QTimer(self)
        self.dot_timer.timeout.connect(self.update_dots)
        self.dots = 0
        self._fitted = False
        self.stage_n = 0
        self.stage_cur = 0
        self.stage_pct = 0

        # Same width for every button in the right-hand column so they line up across the steps.
        for b in (self.refresh_b, self.test_b, self.dl_btn, self.man_browse):
            b.setFixedWidth(150)
        for c in (self.ctl_drop, self.fw_drop):
            c.setSizeAdjustPolicy(QComboBox.SizeAdjustPolicy.AdjustToMinimumContentsLengthWithIcon)
            c.setMinimumContentsLength(18)
        self.ctl_info.setAlignment(Qt.AlignmentFlag.AlignTop | Qt.AlignmentFlag.AlignLeft)
        self.ctl_info.setMinimumHeight(self.ctl_info.fontMetrics().lineSpacing() * 2 + 4)

        self.setMinimumSize(620, 460)
        self.core = core_path()
        if not self.core:
            QTimer.singleShot(200, lambda: QMessageBox.critical(self, "Engine Missing",
                "The XPadZap engine (xpadzap-core) was not found next to the app. Please download XPadZap again."))
        self.timer = QTimer(self)
        self.timer.timeout.connect(self.poll_status)
        self.exact = {}          # dev_key -> exact firmware read from the controller itself (once per connection)
        self.seen = {}           # dev_key -> consecutive status checks that saw it
        self.missed = {}         # dev_key -> consecutive status checks that did not
        self.cat_info = {}
        self.timer.start(2000)
        self.poll_status()
        self.refresh_catalogue()
        self.check_ready_state()
        self.quit_after = False
        self.install_signal_guard()

    # ---------- log ----------
    def log(self, text):
        self.log_box.append(f"[{time.strftime('%H:%M:%S')}] {text}")
        try:   # the same lines, with the date, in a file that stays on this computer (for bug reports); never blocks the window
            with open(os.path.join(xpadzap_data_dir(), "xpadzap.log"), "a", encoding="utf-8") as lf:
                lf.write(f"{time.strftime('%Y-%m-%d %H:%M:%S')} {text}\n")
        except Exception:
            pass
        self.log_box.verticalScrollBar().setValue(self.log_box.verticalScrollBar().maximum())

    def fit_window(self):
        """Once, at start: size the window so the setup page fits without a scrollbar, as far as the screen allows.
        After that the window is the user's; the setup page scrolls if it is made smaller."""
        if self._fitted:
            return
        self._fitted = True
        lay = self.setup_page.layout()
        w = max(self.scroll.viewport().width(), 300)
        content = lay.totalHeightForWidth(w) if lay.hasHeightForWidth() else self.setup_page.sizeHint().height()
        want = content + (self.height() - self.scroll.viewport().height())
        scr = self.screen()
        avail = scr.availableGeometry().height() if scr else 800
        want = max(self.minimumHeight(), min(want, avail - 90))
        if want != self.height():
            self.resize(self.width(), want)

    def grow_window(self):
        """Make the window taller (never shorter) so the whole setup page is visible, as far as the screen allows."""
        lay = self.setup_page.layout()
        w = max(self.scroll.viewport().width(), 300)
        content = lay.totalHeightForWidth(w) if lay.hasHeightForWidth() else self.setup_page.sizeHint().height()
        want = content + (self.height() - self.scroll.viewport().height())
        scr = self.screen()
        avail = scr.availableGeometry().height() if scr else 800
        want = min(want, avail - 90)
        if want > self.height():
            self.resize(self.width(), want)

    def toggle_log(self):
        if self.log_box.isHidden():
            self.log_box.show()
            self.term_btn.setText("Hide Log")
        else:
            self.log_box.hide()
            self.term_btn.setText("Show Log")

    def on_start_clicked(self):
        if self.start_mode == "return":
            self.reset_ui()
        elif self.start_mode == "install":
            self.start_install()

    def update_dots(self):
        self.dots = (self.dots + 1) % 4
        self.start_b.setText(f"UPDATE IN PROGRESS{'.' * self.dots}")
        secs = int(time.time() - getattr(self, "upd_t0", time.time()))
        self.elapsed_lbl.setText(f"Time so far: {secs // 60}:{secs % 60:02d}. This usually takes 3 to 5 minutes.")

    def render_stages(self):
        rows = []
        finished = self.stage_cur > self.stage_n
        for i in range(1, self.stage_n + 1):
            if finished or i in self.stage_done:
                rows.append(f"<span style='color:#3ecf8e;'>✓ Part {i} of {self.stage_n} done</span>")
            elif i == self.stage_cur and getattr(self, "stage_failed", False):
                rows.append(f"<b style='color:#FF4444;'>✗ Part {i} of {self.stage_n}: stopped at {self.stage_pct}%</b>")
            elif i in self.stage_later:
                rows.append(f"<span style='color:#f0b429;'>○ Part {i} of {self.stage_n}: in use, will be written later</span>")
            elif i == self.stage_cur:
                rows.append(f"<b style='color:#e67e22;'>▶ Part {i} of {self.stage_n}: {self.stage_pct}%</b>")
            else:
                rows.append(f"<span style='color:#8b949e;'>○ Part {i} of {self.stage_n}: waiting</span>")
        self.stage_lbl.setText("<br>".join(rows))

    def reset_ui(self):
        """Back from the progress page to the setup page (same as WinZapGo's 'Click to Return')."""
        self.dot_timer.stop()
        self.stack.setCurrentIndex(0)
        self.start_mode = "install"
        self.ack_cb.setChecked(False)   # must be accepted again for every update
        self.start_b.setStyleSheet("")
        self.start_b.setText("Install Firmware")
        self.start_b.setEnabled(True)
        self.pbar.setValue(0)
        self.status_lbl.setText("Ready")
        self.log_box.hide()
        self.term_btn.setText("Show Log")
        self.term_btn.hide()
        self.flash_banner.show()
        self.sig = None
        self.check_ready_state()
        self.poll_status()

    # ---------- engine calls ----------
    def refresh_catalogue(self):
        """Asks Microsoft for the current firmware list (the engine keeps a copy for offline use)."""
        if not self.core:
            return
        p = QProcess(self)
        p.finished.connect(lambda *_: self.refresh_done(p))
        p.start(self.core, ["refresh"])
        self.refresh_proc = p

    def refresh_done(self, p):
        out = bytes(p.readAllStandardOutput()).decode("utf-8", "replace").strip()
        p.deleteLater()
        try:
            j = json.loads(out.splitlines()[-1])
        except Exception:
            j = {}
        if j.get("ok"):
            self.log(f"Firmware list from Microsoft: version {j.get('version')}, {j.get('files')} files.")
        else:
            self.log("Couldn't reach Microsoft's firmware list (" + str(j.get("error", "no answer")) + "). Using the "
                     + ("last saved list." if j.get("source") == "cached" else "built-in list."))
        self.sig = None
        self.poll_status()

    def poll_status(self):
        if not self.core or self.busy or self.check_running():
            return
        if self.status_proc is not None and self.status_proc.state() != QProcess.ProcessState.NotRunning:
            return
        p = QProcess(self)
        p.finished.connect(lambda *_: self.status_done(p))
        p.start(self.core, ["status"])
        self.status_proc = p

    def status_done(self, p):
        try:
            out = bytes(p.readAllStandardOutput()).decode("utf-8", "replace").strip()
        except RuntimeError:
            return   # the window was closed while this check was still finishing
        p.deleteLater()
        if p is self.status_proc:
            self.status_proc = None
        try:
            data = json.loads(out)
            self.status_fails = 0
        except Exception:
            self.status_fails = getattr(self, "status_fails", 0) + 1
            if self.status_fails == 3:
                self.log("The XPadZap engine did not answer: " + (out[:200] or "no output") + " (exit code " + str(p.exitCode()) + ")")
                self.ctl_info_tpl = "<span style='color:#FF4444;'>XPadZap's engine isn't responding. Download XPadZap again, and check that your Home folder and /tmp allow running programs.</span>"
                self.spin_tick(reset=True)
            return
        self.fw_dir = data.get("fw_dir", "")
        self.flash_enabled = bool(data.get("flash_enabled"))
        if self.flash_enabled and self.test_banner.isHidden():
            self.test_banner.show()
            self.setWindowTitle(APP_TITLE)
        self.usb_error = data.get("usb_error", "")
        self.devices = data.get("devices", [])
        # a missing driver is only reported once it has been missing on 3 checks in a row (the system loads xpad a moment after plug-in)
        self._nodrv = (getattr(self, "_nodrv", 0) + 1) if any(x.get("driver_missing") for x in self.devices) else 0
        self.cat_info = data.get("catalogue", {}) or {}
        live = {dev_key(d) for d in self.devices}
        self.seen = {k: self.seen.get(k, 0) + 1 for k in live}
        for k in list(self.exact):
            # while the exact version is being read the controller restarts and is off the bus for a moment: that is not an unplug
            self.missed[k] = 0 if (k in live or self.check_running()) else self.missed.get(k, 0) + 1
            if self.missed[k] >= 4:   # about 8 s: a controller that restarts is gone for a few seconds and comes back
                del self.exact[k]   # unplugged for a while: read it again when it is back
                self.missed.pop(k, None)
        intr = data.get("interrupted")
        if intr and intr.get("state") == "unverified":
            to = str(intr.get("to", ""))
            if any((self.full_version(d) or str(d.get("firmware", ""))) == (to if self.full_version(d) else ".".join(to.split(".")[:2])) for d in self.devices):
                intr = None   # it now reports the new version: nothing left to check
        if intr and not self.busy:
            to = intr.get("to", "?")
            if intr.get("state") == "unverified":
                self.resume_lbl.setText(f"The last update to {to} finished, but afterwards the controller was not seen reporting that version "
                                        f"({intr.get('error', 'no details')}). Unplug it, plug it back in, and check the firmware in Step 1.")
            elif intr.get("state") == "failed":
                if any(d.get("level") not in (None, "verified") for d in self.devices):
                    self.resume_lbl.setText(f"Your last update to {to} didn't finish ({intr.get('error', 'unknown reason')}). "
                                            f"This model is not fully tested yet, so don't try again with XPadZap. Restore it with the Xbox Accessories app (or DeckVM) "
                                            f"and send NerdZap the log{' and the trace file ' + str(intr.get('trace')) if intr.get('trace') else ''}.")
                else:
                    self.resume_lbl.setText(f"Your last update to {to} didn't finish ({intr.get('error', 'unknown reason')}). "
                                            f"Plug the controller in, choose {to} in Step 2 and press Install Firmware to carry on.")
            else:
                self.resume_lbl.setText(f"An update to {to} was started but may have been cut off. "
                                        f"Plug the controller in, choose {to} in Step 2 and press Install Firmware to carry on.")
            if self.resume_lbl.isHidden():
                self.resume_lbl.show()
        elif not intr and not self.resume_lbl.isHidden():
            self.resume_lbl.hide()
        sig = json.dumps([self.devices, self.usb_error, [self.cat_info.get("source"), self.cat_info.get("version")], self._nodrv >= 3], sort_keys=True)
        if sig != self.sig:
            self.sig = sig
            self.populate_controllers()
        self.maybe_read_version()
        if not self._fitted:
            QTimer.singleShot(0, self.fit_window)

    def populate_controllers(self):
        prev = self.ctl_drop.currentData()
        if self.usb_error and not self.devices:
            self.log(f"USB error: {self.usb_error}")
        elif not self.devices:
            self.log("No controller connected.")
        for d in self.devices:
            self.log(f"Controller found: {d['name']}, USB {d['vid']}:{d['pid']}, firmware {d['firmware']}")
        self.ctl_drop.blockSignals(True)
        self.ctl_drop.clear()
        for d in self.devices:
            label = d["name"] if sum(1 for x in self.devices if x["name"] == d["name"]) == 1 else f"{d['name']} (USB {d['bus']}:{d['address']})"
            self.ctl_drop.addItem(label, f"{d['bus']}:{d['address']}")
        if not self.devices:
            self.ctl_drop.addItem("No controller found. Plug one in with a cable.")
        idx = self.ctl_drop.findData(prev) if prev else -1
        self.ctl_drop.setCurrentIndex(idx if idx >= 0 else 0)
        self.ctl_drop.blockSignals(False)
        self.populate_versions()

    def current_device(self):
        key = self.ctl_drop.currentData()
        for d in self.devices:
            if f"{d['bus']}:{d['address']}" == key:
                return d
        return None

    def offer_direction(self, d, o):
        full = self.full_version(d)
        return version_direction(full, o["version"]) if full else o["direction"]

    def populate_versions(self):
        d = self.current_device()
        prev = self.fw_drop.currentData()
        self.exact_lbl.setVisible(bool(d and (self.exact.get(dev_key(d)) or {}).get("failed")))
        self.fw_drop.blockSignals(True)
        self.fw_drop.clear()
        info = []
        if self.usb_error and not self.devices:
            info.append(f"<span style='color:#FF4444;'>XPadZap can't use USB: {self.usb_error}</span>")
        need_perm = bool(d and not d["readable"] and d.get("code") and d["level"] != "unsupported")
        self.perm_btn.setVisible(need_perm)
        if need_perm and not getattr(self, "_grew_for_perm", False):
            self._grew_for_perm = True   # the setup message makes the page taller than the window was fitted for: grow once, never shrink
            QTimer.singleShot(0, self.grow_window)
        if d is None:
            self.fw_drop.addItem("Waiting for a controller...")
            if not self.usb_error:
                info.append("Plug your Xbox controller in with a USB cable.")
        else:
            full = self.full_version(d)
            ex = self.exact.get(dev_key(d)) or {}
            shown = full if full else (f"{d['firmware']} <span style='color:#e67e22;'>Checking controller firmware{{SPIN}}</span>" if (ex.get("pending") or ex.get("retry")) else d["firmware"])
            info.append(f"Firmware {shown} &nbsp;|&nbsp; USB {d['vid']}:{d['pid']}")
            if not d["readable"] and d.get("code"):
                info.append("<span style='color:#FF4444;'>XPadZap isn't allowed to talk to this controller yet. Click the button below. If this message is still there afterwards, unplug the controller and plug it back in.</span>")
            if d.get("driver_missing") and getattr(self, "_nodrv", 0) >= 3:
                info.append("<span style='color:#f0b429;'>This system has no Xbox controller driver loaded (xpad or xone). The controller can be seen on USB, but reading and updating may not work, and Test Controller cannot. Some live USB images are built this way.</span>")
            if d["level"] == "unsupported":
                info.append("XPadZap can't update this type of controller yet.")
            elif not self.flash_enabled:
                info.append("<span style='color:#f0b429;'>This version of XPadZap can't update controllers.</span>")
            elif ex.get("failed"):
                info.append("<span style='color:#f0b429;'>Couldn't check the controller firmware. Use the link below to try again.</span>")
            if ex.get("unfinished"):
                parts = ", ".join(f"part {x['stage']} is on {x['version']}" for x in ex.get("parts", []))
                info.append(f"<span style='color:#f0b429;'>Update unfinished: {parts}.</span>")
            if len(self.devices) > 1:
                info.append("<span style='color:#f0b429;'>More than one controller is connected. Unplug the others first.</span>")
            offers = sorted(d["offers"], key=lambda o: [int(x) for x in o["version"].split(".")], reverse=True)
            dirs = {o["file"]: self.offer_direction(d, o) for o in offers}
            newest_v = offers[0]["version"] if offers else ""
            if not d.get("downgrade", False):
                if any(dirs[o["file"]] == "downgrade" for o in offers):
                    info.append("<span style='color:#8b949e;'>Going back to older firmware is not offered by this model.</span>")
                offers = [o for o in offers if dirs[o["file"]] == "upgrade" or (dirs[o["file"]] == "same" and o["version"] == newest_v)]
            if offers:
                newest = offers[0]
                nd = dirs[newest["file"]]
                if nd == "upgrade":
                    info.append(f"<span style='color:#f0b429;'>A newer firmware is available: <b>{newest['version']}</b>.</span>")
                elif nd == "same" and not full:
                    info.append(f"<span style='color:#8b949e;'>The latest firmware is {newest['version']}.</span>")
                elif nd == "same" and not ex.get("unfinished"):
                    info.append(f"<span style='color:#3ecf8e;'>✓ You have the latest firmware ({newest['version']}).</span>")
                elif nd == "downgrade":
                    info.append("<span style='color:#8b949e;'>This is newer than any version XPadZap knows about.</span>")
            for o in offers:
                dr = dirs[o["file"]]
                tag = DIR_TEXT.get(dr, "") if (dr != "same" or full) else ""
                if dr == "same" and ex.get("unfinished"):
                    # the One S also offers older firmware: writing that one would undo the update, not finish it
                    tag = "Finish the update" if o["version"] == newest_v else "Partly installed"
                state = "" if o["downloaded"] else (" (damaged, download again)" if o["corrupt"] else " (download needed)")
                o = dict(o); o["direction"] = dr
                self.fw_drop.addItem(f"{o['version']} - {tag}{state}" if tag else f"{o['version']}{state}", o)
            if not offers:
                self.fw_drop.addItem("No firmware versions listed for this controller" if not d["offers"] else "No newer firmware to install")
        idx = -1
        if isinstance(prev, dict):
            for i in range(self.fw_drop.count()):
                dd = self.fw_drop.itemData(i)
                if isinstance(dd, dict) and dd["file"] == prev["file"]:
                    idx = i
        self.fw_drop.setCurrentIndex(idx if idx >= 0 else 0)
        self.fw_drop.blockSignals(False)
        self.ctl_info_tpl = "<br>".join(info)
        self.spin_tick(reset=True)
        self.ctl_info.setToolTip("")
        self.on_version_changed()

    def current_offer(self):
        o = self.fw_drop.currentData()
        return o if isinstance(o, dict) else None

    def apply_manual_mode(self):
        """Own-file mode: Step 2 is switched off visibly, so nobody thinks the listed version is what will be installed."""
        on = self.man_cb.isChecked()
        self.fw_g.setEnabled(not on)
        self.fw_g.setTitle("Step 2: Firmware Version (not used)" if on else "Step 2: Firmware Version")
        self.fw_drop.setVisible(not on)
        self.fw_off.setVisible(on)
        if on:
            self.dl_btn.setText("Not used")
            self.dl_btn.setEnabled(False)

    def on_version_changed(self):
        if self.man_cb.isChecked():
            self.apply_manual_mode()
            self.check_ready_state()
            return
        self.apply_manual_mode()
        o = self.current_offer()
        self.dl_btn.setEnabled(bool(o) and not self.busy and not o["downloaded"])
        self.dl_btn.setText("✓ Ready" if o and o["downloaded"] else ("Download again" if o and o["corrupt"] else "Download"))
        self.check_ready_state()

    # ---------- download ----------
    def start_download(self):
        o = self.current_offer()
        if not o or not self.core:
            return
        self.busy = True
        self.dl_error = ""
        self.dl_file = o["file"]
        self.dl_buf = ""
        self.dl_btn.setEnabled(False)
        self.set_locked(True)
        self.pbar.setValue(0)
        self.status_lbl.setText(f"Downloading firmware {o['version']}...")
        self.log(f"Downloading {o['file']}")
        self.dl_next = 25
        p = QProcess(self)
        p.readyReadStandardOutput.connect(lambda: self.dl_read(p))
        p.finished.connect(lambda *_: self.dl_finished(p))
        p.start(self.core, ["download", o["file"]])
        self.dl_proc = p
        self.check_ready_state()

    def set_locked(self, locked):
        for w in (self.ctl_drop, self.fw_drop, self.refresh_b, self.man_cb, self.start_b, self.test_b):
            w.setEnabled(not locked)
        if not locked:
            self.apply_manual_mode()

    def dl_read(self, p):
        self.dl_buf += bytes(p.readAllStandardOutput()).decode("utf-8", "replace")
        while "\n" in self.dl_buf:
            ln, self.dl_buf = self.dl_buf.split("\n", 1)
            try:
                j = json.loads(ln)
            except Exception:
                continue
            if "done" in j and j.get("total"):
                pct = int(100 * j["done"] / j["total"])
                self.pbar.setValue(pct)
                if pct >= getattr(self, "dl_next", 25):
                    self.log(f"  {pct}% ({j['done'] // 1024} KB of {j['total'] // 1024} KB)")
                    self.dl_next = pct + 25
            if "error" in j:
                self.dl_error = j["error"]

    def dl_finished(self, p):
        self.dl_read(p)
        ok = p.exitCode() == 0
        p.deleteLater()
        self.dl_proc = None
        self.busy = False
        self.set_locked(False)
        if ok:
            self.pbar.setValue(100)
            self.status_lbl.setText("Download finished and checked.")
            self.log("Download complete. Checksum matches the file name. Saved to the firmware folder.")
        else:
            self.pbar.setValue(0)
            self.status_lbl.setText("Download failed.")
            self.log("Download failed: " + getattr(self, "dl_error", "unknown error"))
            QMessageBox.critical(self, "Download Failed", getattr(self, "dl_error", "The download did not finish.") + "\n\nCheck your internet connection and try again.")
        self.sig = None
        self.poll_status()

    # ---------- manual file ----------
    def handle_manual_toggle(self):
        on = self.man_cb.isChecked()
        if on:
            box = QMessageBox(self)
            box.setIcon(QMessageBox.Icon.Warning)
            box.setWindowTitle("Advanced: Your Own Firmware File")
            box.setTextFormat(Qt.TextFormat.RichText)
            box.setText("<b>Only use this if you know exactly what you are doing.</b><br><br>"
                "A wrong or damaged firmware file can stop a controller working. XPadZap checks the file, but it can't make a bad file safe. "
                "Only use files from Microsoft or a source you trust.<br><br>" + GOOD_INTENT)
            okb = box.addButton("I understand", QMessageBox.ButtonRole.AcceptRole)
            esc = box.addButton(QMessageBox.StandardButton.Cancel)
            esc.hide()                     # closing the window (or Esc) counts as changing your mind
            box.setEscapeButton(esc)
            box.setDefaultButton(okb)
            box.exec()
            r = QMessageBox.StandardButton.Yes if box.clickedButton() is okb else QMessageBox.StandardButton.No
            if r != QMessageBox.StandardButton.Yes:
                self.man_cb.blockSignals(True)
                self.man_cb.setChecked(False)
                self.man_cb.blockSignals(False)
                on = False
        self.man_input.setEnabled(on)
        self.man_browse.setEnabled(on)
        self.apply_manual_mode()
        if not on:
            self.on_version_changed()
        if not on:
            self.manual_result = None
            self.man_input.clear()
            self.man_result.setText("")
            self.man_result.hide()
        self.check_ready_state()

    def browse_manual(self):
        start = os.path.expanduser("~/Downloads")
        f, _ = QFileDialog.getOpenFileName(self, "Select firmware file", start, "Firmware (*.bin)")
        if not f or not self.core:
            return
        self.man_input.setText(f)
        self.man_result.setText("Checking the file...")
        self.man_result.show()
        self.manual_result = None
        p = QProcess(self)
        p.finished.connect(lambda *_: self.manual_done(p))
        p.start(self.core, ["manual", f])
        self.man_proc = p

    def manual_done(self, p):
        out = bytes(p.readAllStandardOutput()).decode("utf-8", "replace").strip().splitlines()
        p.deleteLater()
        try:
            r = json.loads(out[-1])
        except Exception:
            r = {"ok": False, "notes": ["The engine did not answer."], "stages": []}
        self.manual_result = r
        self.log("Manual file check: " + ("usable" if r.get("ok") else "NOT usable") + " - " + " ".join(r.get("notes", [])))
        col = "#3ecf8e" if r.get("ok") else "#FF4444"
        head = "This file looks usable for the connected controller." if r.get("ok") else "This file cannot be used."
        txt = f"<span style='color:{col};'><b>{head}</b></span>"
        if r.get("version"):
            txt += f"<br>For device {r.get('device', '?')}, firmware {r['version']}"
        for n in r.get("notes", []):
            txt += f"<br><span style='color:#8b949e;'>- {n}</span>"
        self.man_result.setText(txt)
        self.check_ready_state()

    # ---------- USB permission (one-time setup) ----------
    def install_udev_rules(self):
        """Writes the USB permission rule into /etc/udev/rules.d with the system's own password prompt (pkexec)."""
        if os.path.exists("/etc/NIXOS"):
            QMessageBox.information(self, "USB Permission",
                "NixOS keeps its USB rules in your system configuration. Add this to <b>services.udev.extraRules</b>, rebuild, then replug the controller:"
                f"<br><br><code>{html.escape(udev_rule_text(False).splitlines()[-1])}</code>")
            return
        import tempfile
        fd, tmp = tempfile.mkstemp(prefix="xpadzap-rule-", suffix=".rules")
        with os.fdopen(fd, "w") as f:
            f.write(udev_rule_text())
        os.chmod(tmp, 0o644)
        if not shutil.which("pkexec"):
            QMessageBox.information(self, "USB Permission",
                "Open a terminal and run this, then unplug the controller and plug it back in:<br><br>"
                f"<code>sudo install -m 0644 {html.escape(tmp)} /etc/udev/rules.d/{UDEV_RULE_NAME} &amp;&amp; sudo udevadm control --reload &amp;&amp; "
                "sudo udevadm trigger --subsystem-match=usb --attr-match=idVendor=045e</code>")
            return
        self.perm_btn.setEnabled(False)
        p = QProcess(self)
        p.setProcessEnvironment(qprocess_system_env())
        p.finished.connect(lambda code, _st: self.udev_done(p, code, tmp))
        self.log("Asking for permission to install the USB rule...")
        p.start("pkexec", ["sh", "-c", UDEV_APPLY_CMD, "sh", tmp])
        self.perm_proc = p

    def udev_done(self, p, code, tmp):
        err = bytes(p.readAllStandardError()).decode("utf-8", "replace").strip()
        p.deleteLater()
        self.perm_proc = None
        self.perm_btn.setEnabled(True)
        try:
            os.remove(tmp)
        except OSError:
            pass
        if code == 0:
            self.log("USB permission installed.")
            QMessageBox.information(self, "USB Permission Installed", "Done. XPadZap will check the controller now. If Step 1 still says it isn't allowed to talk to the controller after a few seconds, unplug it and plug it back in.")
            self.poll_status()
            return
        self.log(f"USB permission was not installed (code {code}). {err}")
        if code in (126, 127):
            extra = ""
            if is_steamos():
                extra = ("<br><br>On a Steam Deck you need a password first: open Konsole (Desktop Mode), type <b>passwd</b> and press Enter, "
                         "choose a password, then try again.")
            QMessageBox.warning(self, "USB Permission Not Installed",
                                "The password was not accepted or the request was cancelled, so nothing was changed." + extra)
        else:
            QMessageBox.warning(self, "USB Permission Not Installed",
                                "Something went wrong, so nothing was changed.<br><br>" + html.escape(err or f"exit code {code}"))

    # ---------- readiness + install ----------
    def requirements(self):
        """Returns (ready, why_not)"""
        d = self.current_device()
        if d is None:
            return False, "Plug in an Xbox controller."
        if d["level"] == "unsupported":
            return False, "XPadZap can't update this type of controller yet."
        if not d["readable"]:
            return False, "XPadZap isn't allowed to talk to the controller yet. Use the one-time setup button in Step 1 (unplug and replug the controller if it still says so afterwards)."
        ex = self.exact.get(dev_key(d)) or {}
        if ex.get("pending") or ex.get("retry"):
            return False, "Reading the controller's firmware version..."
        if self.man_cb.isChecked():
            if not (self.manual_result and self.manual_result.get("ok")):
                return False, "Choose a firmware file that passes the checks in Step 3."
            if not d.get("downgrade", False) and version_direction(self.full_version(d) or d["firmware"], str(self.manual_result.get("version", ""))) == "downgrade":
                return False, "That file is older than the firmware on the controller. Going back to older firmware is not supported for this model."
        else:
            o = self.current_offer()
            if not o:
                return False, "Choose a firmware version in Step 2."
            if not o["downloaded"]:
                return False, "Download the firmware version first (Step 2)."
        if not self.ack_cb.isChecked():
            return False, "Tick the safety box in Step 4."
        if len(self.devices) > 1:
            return False, "Unplug the other controllers first."
        return True, ""

    def open_tester(self):
        if self.check_running():
            return QMessageBox.information(self, "Test Controller", "XPadZap is still reading the controller's firmware version. Wait a few seconds, then press Test Controller again.")
        d = self.current_device()
        if not self.core or d is None:
            QMessageBox.information(self, "Test Controller", "The controller has not appeared yet. Wait a few seconds, then press Test Controller again.")
            return
        self.tester_open = True
        try:
            PadTester(self, self.core, d.get("pid", "")).exec()
        finally:
            self.tester_open = False

    SPIN = ["", ".", "..", "..."]

    def spin_tick(self, reset=False):
        """Shows the Step 1 text; while the controller firmware is being checked the dots move so it is clear the app is working."""
        tpl = getattr(self, "ctl_info_tpl", "")
        if reset:
            self.spin_i = 0
        else:
            self.spin_i = getattr(self, "spin_i", 0) + 1
        self.ctl_info.setText(tpl.replace("{SPIN}", self.SPIN[self.spin_i % len(self.SPIN)]))
        if "{SPIN}" in tpl:
            if not hasattr(self, "spin_timer"):
                self.spin_timer = QTimer(self)
                self.spin_timer.timeout.connect(self.spin_tick)
            if not self.spin_timer.isActive():
                self.spin_timer.start(350)
        elif hasattr(self, "spin_timer") and self.spin_timer.isActive():
            self.spin_timer.stop()

    def set_checking(self, on):
        """Bottom status line and bar while the controller firmware is being checked (never while an update or download uses them)."""
        if self.busy:
            return
        if on:
            self.status_lbl.setText("Checking controller firmware...")
            self.pbar.setRange(0, 0)   # moving bar: working, length unknown
        else:
            self.pbar.setRange(0, 100)
            self.pbar.setValue(0)
            if self.status_lbl.text().startswith("Checking controller firmware"):
                self.status_lbl.setText("Ready")

    def check_running(self):
        return self.check_proc is not None and self.check_proc.state() != QProcess.ProcessState.NotRunning

    # ---------- exact firmware version ----------
    def full_version(self, d):
        """The exact A.B.C the controller itself reports, or None if it has not been read (or could not be)."""
        e = self.exact.get(dev_key(d)) if d else None
        return e.get("version") if e else None

    def maybe_read_version(self):
        """Reads the exact version by itself once a controller has been plugged in for a moment (the engine puts the controller
        back as a game controller afterwards, so the tester keeps working). Never while the tester is open or an update runs."""
        if not self.core or self.busy or self.check_running() or getattr(self, "tester_open", False) or getattr(self, "dialog_hold", False) or len(self.devices) != 1:
            return
        d = self.devices[0]
        if not d.get("readable") or d.get("level") == "unsupported" or not self.flash_enabled:
            return
        k = dev_key(d)
        e = self.exact.get(k)
        if e:
            if not e.get("retry") or time.monotonic() < e.get("retry_at", 0):
                return   # already read, or failed for good, or the pause before the next try has not passed
        elif self.seen.get(k, 0) < 2:
            return
        self.read_exact_now()

    def read_exact_now(self, again=False):
        """Asks the controller what it is running (read-only; the USB descriptor only has major.minor)."""
        d = self.current_device()
        if not self.core or self.busy or self.check_running() or d is None or not d.get("readable") or d.get("level") == "unsupported":
            return
        k = dev_key(d)
        self.exact[k] = {"pending": True, "tries": 0 if again else (self.exact.get(k) or {}).get("tries", 0)}
        self.ver_key = k
        self.ver_buf = ""
        p = QProcess(self)
        p.readyReadStandardOutput.connect(lambda: setattr(self, "ver_buf", self.ver_buf + bytes(p.readAllStandardOutput()).decode("utf-8", "replace")))
        p.finished.connect(lambda *_: self.version_finished(p))
        p.start(self.core, ["version"])
        self.check_proc = p
        self.sig = None
        self.set_checking(True)
        self.check_ready_state()
        self.populate_versions()

    def version_finished(self, p):
        self.set_checking(False)
        self.ver_buf += bytes(p.readAllStandardOutput()).decode("utf-8", "replace")
        p.deleteLater()
        if p is self.check_proc:
            self.check_proc = None
        try:
            j = json.loads(self.ver_buf.strip().splitlines()[-1])
        except Exception:
            j = {"ok": False, "error": "no answer"}
        k = getattr(self, "ver_key", None)
        if k in self.exact:
            tries = (self.exact.get(k) or {}).get("tries", 0) + 1
            if j.get("ok"):
                self.exact[k] = {"version": j.get("version"), "unfinished": bool(j.get("unfinished")), "parts": j.get("parts", []), "restored": j.get("restored")}
                if j.get("restored") is False:
                    self.log("The controller did not come back as a game controller by itself. If Test Controller finds nothing, unplug it and plug it back in.")
                self.log(f"Firmware read from the controller: {j.get('version')}" + (" (an earlier update was left unfinished)" if j.get("unfinished") else ""))
            elif tries < 3:
                self.exact[k] = {"retry": True, "tries": tries, "retry_at": time.monotonic() + 3.0}   # the controller may still be starting up: try again shortly, quietly
                self.log(f"Exact version not read yet ({j.get('error', '')}); trying again.")
                QTimer.singleShot(3100, self.maybe_read_version)
            else:
                self.exact[k] = {"failed": True, "error": j.get("error", ""), "tries": tries}
                self.log(f"Couldn't check the controller firmware: {j.get('error', '')}")
        self.sig = None
        self.check_ready_state()
        self.populate_versions()
        self.poll_status()

    def check_ready_state(self):
        if not hasattr(self, "start_b"):
            return
        checking = self.check_running()
        d = self.current_device()
        self.test_b.setEnabled(d is not None and not self.busy and not checking)
        if hasattr(self, "dash_test_b"):
            self.dash_test_b.setEnabled(d is not None and not self.busy and not checking and not getattr(self, "dialog_hold", False))
        if self.start_mode != "install":
            return
        ok, _ = self.requirements()
        self.start_b.setStyleSheet("" if ok else "background-color: #30363d; color: #fff;")

    def start_install(self):
        ok, why = self.requirements()
        if not ok:
            return QMessageBox.warning(self, "Not Ready Yet", why)
        d = self.current_device()
        o = self.current_offer()
        manual = self.man_cb.isChecked()
        what = f"firmware {o['version']}" if not manual else os.path.basename(self.man_input.text())
        target = o["version"] if not manual else str((self.manual_result or {}).get("version", ""))
        self.upd_from = self.full_version(d) or d["firmware"]
        self.upd_to = o["version"] if not manual else (target or "your own file")
        unverified = d["level"] != "verified"
        if not target:
            return QMessageBox.warning(self, "Not Ready Yet", "XPadZap could not read the version of that firmware file.")
        self.flash_args = ["--expect", target] + (["--allow-unverified"] if unverified else [])
        bst, bcap = battery_state()
        if bst == "Discharging" and bcap is not None and bcap < 30:
            return QMessageBox.warning(self, "Battery Too Low", "Not enough battery to finish the update safely. Charge it a little first.")
        if not self.flash_enabled:
            return QMessageBox.information(self, "Not Available", "This version of XPadZap can't update controllers. Nothing was written to your controller.")
        what_q = f"firmware {target}" if not manual else what
        r = QMessageBox.question(self, "Install firmware",
            f"Install {what_q} on your {d['name']}?<br>Don't unplug it or let anything interrupt the update.",
            QMessageBox.StandardButton.Yes | QMessageBox.StandardButton.No, QMessageBox.StandardButton.No)
        if r != QMessageBox.StandardButton.Yes:
            return
        # the dialog can take a while: make sure the same controller and the same conditions still hold
        ok2, why2 = self.requirements()
        d2 = self.current_device()
        if not ok2 or d2 is None or (d2.get('bus'), d2.get('address')) != (d.get('bus'), d.get('address')):
            return QMessageBox.warning(self, "Not Ready Yet", why2 if not ok2 else "The controller changed while you were confirming. Nothing was written. Please start again.")
        path = self.man_input.text() if self.man_cb.isChecked() else os.path.join(self.fw_dir, o["file"])
        self.last_flash = (path, what, d["name"])
        self.begin_flash(path, what, d["name"])

    # ---------- flashing (test build only) ----------
    def begin_flash(self, path, what, dev_name):
        self.busy = True
        self.flash_banner.show()
        self.flash_verify = None
        self.stack.setCurrentIndex(1)
        self.term_btn.show()
        self.dash_title.setText("Updating your controller")
        self.dash_title.setStyleSheet("font-size: 20px; font-weight: bold; color: #e67e22;")
        self.stage_n = self.stage_cur = self.stage_pct = 0
        self.stage_failed = False
        self.stage_done, self.stage_later = set(), set()
        self.upd_t0 = time.time()
        self.upd_dev = dev_name
        self.dev_lbl.setText(f"{dev_name}<br><span style='color:#8b949e;'>Firmware {self.upd_from} &rarr; {self.upd_to}</span>")
        self.dash_test_b.hide()
        self.elapsed_lbl.setText("")
        self.stage_lbl.setText("Starting...")
        self.start_mode = "busy"
        self.dots = 0
        self.update_dots()
        self.dot_timer.start(500)
        self.flash_buf = ""
        self.flash_error = ""
        self.flash_trace = ""
        self.flash_fault = None
        self.flash_ok = False
        self.flash_unchanged = ""
        self.flash_next = 25
        self.set_locked(True)
        self.pbar.setValue(0)
        self.status_lbl.setText("Starting. Don't unplug the controller.")
        self.log(f"Writing {what} to {dev_name}. Do not unplug it.")
        p = QProcess(self)
        p.readyReadStandardOutput.connect(lambda: self.flash_read(p))
        p.readyReadStandardError.connect(lambda: self.log("engine: " + bytes(p.readAllStandardError()).decode("utf-8", "replace").strip()))
        p.finished.connect(lambda *_: self.flash_finished(p))
        # the engine is started directly (so a quit request reaches it); a separate small process holds the sleep lock
        # for as long as the engine is alive, even if this window were killed
        pre = inhibit_prefix()
        self.log("Sleep is blocked while the update runs." if pre else "Could not block sleep: keep the screen awake yourself.")
        if pre:
            p.started.connect(lambda: self.start_sleep_lock(pre, p))
        p.start(self.core, ["flash", path] + list(getattr(self, "flash_args", [])))
        self.flash_proc = p

    def start_sleep_lock(self, pre, p):
        pid = int(p.processId())
        if pid <= 0:
            return
        lock = QProcess(self)
        lock.setProcessEnvironment(qprocess_system_env())
        lock.start(pre[0], pre[1:] + ["sh", "-c", f"while kill -0 {pid} 2>/dev/null; do sleep 2; done"])
        self.sleep_lock = lock

    def flash_read(self, p):
        self.flash_buf += bytes(p.readAllStandardOutput()).decode("utf-8", "replace")
        while "\n" in self.flash_buf:
            ln, self.flash_buf = self.flash_buf.split("\n", 1)
            try:
                j = json.loads(ln)
            except Exception:
                continue
            ev = j.get("event")
            if ev == "start":
                self.log(f"Controller is on {j['from']}; writing {j['to']} in {j['stages']} steps. It restarts between steps.")
                self.stage_n = int(j["stages"])
                self.stage_cur = 0
                self.render_stages()
            elif ev == "plan":
                self.upd_from, self.upd_to = j["from"], j["to"]
                self.dev_lbl.setText(f"{self.upd_dev}<br><span style='color:#8b949e;'>Firmware {self.upd_from} &rarr; {self.upd_to}</span>")
                self.log(f"Plan: {j['model']}: {j['from']} -> {j['to']} ({j['direction']}). File {j['file']} (sha256 {j['sha256'][:16]}...).")
                for st in j.get("stages", []):
                    self.log(f"  part {st['stage']}: {st['bytes']} bytes at {st['addr']}, version {st['version']}")
                self.stage_n = len(j.get("stages", []))
                self.stage_cur = 0
                self.render_stages()
            elif ev == "session":
                self.log(f"Connection {j['n']}")
            elif ev == "waiting":
                self.status_lbl.setText("The controller is restarting. Don't unplug it.")
                self.log("Waiting for the controller to restart")
            elif ev == "info":
                self.log(j["text"])
            elif ev == "skipped":
                self.stage_later.add(int(j["stage_no"]))
                self.render_stages()
            elif ev == "matched":
                self.stage_done.add(int(j["stage_no"]))
                self.stage_later.discard(int(j["stage_no"]))
                self.render_stages()
            elif ev == "block":
                no = int(j["stage_no"])
                self.stage_later.discard(no)
                frac = (len(self.stage_done - {no}) + j["done"] / max(1, j["total"])) / max(1, j["stage_count"])
                self.pbar.setValue(int(frac * 100))
                self.status_lbl.setText(f"Updating part {j['stage_no']} of {j['stage_count']}. Don't unplug the controller.")
                pct = int(100 * j["done"] / max(1, j["total"]))
                self.stage_n = int(j["stage_count"])
                self.stage_cur = int(j["stage_no"])
                self.stage_pct = pct
                self.render_stages()
                if j["done"] == 1:
                    self.flash_next = 25
                if pct >= self.flash_next:
                    self.log(f"  step {j['stage_no']}/{j['stage_count']}: {pct}%")
                    self.flash_next = pct + 25
            elif ev == "trace":
                self.flash_trace = j.get("path", "")
                self.log(f"Packet trace saved: {self.flash_trace}")
            elif ev == "verify":
                self.flash_verify = j
                self.log(f"Final check: controller reports firmware {j['usb_version']} (expected {j['expected']}).")
            elif j.get("unchanged"):
                self.flash_unchanged = j.get("version", "")
                self.flash_ok = True
            elif "ok" in j:
                self.flash_ok = True
            elif ev == "fault":
                self.flash_fault = j.get("fault")
                self.log(f"Problem found: {(self.flash_fault or {}).get('code', '?')}")
            elif "error" in j:
                self.flash_error = j["error"]
                if j.get("fault"):
                    self.flash_fault = j["fault"]

    def flash_finished(self, p):
        # the dialogs at the end of an update wait for the person: no firmware check may start meanwhile (it would hold the controller
        # that a reinstall or the tester wants)
        self.dialog_hold = True
        try:
            self._flash_finished(p)
        finally:
            self.dialog_hold = False
            self.check_ready_state()

    def _flash_finished(self, p):
        self.flash_read(p)
        code = p.exitCode()
        p.deleteLater()
        self.flash_proc = None
        lock = getattr(self, "sleep_lock", None)
        if lock is not None:
            self.sleep_lock = None
            lock.kill()
            lock.waitForFinished(500)
            lock.deleteLater()
        self.busy = False
        if getattr(self, "quit_after", False):
            QApplication.quit()
            return
        self.flash_banner.hide()
        self.dot_timer.stop()
        self.set_locked(False)
        self.start_mode = "return"
        self.sig = None
        self.exact.clear()   # read the controller again once it is back
        self.seen = {}
        if self.flash_ok and code == 0 and self.flash_unchanged:
            self.dash_title.setText("No change")
            self.dash_title.setStyleSheet("font-size: 20px; font-weight: bold; color: #3ecf8e;")
            self.start_b.setText("Click to Return")
            self.status_lbl.setText("Nothing was written.")
            self.pbar.setValue(100)
            self.stage_lbl.setText(f"<span style='color:#3ecf8e;'>No change, {self.flash_unchanged} already installed</span>")
            self.elapsed_lbl.setText("")
            self.dash_test_b.show()
            self.log(f"No change, {self.flash_unchanged} already installed. Nothing was written.")
            r = QMessageBox.question(self, "Same version",
                f"Your {self.upd_dev} is already on {self.flash_unchanged}, so nothing was written.<br>Would you like to attempt a reinstall anyway?<br>"
                "It usually changes nothing. Don't unplug it or let anything interrupt the update.",
                QMessageBox.StandardButton.Yes | QMessageBox.StandardButton.No, QMessageBox.StandardButton.No)
            if r == QMessageBox.StandardButton.Yes and getattr(self, "last_flash", None):
                self.flash_args = [a for a in getattr(self, "flash_args", []) if a != "--reinstall"] + ["--reinstall"]
                path, what, name = self.last_flash
                self.upd_from = self.upd_to = self.flash_unchanged
                self.begin_flash(path, what, name)
        elif self.flash_ok and code == 0:
            v = self.flash_verify or {}
            good = bool(v.get("ok"))
            secs = int(time.time() - getattr(self, "upd_t0", time.time()))
            took = f"{secs // 60} min {secs % 60} s" if secs >= 60 else f"{secs} s"
            self.stage_cur = self.stage_n + 1
            self.dash_title.setText("Update finished" if good else "Update finished, please check")
            self.dash_title.setStyleSheet("font-size: 20px; font-weight: bold; color: " + ("#3ecf8e;" if good else "#f0b429;"))
            self.start_b.setText("UPDATE COMPLETE - Click to Return")
            self.status_lbl.setText("Finished. Your controller has restarted.")
            self.pbar.setValue(100)
            self.log("Finished. The update was installed and checked.")
            rows = [f"<span style='color:#3ecf8e;'>✓ Updated from {self.upd_from} to {self.upd_to}</span>"]
            if not good:
                rows.append(f"<span style='color:#f0b429;'>⚠ After the restart it reports {v.get('usb_version', 'nothing yet')}, not the expected {v.get('expected', '?')}</span>")
            rows.append(f"<span style='color:#8b949e;'>Took {took}</span>")
            self.stage_lbl.setText("<br>".join(rows))
            self.elapsed_lbl.setText("Next, press Test Controller (when it is ready) to check the buttons, sticks, triggers and vibration." if good else "Unplug the controller, plug it back in, and check the firmware version in Step 1.")
            self.dash_test_b.show()
            if good:
                body = (f"<b>Your controller has been updated.</b><br><br>"
                        f"✓ Updated from {self.upd_from} to {self.upd_to}<br>"
                        f"✓ Took {took}<br><br>"
                        "XPadZap will now check the controller. When the <b>Test Controller</b> button is ready, press it to make sure the buttons, sticks, triggers and vibration all work.")
            else:
                body = (f"<b>The update finished, but please check it.</b><br><br>"
                        f"After the restart the controller reports firmware <b>{v.get('usb_version', 'nothing yet')}</b>, "
                        f"not the <b>{v.get('expected', '?')}</b> we expected.<br><br>"
                        "Unplug the controller, plug it back in, and check the firmware version shown in Step 1. "
                        "If it is still wrong, run the update again.")
            box = QMessageBox(self)
            box.setWindowTitle("Update Finished")
            box.setIcon(QMessageBox.Icon.Information if good else QMessageBox.Icon.Warning)
            box.setTextFormat(Qt.TextFormat.RichText)
            box.setText(body)
            box.addButton("OK", QMessageBox.ButtonRole.AcceptRole)
            box.exec()
            self.check_ready_state()
        else:
            err = self.flash_error or "The update stopped unexpectedly."
            self.stage_failed = True
            self.render_stages()
            self.dash_title.setText("Update stopped")
            self.dash_title.setStyleSheet("font-size: 20px; font-weight: bold; color: #FF4444;")
            self.start_b.setText("UPDATE FAILED - Click to Return")
            self.start_b.setStyleSheet("background-color: #FF4444; color: white; font-weight: bold;")
            self.log_box.show()
            self.term_btn.setText("Hide Log")
            self.status_lbl.setText("Update stopped.")
            self.elapsed_lbl.setText("")
            self.log("STOPPED: " + err)
            self.log_box.show()
            trace = getattr(self, "flash_trace", "")
            fault = getattr(self, "flash_fault", None) or {}
            fcode = fault.get("code", "")
            if fault:
                self.log(f"Fault {fcode}: controller state: {fault.get('controller_state_text', 'unknown')}"
                         + (f"; controller status {fault['status']}" if fault.get("status") is not None else ""))
            advice = fault.get("advice") or "Unplug the controller, plug it back in, and try again."
            QMessageBox.critical(self, "Update Stopped",
                "<b>The update didn't finish.</b><br><br>"
                + html.escape(advice) + "<br><br>"
                f"<a href='{RECOVERY_URL}' style='color:#e67e22;'>Recovery guide</a><br><br>"
                f"<span style='color:#8b949e;'>Error code: {html.escape(fcode or 'none')}"
                + (f"<br>Trace file: {html.escape(trace)}" if trace else "") + "</span>")
        self.poll_status()

    # ---------- dialogs ----------
    def show_manual_info(self):
        QMessageBox.information(self, "Your Own Firmware File",
            "<b>What is this for?</b><br><br>"
            "Normally XPadZap offers the official versions your controller supports, downloaded for you. "
            "This option lets advanced users pick a <b>.bin</b> file themselves, for example a version they saved earlier.<br><br>"
            "The file is checked against the checksum in its name, its internal layout, and the controller that is plugged in. "
            "If it fails a check it cannot be used.")

    def early_software_popup(self):
        box = QMessageBox(self)
        box.setIcon(QMessageBox.Icon.Warning)
        box.setWindowTitle("XPadZap is early software")
        box.setTextFormat(Qt.TextFormat.RichText)
        box.setText(
            "<b>XPadZap is early software, and updating a controller carries a risk.</b><br><br>"
            "It has been tested on my own Xbox One S (1708) and Xbox Series (1914) controllers. Other modern models, such as the Elite 2, should work the same way, "
            "but I haven't been able to test them because I don't have any to hand.<br><br>"
            "If an update is interrupted, a controller can stop working, and recovery isn't guaranteed. "
            f"Please read the <a href='{RECOVERY_URL}' style='color:#e67e22;'>recovery guide</a> before you start. You use XPadZap at your own risk.<br><br>"
            "If you have an Elite 2, Adaptive Controller or another model and can help me test, or if something goes wrong, "
            f"please get in touch via my <a href='{CONTACT_URL}' style='color:#e67e22;'>contact page</a>.<br><br>"
            + GOOD_INTENT)
        ok = box.addButton("I understand", QMessageBox.ButtonRole.AcceptRole)
        box.setDefaultButton(ok)
        box.exec()

    def show_risks(self):
        QMessageBox.warning(self, "Risks",
            "<b>Please read before updating</b><br><br>"
            f"• If something goes wrong during an update, a controller can stop working, and recovery isn't guaranteed. The <a href='{RECOVERY_URL}' style='color:#e67e22;'>recovery guide</a> lists what to try.<br>"
            "• Don't unplug the controller or let anything interrupt the update. It takes a few minutes and the controller restarts several times. That is normal.<br>"
            "• Only connect <b>one</b> controller.<br>"
            "• If your controller works fine, you don't have to update it.<br>"
            "• XPadZap is not made or supported by Microsoft and comes with no warranty. You use it at your own risk and NerdZap is not responsible for any damage.<br><br>"
            + GOOD_INTENT)

    def show_about(self):
        msg = QMessageBox(self)
        msg.setWindowTitle("About XPadZap")
        msg.setTextFormat(Qt.TextFormat.RichText)
        link = "style='color: #e67e22; text-decoration: none;'"
        msg.setText(
            f"<span style='font-size: 14px; color: #e67e22;'><b>XPadZap v{APP_VERSION} ({APP_STAGE})</b></span><br>"
            "Developed by <a href='https://nerdzap.com' style='color: #c9d1d9; text-decoration: none;'>NerdZap.com</a><br><br>"
            "XPadZap checks and updates Xbox controller firmware on Linux and Steam Deck, without needing a Windows PC.<br><br>"
            "Free software under the GNU General Public License v3, with no warranty. "
            f"<a href='https://github.com/NerdZap/XPadZap' {link}>Source and licence</a><br><br>"
            "<b>Help and guides:</b><br>"
            f"<a href='{TOOL_URL}' {link}>XPadZap page</a> | "
            f"<a href='https://nerdzap.com/tools/xpadzap-info/' {link}>Documentation</a> | "
            f"<a href='{RECOVERY_URL}' {link}>Recovery guide</a> | "
            f"<a href='{CONTACT_URL}' {link}>Contact me</a><br><br>"
            "<b>Support the Project:</b><br>"
            f"<a href='https://buymeacoffee.com/nerdzap' {link}><b>Buy me a pint!</b></a><br><br>"
            "<b>Follow NerdZap:</b><br>"
            "<a href='https://youtube.com/@nerdzap' style='color: #FF4444; text-decoration: none;'><b>▶ Subscribe on YouTube</b></a><br>"
            "<a href='https://x.com/TheNerdZap' style='color: #58a6ff; text-decoration: none;'>X (Twitter)</a> | "
            "<a href='https://instagram.com/thenerdzap' style='color: #58a6ff; text-decoration: none;'>Instagram</a> | "
            "<a href='https://facebook.com/nerdzap' style='color: #58a6ff; text-decoration: none;'>Facebook</a><br><br>"
            "<b>More from NerdZap:</b><br>"
            f"<a href='https://nerdzap.com/tools/deckzap/' {link}>DeckZap</a> | "
            f"<a href='https://nerdzap.com/tools/winzapgo/' {link}>WinZapGo</a> | "
            f"<a href='https://nerdzap.com/free-games/' {link}>Free PC games</a> | "
            f"<a href='https://nerdzap.com/downloads/' {link}>Downloads</a> | "
            f"<a href='https://nerdzap.com/status/' {link}>Game server status</a><br><br>"
            "<b>Open Source Credits:</b><br>"
            "<span style='color: #8b949e;'>• libusb • rusb • Qt / PyQt6</span><br><br>"
            "<b>Disclaimer:</b><br>"
            "<span style='font-size: 11px; color: #8b949e;'>Not affiliated with Microsoft or Valve. Firmware files are downloaded from Microsoft's own servers and stay on your computer. "
            "This software is provided 'as-is', without warranty of any kind. If something goes wrong during an update, a controller can stop working. Use at your own risk. NerdZap is not responsible for any damage or data loss. " + GOOD_INTENT + "</span><br><br>"
            f"<span style='font-size: 10px; color: #57606a;'>Firmware folder: {self.fw_dir or '...'}<br>© 2026 NerdZap. All rights reserved.</span>"
        )
        msg.setTextInteractionFlags(Qt.TextInteractionFlag.TextBrowserInteraction)
        msg.exec()

    def install_signal_guard(self):
        """Ctrl+C, 'kill' and a logout must never kill the engine part way through a write.
        While an update runs they ask the engine to stop at its next safe point and the app exits after that;
        a closed terminal (SIGHUP) is ignored while updating. Otherwise they simply close the app."""
        try:
            for sg in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
                signal.signal(sg, self.on_signal)
        except Exception:
            return
        self.sig_timer = QTimer(self)
        self.sig_timer.timeout.connect(lambda: None)   # lets Python run its signal handlers
        self.sig_timer.start(250)

    def flash_running(self):
        return self.flash_proc is not None and self.flash_proc.state() != QProcess.ProcessState.NotRunning

    def on_signal(self, signum, frame):
        if self.flash_running():
            if signum == signal.SIGHUP:
                return
            self.quit_after = True
            self.status_lbl.setText("Stopping safely at the next step...")
            self.log("The app was asked to quit. Asking the update to stop at the next safe point.")
            try:
                os.kill(int(self.flash_proc.processId()), signal.SIGTERM)
            except Exception:
                pass
        else:
            self.close()

    def closeEvent(self, event):
        if self.flash_proc is not None and self.flash_proc.state() != QProcess.ProcessState.NotRunning:
            QMessageBox.warning(self, "Update In Progress",
                "Please wait for the update to finish.\n\nClosing XPadZap now could leave your controller unusable.")
            event.ignore()
            return
        if self.dl_proc is not None and self.dl_proc.state() != QProcess.ProcessState.NotRunning:
            r = QMessageBox.question(self, "Download In Progress",
                "A firmware download is still running. Quit anyway? (Nothing has been written to your controller.)",
                QMessageBox.StandardButton.Yes | QMessageBox.StandardButton.No, QMessageBox.StandardButton.No)
            if r != QMessageBox.StandardButton.Yes:
                event.ignore()
                return
        # a firmware check ends by restarting the controller: give it time to finish rather than cutting it off mid-conversation
        if self.check_proc is not None and self.check_proc.state() != QProcess.ProcessState.NotRunning:
            self.check_proc.waitForFinished(8000)
        for p in (self.dl_proc, self.status_proc, self.check_proc, getattr(self, "refresh_proc", None),
                  getattr(self, "man_proc", None), getattr(self, "perm_proc", None)):
            try:   # a finished helper may already have been deleted by Qt
                if p is not None and p.state() != QProcess.ProcessState.NotRunning:
                    p.kill()
                    p.waitForFinished(500)
            except RuntimeError:
                pass
        event.accept()


def start_run_log():
    """Keep xpadzap.log small (the last run's file is kept as xpadzap.log.1) and mark where this run starts."""
    try:
        d = xpadzap_data_dir()
        os.makedirs(d, exist_ok=True)
        f = os.path.join(d, "xpadzap.log")
        if os.path.exists(f) and os.path.getsize(f) > 300_000:
            os.replace(f, f + ".1")
        with open(f, "a", encoding="utf-8") as lf:
            lf.write(f"{time.strftime('%Y-%m-%d %H:%M:%S')} ---- XPadZap v{APP_VERSION} ({APP_STAGE}) started\n")
    except Exception:
        pass


def write_startup_log(app):
    """A short, private snapshot of the system (no names or serial numbers), so a 'does not work' report starts with the facts."""
    try:
        d = xpadzap_data_dir()
        os.makedirs(d, exist_ok=True)
        os_pretty = ""
        try:
            with open("/etc/os-release") as f:
                for ln in f:
                    if ln.startswith("PRETTY_NAME="):
                        os_pretty = ln.split("=", 1)[1].strip().strip('"')
        except Exception:
            pass
        try:
            glibc = subprocess.check_output(["getconf", "GNU_LIBC_VERSION"], text=True, timeout=2, env=system_env()).strip()
        except Exception:
            glibc = ""
        rule = any(os.path.isfile(x) for x in ("/etc/udev/rules.d/" + UDEV_RULE_NAME, "/usr/lib/udev/rules.d/" + UDEV_RULE_NAME))
        u = os.uname()
        with open(os.path.join(d, "startup.log"), "w") as f:
            f.write(f"time={time.strftime('%Y-%m-%d %H:%M:%S')}\nxpadzap={APP_VERSION} ({APP_STAGE})\nos={os_pretty}\n"
                    f"kernel={u.release} {u.machine}\nglibc={glibc}\n"
                    f"session={os.environ.get('XDG_SESSION_TYPE', '')} desktop={os.environ.get('XDG_CURRENT_DESKTOP', '')}\n"
                    f"qt_platform={app.platformName()} requested={os.environ.get('QT_QPA_PLATFORM', '')}\n"
                    f"scale_env={os.environ.get('QT_SCALE_FACTOR', '')} dpr={app.devicePixelRatio()}\n"
                    f"udev_rule_present={rule}\ncore={core_path() or 'MISSING'}\n")
    except Exception:
        pass


def log_exception(etype, value, tb):
    """An unexpected error inside the window must never close the app (PyQt aborts the process otherwise, which could be mid-update)."""
    import traceback
    text = "".join(traceback.format_exception(etype, value, tb))
    print(text, file=sys.stderr)
    try:
        d = xpadzap_data_dir()
        os.makedirs(d, exist_ok=True)
        with open(os.path.join(d, "gui-error.txt"), "a") as f:
            f.write(time.strftime("%Y-%m-%d %H:%M:%S ") + text + "\n")
    except Exception:
        pass


if __name__ == "__main__":
    sys.excepthook = log_exception
    # Qt settings from the user's desktop (made for a different Qt version) can crash the Qt that is bundled here
    for _k in ("QT_PLUGIN_PATH", "QT_QPA_PLATFORM_PLUGIN_PATH", "QT_QPA_PLATFORMTHEME", "QT_STYLE_OVERRIDE", "QML2_IMPORT_PATH"):
        os.environ.pop(_k, None)
    # X11 first when there is one (proper window borders everywhere); a Wayland-only session falls back to Wayland
    if "QT_QPA_PLATFORM" not in os.environ:
        os.environ["QT_QPA_PLATFORM"] = "xcb;wayland" if os.environ.get("DISPLAY") else "wayland;xcb"
    # the Steam Deck screen is small: 1.2x there. Elsewhere Qt scales to the desktop by itself. XPADZAP_SCALE overrides.
    if os.environ.get("XPADZAP_SCALE"):
        os.environ["QT_SCALE_FACTOR"] = os.environ["XPADZAP_SCALE"]
    elif is_steamos() and "QT_SCALE_FACTOR" not in os.environ:
        os.environ["QT_SCALE_FACTOR"] = "1.2"
    app = QApplication(sys.argv)
    write_startup_log(app)
    start_run_log()
    link_opener = LinkOpener()
    QDesktopServices.setUrlHandler("https", link_opener, "open_url")
    QDesktopServices.setUrlHandler("http", link_opener, "open_url")
    window = XPadZapApp()
    window.show()
    if not os.environ.get("XPADZAP_NO_POPUP"):
        QTimer.singleShot(300, window.early_software_popup)
    sys.exit(app.exec())
