#!/usr/bin/env python3
"""Idempotent custom patcher for Lucid Quickshell QML customizations.

Survives Lucid upgrades by patching the freshly installed v1.21+ QML files
without downgrading upstream features.
"""

from __future__ import annotations

import argparse
import datetime
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Callable

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from nautilus_integration import ensure_nautilus


DEFAULT_QS_DIR = Path.home() / ".config" / "quickshell"
DEFAULT_HYPR_DIR = Path.home() / ".config" / "hypr"
DEFAULT_LUCID_DIR = Path.home() / ".config" / "lucid"
DEFAULT_MATUGEN_DIR = Path.home() / ".config" / "matugen"
LOG_PATH = Path.home() / ".cache" / "quickshell" / "lucid-custom" / "apply.log"
LAUNCH_SHELL = Path.home() / ".config" / "lucid" / "launch-shell.sh"

CUSTOM_FILES: list[tuple[str, int]] = [
    ("lucidshot/ocr_boxes.py", 0o755),
    ("lucidshot/ShotStageText.qml", 0o644),
    ("lucidshot/ShotTextPicker.qml", 0o644),
    ("lucidshot/ShotTextPickerPanel.qml", 0o644),
    ("luciddocks/LauncherRowMenu.qml", 0o644),
    ("luciddocks/LauncherDragGhost.qml", 0o644),
]


class PatchError(RuntimeError):
    """Raised when an upstream anchor is missing after a Lucid update."""


@dataclass
class PatchResult:
    relpath: str
    status: str  # "applied", "already", "error"
    detail: str = ""


def log_line(msg: str) -> None:
    stamp = datetime.datetime.now().strftime("%Y-%m-%d %H:%M:%S")
    line = f"[{stamp}] {msg}"
    print(line)
    try:
        LOG_PATH.parent.mkdir(parents=True, exist_ok=True)
        with LOG_PATH.open("a", encoding="utf-8") as f:
            f.write(line + "\n")
    except OSError:
        pass


def replace_once(text: str, old: str, new: str, label: str) -> str:
    if new in text:
        return text
    count = text.count(old)
    if count != 1:
        raise PatchError(f"{label}: expected 1 match for exact anchor, found {count}")
    return text.replace(old, new, 1)


def sub_fn(
    text: str,
    pattern: str,
    builder: Callable[[re.Match[str]], str],
    label: str,
    flags: int = 0,
) -> str:
    matches = list(re.finditer(pattern, text, flags))
    if len(matches) != 1:
        raise PatchError(f"{label}: expected 1 regex match, found {len(matches)}")
    m = matches[0]
    return text[: m.start()] + builder(m) + text[m.end() :]


def atomic_write(path: Path, content: str) -> None:
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", dir=str(path.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            f.write(content)
        shutil.copymode(path, tmp_name)
        os.replace(tmp_name, path)
    except Exception:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


def patch_bt(text: str) -> str:
    if "systemctl is-active -q bluetooth.service" not in text:
        old_info = (
            '        command: ["sh", "-c", "bluetoothctl show 2>/dev/null '
            "| sed -n 's/^Controller \\\\([0-9A-F:]*\\\\).*/A=\\\\1/p;s/^\\\\s*Alias: /B=/p'; "
            'rfkill -J 2>/dev/null"]'
        )
        new_info = (
            '        command: ["sh", "-c", "if systemctl is-active -q bluetooth.service; then '
            "timeout 2s bluetoothctl show 2>/dev/null "
            "| sed -n 's/^Controller \\\\([0-9A-F:]*\\\\).*/A=\\\\1/p;s/^\\\\s*Alias: /B=/p'; fi; "
            'rfkill -J 2>/dev/null"]'
        )
        text = replace_once(text, old_info, new_info, "Bt.infoProc")

        old_push = (
            '        command: ["sh", "-c", "for d in $(bluetoothctl devices 2>/dev/null | cut -d\' \' -f2); '
            'do bluetoothctl info \\"$d\\" 2>/dev/null | grep -qi 00001105-0000-1000-8000-00805f9b34fb '
            '&& echo \\"$d\\"; done"]'
        )
        new_push = (
            '        command: ["sh", "-c", "systemctl is-active -q bluetooth.service || exit 0; '
            'for d in $(timeout 2s bluetoothctl devices 2>/dev/null | cut -d\' \' -f2); '
            'do timeout 2s bluetoothctl info \\"$d\\" 2>/dev/null | grep -qi 00001105-0000-1000-8000-00805f9b34fb '
            '&& echo \\"$d\\"; done"]'
        )
        text = replace_once(text, old_push, new_push, "Bt.pushProc")

    if "/.local/bin/lucid-rs" not in text:
        old_send = (
            '        const helper = Qt.resolvedUrl("lucidprefs/bt-send.py").toString().replace("file://", "");\n'
            '        Quickshell.execDetached(["python3", helper, "--address", address, "--name", name || "", "--"].concat(files || []));'
        )
        new_send = (
            '        const helper = Qt.resolvedUrl("lucidprefs/bt-send.py").toString().replace("file://", "");\n'
            '        const rustBin = Quickshell.env("HOME") + "/.local/bin/lucid-rs";\n'
            '        Quickshell.execDetached(["sh", "-c", "rs=\\"$1\\"; py=\\"$2\\"; addr=\\"$3\\"; name=\\"$4\\"; shift 4; if [ \\"${LUCID_USE_PYTHON:-0}\\" != \\"1\\" ] && [ -x \\"$rs\\" ]; then exec \\"$rs\\" bt-send --address \\"$addr\\" --name \\"$name\\" -- \\"$@\\"; else exec python3 \\"$py\\" --address \\"$addr\\" --name \\"$name\\" -- \\"$@\\"; fi", "sh", rustBin, helper, address, name || ""].concat(files || []));'
        )
        text = replace_once(text, old_send, new_send, "Bt.sendFiles")

    if '"bt-snapshot"' not in text:
        text = replace_once(
            text,
            "    // a power-on waiting for bluez to hear that rfkill let go\n"
            "    property bool powerPending: false\n",
            "    // a power-on waiting for bluez to hear that rfkill let go\n"
            "    property bool powerPending: false\n"
            '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
            '    property bool rustBtFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
            "    property bool rustBtOk: false\n",
            "Bt.rustBtProps",
        )
        text = replace_once(
            text,
            "    function probePush() {\n"
            "        pushProc.running = false;\n"
            "        pushProc.running = true;\n"
            "    }\n\n"
            "    function refresh() {\n"
            "        infoProc.running = false;\n"
            "        infoProc.running = true;\n"
            "        cardProc.running = false;\n"
            "        cardProc.running = true;\n"
            "        root.probePush();\n"
            "    }\n\n"
            "    onDeviceCountChanged: root.probePush()\n"
            "    Component.onCompleted: root.probePush()\n",
            "    function probePush() {\n"
            "        if (!root.rustBtFallback) {\n"
            "            root.refresh();\n"
            "            return ;\n"
            "        }\n"
            "        pushProc.running = false;\n"
            "        pushProc.running = true;\n"
            "    }\n\n"
            "    function refresh() {\n"
            "        if (!root.rustBtFallback) {\n"
            "            btSnapshotProc.running = false;\n"
            "            btSnapshotProc.running = true;\n"
            "            return ;\n"
            "        }\n"
            "        infoProc.running = false;\n"
            "        infoProc.running = true;\n"
            "        cardProc.running = false;\n"
            "        cardProc.running = true;\n"
            "        root.probePush();\n"
            "    }\n\n"
            "    onDeviceCountChanged: root.probePush()\n"
            "    Component.onCompleted: root.refresh()\n\n"
            "    Process {\n"
            "        id: btSnapshotProc\n\n"
            '        command: [root.rustBin, "bt-snapshot"]\n'
            "        onStarted: root.rustBtOk = false\n"
            "        onExited: (code) => {\n"
            "            if (!root.rustBtFallback && !root.rustBtOk && code !== 0 && !btSnapshotProc.running) {\n"
            "                root.rustBtFallback = true;\n"
            "                root.refresh();\n"
            "            }\n"
            "        }\n\n"
            "        stdout: StdioCollector {\n"
            "            onStreamFinished: {\n"
            "                try {\n"
            '                    const d = JSON.parse(this.text.trim() || "{}");\n'
            '                    if (typeof d.address === "string" && d.address !== "")\n'
            "                        root.address = d.address;\n"
            '                    if (typeof d.alias === "string" && d.alias !== "")\n'
            "                        root.alias = d.alias;\n"
            "                    root.softBlocked = !!d.softBlocked;\n"
            "                    root.hardBlocked = !!d.hardBlocked;\n"
            "                    root.pushTargets = Array.isArray(d.pushTargets) ? d.pushTargets : [];\n"
            "                    root.audioCards = Array.isArray(d.audioCards) ? d.audioCards : [];\n"
            "                    root.rustBtOk = true;\n"
            "                } catch (e) {\n"
            "                }\n"
            "            }\n"
            "        }\n\n"
            "    }\n\n"
            "    Process {\n"
            "        id: btWatchProc\n\n"
            "        running: !root.rustBtFallback\n"
            '        command: [root.rustBin, "bt-watch"]\n'
            "        onExited: (code) => {\n"
            "            if (!root.rustBtFallback && code !== 0 && !btWatchProc.running)\n"
            "                root.rustBtFallback = true;\n"
            "        }\n\n"
            "        stdout: SplitParser {\n"
            "            onRead: settle.restart()\n"
            "        }\n\n"
            "    }\n",
            "Bt.btSnapshotAndWatch",
        )
        text = replace_once(
            text,
            "    Timer {\n"
            "        interval: 20000\n"
            "        repeat: true\n"
            "        running: true\n"
            "        triggeredOnStart: true\n"
            "        onTriggered: root.refresh()\n"
            "    }\n",
            "    Timer {\n"
            "        interval: 20000\n"
            "        repeat: true\n"
            "        running: root.rustBtFallback\n"
            "        triggeredOnStart: true\n"
            "        onTriggered: root.refresh()\n"
            "    }\n",
            "Bt.pollTimerFallback",
        )

    return text


def patch_clip(text: str) -> str:
    if "function scheduleRefresh()" not in text:
        text = sub_fn(
            text,
            r"(    function refresh\(\) \{[\s\S]*?\n    \})\n",
            lambda m: (
                m.group(1)
                + "\n\n    function scheduleRefresh() {\n"
                + "        if (!root.available)\n"
                + "            return;\n\n"
                + "        refreshDebounce.restart();\n"
                + "    }\n"
            ),
            "Clip.scheduleRefresh",
        )

    if '"numId": parseInt(id, 10) || 0' not in text:
        text = replace_once(
            text,
            "for (var i = 0; i < lines.length && out.length < root.listLimit; i++) {",
            "for (var i = 0; i < lines.length; i++) {",
            "Clip.parseList loop",
        )
        text = replace_once(
            text,
            '                "id": id,\n                "preview":',
            '                "id": id,\n                "numId": parseInt(id, 10) || 0,\n                "preview":',
            "Clip.parseList numId",
        )
        text = sub_fn(
            text,
            r"(            out\.push\(\{[\s\S]*?\n            \}\);\n        \}\n)(        return out;)",
            lambda m: (
                m.group(1)
                + "        // Keep newest entries (highest cliphist IDs) first at the top\n"
                + "        out.sort(function(a, b) {\n"
                + "            return b.numId - a.numId;\n"
                + "        });\n"
                + "        if (out.length > root.listLimit)\n"
                + "            out.length = root.listLimit;\n\n"
                + m.group(2)
            ),
            "Clip.parseList sort",
        )

    if "id: refreshDebounce" not in text:
        text = sub_fn(
            text,
            r"(    Process \{\n        id: textWatch\n)",
            lambda m: (
                "    Timer {\n"
                "        id: refreshDebounce\n\n"
                "        interval: 40\n"
                "        onTriggered: root.refresh()\n"
                "    }\n\n"
                + m.group(1)
            ),
            "Clip.refreshDebounce",
        )

    if "root.scheduleRefresh()" not in text:
        old_watch = (
            "    Process {\n"
            "        id: textWatch\n\n"
            "        running: root.watching\n"
            '        command: ["wl-paste", "--type", "text", "--watch", "cliphist", "store"]\n'
            "    }\n\n"
            "    Process {\n"
            "        id: imageWatch\n\n"
            "        running: root.watching\n"
            '        command: ["wl-paste", "--type", "image", "--watch", "cliphist", "store"]\n'
            "    }"
        )
        new_watch = (
            "    Process {\n"
            "        id: textWatch\n\n"
            "        running: root.watching\n"
            '        command: ["wl-paste", "--type", "text", "--watch", "sh", "-c", "cliphist store && echo 1"]\n\n'
            "        stdout: SplitParser {\n"
            "            onRead: () => root.scheduleRefresh()\n"
            "        }\n"
            "    }\n\n"
            "    Process {\n"
            "        id: imageWatch\n\n"
            "        running: root.watching\n"
            '        command: ["wl-paste", "--type", "image", "--watch", "sh", "-c", "cliphist store && echo 1"]\n\n'
            "        stdout: SplitParser {\n"
            "            onRead: () => root.scheduleRefresh()\n"
            "        }\n"
            "    }"
        )
        text = replace_once(text, old_watch, new_watch, "Clip.watchers")

    if "wl-copy --type 'text/plain;charset=utf-8'" not in text:
        old_copy = (
            "    function copy(id) {\n"
            '        if (!root.available || id === "")\n'
            "            return;\n\n"
            "        // decode writes the original bytes, so wl-copy re-offers the real type\n"
            '        Quickshell.execDetached(["sh", "-c", "cliphist decode \\"$1\\" | wl-copy", "sh", String(id)]);\n'
            "    }"
        )
        new_copy = (
            "    function copy(id) {\n"
            '        if (!root.available || id === "")\n'
            "            return;\n\n"
            "        var entry = null;\n"
            "        for (var i = 0; i < root.entries.length; i++) {\n"
            "            if (root.entries[i].id === String(id)) {\n"
            "                entry = root.entries[i];\n"
            "                break;\n"
            "            }\n"
            "        }\n\n"
            "        // Force UTF-8 plain text for text entries so GTK/Electron/XWayland\n"
            "        // apps never reject snippets sniffed as application/json or text/x-*.\n"
            '        if (entry && entry.kind !== "image" && entry.kind !== "binary")\n'
            '            Quickshell.execDetached(["sh", "-c", "cliphist decode \\"$1\\" | wl-copy --type \'text/plain;charset=utf-8\' >/dev/null 2>&1", "sh", String(id)]);\n'
            "        else\n"
            '            Quickshell.execDetached(["sh", "-c", "cliphist decode \\"$1\\" | wl-copy >/dev/null 2>&1", "sh", String(id)]);\n'
            "    }"
        )
        text = replace_once(text, old_copy, new_copy, "Clip.copyMimeFix")

    if "id: clipWatch" not in text:
        text = replace_once(
            text,
            "    readonly property bool watching: root.available && Prefs.clipboardEnabled\n",
            (
                "    readonly property bool watching: root.available && Prefs.clipboardEnabled\n"
                '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
                '    property bool rustClipFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
            ),
            "Clip.rustProps",
        )
        old_procs = (
            "    Process {\n"
            "        id: textWatch\n\n"
            "        running: root.watching\n"
            '        command: ["wl-paste", "--type", "text", "--watch", "sh", "-c", "cliphist store && echo 1"]\n\n'
            "        stdout: SplitParser {\n"
            "            onRead: () => root.scheduleRefresh()\n"
            "        }\n"
            "    }\n\n"
            "    Process {\n"
            "        id: imageWatch\n\n"
            "        running: root.watching\n"
            '        command: ["wl-paste", "--type", "image", "--watch", "sh", "-c", "cliphist store && echo 1"]\n\n'
            "        stdout: SplitParser {\n"
            "            onRead: () => root.scheduleRefresh()\n"
            "        }\n"
            "    }"
        )
        new_procs = (
            "    Process {\n"
            "        id: clipWatch\n\n"
            "        running: root.watching && !root.rustClipFallback\n"
            '        command: [root.rustBin, "clip-watch"]\n'
            "        onExited: (code) => {\n"
            "            if (root.watching && code !== 0)\n"
            "                root.rustClipFallback = true;\n"
            "        }\n\n"
            "        stdout: SplitParser {\n"
            "            onRead: () => root.scheduleRefresh()\n"
            "        }\n"
            "    }\n\n"
            "    Process {\n"
            "        id: textWatch\n\n"
            "        running: root.watching && root.rustClipFallback\n"
            '        command: ["wl-paste", "--type", "text", "--watch", "sh", "-c", "cliphist store && echo 1"]\n\n'
            "        stdout: SplitParser {\n"
            "            onRead: () => root.scheduleRefresh()\n"
            "        }\n"
            "    }\n\n"
            "    Process {\n"
            "        id: imageWatch\n\n"
            "        running: root.watching && root.rustClipFallback\n"
            '        command: ["wl-paste", "--type", "image", "--watch", "sh", "-c", "cliphist store && echo 1"]\n\n'
            "        stdout: SplitParser {\n"
            "            onRead: () => root.scheduleRefresh()\n"
            "        }\n"
            "    }"
        )
        text = replace_once(text, old_procs, new_procs, "Clip.clipWatch")

    return text


def patch_prefs(text: str) -> str:
    text = text.replace('"mediaHideIdle": false,', '"mediaHideIdle": true,')
    text = text.replace("property bool mediaHideIdle: false", "property bool mediaHideIdle: true")
    if '"mediaHideIdle": true' not in text or "property bool mediaHideIdle: true" not in text:
        raise PatchError("Prefs.mediaHideIdle: expected default or property declaration not found")

    if "user-themes-list" not in text:
        text = replace_once(
            text,
            '    Process {\n        id: userThemeScan\n',
            '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
            '    property bool rustThemeScanFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
            '    property bool rustThemeScanOk: false\n\n'
            '    Process {\n        id: userThemeScan\n',
            "Prefs.rustThemeProps",
        )
        old_scan = (
            '        command: ["python3", "-c", "import json,glob,os;print(json.dumps([json.load(open(f)) for f in sorted(glob.glob(os.path.expanduser(\'~/.config/lucid/themes/*/meta.json\')))]))"]\n\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                try {\n'
            '                    root.userThemes = JSON.parse(text.trim() || "[]");\n'
            '                } catch (e) {\n'
            '                    root.userThemes = [];\n'
            '                }\n'
            '            }\n'
            '        }\n'
        )
        new_scan = (
            '        command: root.rustThemeScanFallback ? ["python3", "-c", "import json,glob,os;print(json.dumps([json.load(open(f)) for f in sorted(glob.glob(os.path.expanduser(\'~/.config/lucid/themes/*/meta.json\')))]))"] : [root.rustBin, "user-themes-list"]\n'
            '        onStarted: root.rustThemeScanOk = false\n'
            '        onExited: (code) => {\n'
            '            if (!root.rustThemeScanFallback && !root.rustThemeScanOk && code !== 0 && !userThemeScan.running) {\n'
            '                root.rustThemeScanFallback = true;\n'
            '                userThemeScan.running = true;\n'
            '            }\n'
            '        }\n\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                if (!root.rustThemeScanFallback && text.trim() === "")\n'
            '                    return ;\n\n'
            '                try {\n'
            '                    root.userThemes = JSON.parse(text.trim() || "[]");\n'
            '                    root.rustThemeScanOk = true;\n'
            '                } catch (e) {\n'
            '                    if (!root.rustThemeScanFallback)\n'
            '                        return ;\n\n'
            '                    root.userThemes = [];\n'
            '                }\n'
            '            }\n'
            '        }\n'
        )
        text = replace_once(text, old_scan, new_scan, "Prefs.userThemeScan")
    return text


def patch_mpris(text: str) -> str:
    if "readonly property bool hasMedia:" not in text:
        text = sub_fn(
            text,
            r"(    readonly property bool isPlaying: root\.player \? root\.player\.isPlaying : false\n)",
            lambda m: (
                m.group(1)
                + "    readonly property bool hasMedia: {\n"
                + "        if (!root.player)\n"
                + "            return false;\n"
                + "        if (root.isPlaying)\n"
                + "            return true;\n"
                + "        if (root.player.playbackState === MprisPlaybackState.Paused)\n"
                + "            return true;\n"
                + "        if (root.player.trackTitle && root.player.trackTitle.length > 0)\n"
                + "            return true;\n"
                + "        return false;\n"
                + "    }\n"
            ),
            "Mpris.hasMedia",
        )

    text = replace_once(
        text,
        'shown: Prefs.barHas("media") && !(Prefs.mediaHideIdle && root.player === null)',
        'shown: Prefs.barHas("media") && !(Prefs.mediaHideIdle && !root.hasMedia)',
        "Mpris.shown",
    )
    return text


def patch_active_window(text: str) -> str:
    if "Свернуть все окна" not in text:
        actions_body = '''
                ActionButton {
                    label: "✕ Закрыть окно"
                    danger: true
                    onClicked: {
                        root.expanded = false;
                        root.act(root.active, "hl.dsp.window.close", []);
                    }
                }

                ActionButton {
                    label: "🗕 Свернуть окно"
                    onClicked: {
                        root.expanded = false;
                        root.act(root.active, "hl.dsp.window.move", ["workspace = \\"special:minimized\\"", "follow = false"]);
                    }
                }

                ActionButton {
                    readonly property bool isFull: (root.info.fullscreen || 0) > 0
                    label: isFull ? "🗗 Восстановить" : "🗖 Развернуть"
                    on: isFull
                    onClicked: {
                        root.expanded = false;
                        root.act(root.active, "hl.dsp.window.fullscreen", ["mode = \\"fullscreen\\""]);
                    }
                }

                ActionButton {
                    label: root.info.floating ? "🔲 В плитку" : "🪟 Плавающее"
                    on: root.info.floating === true
                    onClicked: root.act(root.active, "hl.dsp.window.float", ["action = \\"toggle\\""])
                }

                ActionButton {
                    visible: root.info.floating === true
                    label: "⌖ По центру"
                    onClicked: root.act(root.active, "hl.dsp.window.center", [])
                }

                ActionButton {
                    visible: root.info.floating === true
                    label: root.info.pinned ? "📌 Закреплено" : "📌 Закрепить"
                    on: root.info.pinned === true
                    onClicked: root.act(root.active, "hl.dsp.window.pin", [])
                }

                ActionButton {
                    label: "✕ Закрыть все окна"
                    danger: true
                    onClicked: {
                        root.expanded = false;
                        for (var i = 0; i < root.here.length; i++) {
                            root.act(root.here[i], "hl.dsp.window.close", []);
                        }
                    }
                }

                ActionButton {
                    label: "🗕 Свернуть все окна"
                    onClicked: {
                        root.expanded = false;
                        for (var i = 0; i < root.here.length; i++) {
                            root.act(root.here[i], "hl.dsp.window.move", ["workspace = \\"special:minimized\\"", "follow = false"]);
                        }
                    }
                }

                ActionButton {
                    label: "🗖 Развернуть все окна"
                    onClicked: {
                        root.expanded = false;
                        var targetWs = root.currentWs > 0 ? String(root.currentWs) : "1";
                        var wins = Hyprland.toplevels.values;
                        for (var i = 0; i < wins.length; i++) {
                            var w = wins[i];
                            var wWsName = w && w.workspace ? String(w.workspace.name || "") : "";
                            if (wWsName === "special:minimized") {
                                root.act(w, "hl.dsp.window.move", ["workspace = " + targetWs, "follow = false"]);
                            }
                        }
                    }
                }

'''
        text = sub_fn(
            text,
            r'(            Flow \{\n                width: parent\.width\n                spacing: Theme\.dp\(6\)\n)[\s\S]*?(            \}\n\n            SectionLabel \{\n                text: (?:I18n\.tr\()?"Move to workspace"\)?)',
            lambda m: m.group(1) + actions_body + m.group(2),
            "ActiveWindow.actions",
        )

    if 'text: "Move to workspace"' in text:
        text = replace_once(
            text,
            'text: "Move to workspace"',
            'text: "Переместить на рабочий стол"',
            "ActiveWindow.moveLabel",
        )
    if 'text: "Also on this workspace"' in text:
        text = replace_once(
            text,
            'text: "Also on this workspace"',
            'text: "Другие окна на этом столе"',
            "ActiveWindow.othersLabel",
        )
    return text


def patch_systray(text: str) -> str:
    if not re.search(r"^\s*import Quickshell\.Hyprland\s*$", text, re.MULTILINE):
        text = replace_once(
            text,
            "import Quickshell\n",
            "import Quickshell\nimport Quickshell.Hyprland\n",
            "SysTray.importHyprland",
        )

    if "property var minimizedAddrs: []" not in text:
        systray_methods = '''
    // Track minimized windows so they can be restored accurately
    property var minimizedAddrs: []

    function addressOf(t) {
        if (!t) return "";
        const a = String(t.address || "");
        return a === "" ? "" : (a.indexOf("0x") === 0 ? a : "0x" + a);
    }

    function getVisibleWindowsOnCurrentWorkspace() {
        const ws = Hyprland.focusedWorkspace;
        if (!ws) return [];
        const wsId = ws.id;
        const wsName = String(ws.name || "");
        const wins = (Hyprland.toplevels && Hyprland.toplevels.values) ? Hyprland.toplevels.values : [];
        const list = [];
        for (let i = 0; i < wins.length; i++) {
            const t = wins[i];
            if (!t) continue;
            const o = t.lastIpcObject;
            const wWs = t.workspace || (o ? o.workspace : null);
            if (!wWs) continue;
            const wWsId = wWs.id !== undefined ? wWs.id : (o && o.workspace ? o.workspace.id : undefined);
            const wWsName = String(wWs.name || (o && o.workspace ? o.workspace.name : "") || "");
            if (wWsName.indexOf("special:") === 0) continue;
            if (wWsId === wsId || (wsName !== "" && wWsName === wsName)) {
                const addr = root.addressOf(t);
                if (addr !== "")
                    list.push({ toplevel: t, address: addr });
            }
        }
        return list;
    }

    function getMinimizedWindows() {
        const wins = (Hyprland.toplevels && Hyprland.toplevels.values) ? Hyprland.toplevels.values : [];
        const list = [];
        for (let i = 0; i < wins.length; i++) {
            const t = wins[i];
            if (!t) continue;
            const o = t.lastIpcObject;
            const wWs = t.workspace || (o ? o.workspace : null);
            const wWsName = String((wWs && wWs.name) || (o && o.workspace && o.workspace.name) || "");
            if (wWsName === "special:minimized") {
                const addr = root.addressOf(t);
                if (addr !== "")
                    list.push({ toplevel: t, address: addr });
            }
        }
        return list;
    }

    readonly property bool areWindowsMinimized: {
        const visibleWins = root.getVisibleWindowsOnCurrentWorkspace();
        const minWins = root.getMinimizedWindows();
        return visibleWins.length === 0 && (root.minimizedAddrs.length > 0 || minWins.length > 0);
    }

    function minimizeAllWindows() {
        const visibleWins = root.getVisibleWindowsOnCurrentWorkspace();
        if (visibleWins.length === 0) return;

        const addrs = [];
        for (let i = 0; i < visibleWins.length; i++) {
            const addr = visibleWins[i].address;
            addrs.push(addr);
            Hyprland.dispatch("hl.dsp.window.move({ window = \\"address:" + addr + "\\", workspace = \\"special:minimized\\", follow = false })");
        }
        root.minimizedAddrs = addrs;
    }

    function restoreAllWindows() {
        const ws = Hyprland.focusedWorkspace;
        const targetWs = String((ws && (ws.id || ws.name)) || "1");
        let toRestore = [];

        if (root.minimizedAddrs.length > 0) {
            toRestore = root.minimizedAddrs.slice();
        } else {
            const minWins = root.getMinimizedWindows();
            for (let i = 0; i < minWins.length; i++) {
                toRestore.push(minWins[i].address);
            }
        }

        for (let j = 0; j < toRestore.length; j++) {
            const addr = toRestore[j];
            Hyprland.dispatch("hl.dsp.window.move({ window = \\"address:" + addr + "\\", workspace = " + targetWs + ", follow = false })");
        }
        if (toRestore.length > 0) {
            Hyprland.dispatch("hl.dsp.focus({ window = \\"address:" + toRestore[0] + "\\" })");
        }
        root.minimizedAddrs = [];
    }

    function toggleMinimizeAll() {
        const visibleWins = root.getVisibleWindowsOnCurrentWorkspace();
        if (visibleWins.length > 0)
            root.minimizeAllWindows();
        else
            root.restoreAllWindows();
    }
'''
        text = sub_fn(
            text,
            r"(BarPill \{\n    id: root\n)",
            lambda m: m.group(1) + systray_methods,
            "SysTray.methods",
        )

    if "id: minBtnBox" not in text:
        min_btn_qml = '''                    Item {
                        id: minBtnBox

                        width: minBtn.width
                        height: minBtn.height
                        anchors.right: sheetButton.left
                        anchors.rightMargin: Theme.dp(6)
                        anchors.verticalCenter: parent.verticalCenter

                        IconButton {
                            id: minBtn

                            size: "xs"
                            variant: "tonal"
                            icon: root.areWindowsMinimized ? "fit_screen" : "desktop_windows"
                            iconFill: root.areWindowsMinimized ? 1 : 0
                            containerOverride: root.areWindowsMinimized ? Theme.primary : Theme.secondaryContainer
                            tintOverride: root.areWindowsMinimized ? Theme.fgPrimary : Theme.fgSecondaryContainer
                            onClicked: root.toggleMinimizeAll()
                            onRightClicked: root.restoreAllWindows()
                        }

                        HoverHandler {
                            id: minHover
                        }

                        Rectangle {
                            id: tipBubble

                            anchors.right: parent.right
                            anchors.top: parent.bottom
                            anchors.topMargin: Theme.dp(6)
                            z: 999
                            visible: opacity > 0.01
                            opacity: minHover.hovered ? 1 : 0
                            scale: minHover.hovered ? 1 : 0.92
                            implicitWidth: tipText.implicitWidth + Theme.dp(16)
                            implicitHeight: tipText.implicitHeight + Theme.dp(10)
                            radius: Theme.rad(6)
                            color: Theme.inverseSurface
                            border.width: 1
                            border.color: Theme.alpha(Theme.outline, 0.4)

                            Behavior on opacity {
                                NumberAnimation {
                                    duration: Theme.durFastEffects
                                }
                            }

                            Behavior on scale {
                                NumberAnimation {
                                    duration: Theme.durFastEffects
                                    easing.type: Easing.OutQuad
                                }
                            }

                            Text {
                                id: tipText

                                anchors.centerIn: parent
                                text: root.areWindowsMinimized ? "Восстановить окна" : "Свернуть все окна"
                                color: Theme.fgInverseSurface
                                font.family: Theme.fontFamily
                                font.pixelSize: Theme.fs(11)
                                font.variableAxes: Theme.axes(Theme.fs(11), 500, 0)
                            }
                        }
                    }

'''
        text = sub_fn(
            text,
            r"(                Item \{\n                    width: parent\.width\n                    height: Theme\.dp\(44\)\n)"
            r"(\n                    // on the rows' icon column[\s\S]*?\n                    \})\n\n"
            r"                    LText \{\n                        anchors\.right: sheetButton\.left\n                        anchors\.rightMargin: Theme\.dp\(4\)([\s\S]*?\n                    \})\n\n"
            r"(                    IconButton \{\n                        id: sheetButton)",
            lambda m: (
                "                Item {\n"
                "                    width: parent.width\n"
                "                    height: Theme.dp(44)\n"
                "                    z: 20\n"
                + m.group(2)
                + "\n\n                    LText {\n"
                + "                        anchors.right: minBtnBox.left\n"
                + "                        anchors.rightMargin: Theme.dp(8)"
                + m.group(3)
                + "\n\n"
                + min_btn_qml
                + m.group(4)
            ),
            "SysTray.headerButton",
        )

    return text


def patch_dock_icons(text: str) -> str:
    if "readonly property string minimize:" in text:
        return text
    return replace_once(
        text,
        '    readonly property string closeWindow: "close"\n',
        '    readonly property string closeWindow: "close"\n    readonly property string minimize: "minimize"\n    readonly property string maximize: "fullscreen"\n',
        "DockIcons.glyphs",
    )


def patch_context_menu(text: str) -> str:
    if '"id": "minimizeAll"' in text:
        return text
    new_actions = '''        if (menu.windowCount > 0) {
            arr.push({
                "id": "close",
                "label": "Закрыть окно",
                "glyph": DockIcons.closeWindow,
                "danger": true,
                "divider": true
            });
            arr.push({
                "id": "minimize",
                "label": "Свернуть окно",
                "glyph": DockIcons.minimize,
                "danger": false,
                "divider": false
            });
            arr.push({
                "id": "maximize",
                "label": "Развернуть окно",
                "glyph": DockIcons.maximize,
                "danger": false,
                "divider": false
            });
        }

        arr.push({
            "id": "closeAll",
            "label": "Закрыть все окна",
            "glyph": DockIcons.closeWindow,
            "danger": true,
            "divider": true
        });
        arr.push({
            "id": "minimizeAll",
            "label": "Свернуть все окна",
            "glyph": DockIcons.minimize,
            "danger": false,
            "divider": false
        });
        arr.push({
            "id": "restoreAll",
            "label": "Развернуть все окна",
            "glyph": DockIcons.maximize,
            "danger": false,
            "divider": false
        });'''
    return sub_fn(
        text,
        r'        if \(menu\.windowCount > 0\)\s+arr\.push\(\{\s+"id": "close",[\s\S]*?\}\);\s+if \(menu\.windowCount > 1\)\s+arr\.push\(\{\s+"id": "closeAll",[\s\S]*?\}\);',
        lambda _: new_actions,
        "ContextMenu.actions",
    )


def patch_focus_dispatch_single(expr_var: str, label: str) -> Callable[[str], str]:
    def _patch(text: str) -> str:
        if "focus_or_unminimize" in text:
            return text
        if label in ("DockItem", "StackPopup"):
            old = f'Hyprland.dispatch("hl.dsp.focus({{window=\'address:" + {expr_var} + "\'}})");'
            new = f'Hyprland.dispatch("(focus_or_unminimize and focus_or_unminimize(\\"" + {expr_var} + "\\") or hl.dsp.focus({{window=\'address:" + {expr_var} + "\'}}))");'
            return replace_once(text, old, new, label)
        old = f'Hyprland.dispatch("hl.dsp.focus({{ window = \\"address:" + {expr_var} + "\\" }})")'
        new = f'Hyprland.dispatch("(focus_or_unminimize and focus_or_unminimize(\\"" + {expr_var} + "\\") or hl.dsp.focus({{ window = \\"address:" + {expr_var} + "\\" }}))")'
        return replace_once(text, old, new, label)

    return _patch


def patch_switcher(text: str) -> str:
    text = patch_focus_dispatch_single("focusLater.address", "Switcher")(text)
    if not re.search(
        r"visible:\s*false\s*\n\s*anchors\.right:\s*parent\.right\s*\n\s*anchors\.left:\s*countRow\.right",
        text,
    ):
        text = replace_once(
            text,
            "                LText {\n"
            "                    anchors.right: parent.right\n"
            "                    anchors.left: countRow.right\n"
            "                    anchors.leftMargin: Theme.dp(16)\n"
            "                    anchors.verticalCenter: countRow.verticalCenter\n"
            "                    horizontalAlignment: Text.AlignRight\n"
            "                    elide: Text.ElideLeft\n"
            '                    role: "labelMedium"\n'
            "                    color: Theme.subtextDim\n"
            '                    text: sw.count > 0 ? I18n.tr("Tab to move  ·  Enter to switch  ·  Del to close  ·  Esc to cancel") : I18n.tr("Esc to close")\n',
            "                LText {\n"
            "                    visible: false\n"
            "                    anchors.right: parent.right\n"
            "                    anchors.left: countRow.right\n"
            "                    anchors.leftMargin: Theme.dp(16)\n"
            "                    anchors.verticalCenter: countRow.verticalCenter\n"
            "                    horizontalAlignment: Text.AlignRight\n"
            "                    elide: Text.ElideLeft\n"
            '                    role: "labelMedium"\n'
            "                    color: Theme.subtextDim\n"
            '                    text: sw.count > 0 ? I18n.tr("Tab to move  ·  Enter to switch  ·  Del to close  ·  Esc to cancel") : I18n.tr("Esc to close")\n',
            "Switcher.hideHints",
        )
    if "id: stageLoader" in text:
        return text

    text = replace_once(
        text,
        "    function show(back) {\n"
        "        sw.onScreen = Monitors.focusedScreen || Monitors.mainScreen;\n"
        "        Hyprland.refreshToplevels();\n"
        "        rows.clear();\n"
        "        const list = sw.ranked();\n"
        "        for (let i = 0; i < list.length; i++) rows.append({\n"
        '            "address": list[i]\n'
        "        });\n"
        "        sw.openedBack = back === true;\n"
        "        sw.moved = false;\n"
        "        sw.pointerAt = Qt.point(-1, -1);\n"
        "        sw.pointerLive = false;\n"
        "        sw.glide = false;\n"
        "        sw.index = sw.startIndex();\n"
        "        view.contentY = 0;\n"
        "        sw.open = true;\n"
        "        settle.restart();\n"
        "        cardJelly.kickAfter(Math.min(0.06, Theme.dp(14) / Math.max(1, card.height)), Math.round(Theme.durFastEffects * 0.4));\n",
        "    function show(back) {\n"
        "        stageUnloadTimer.stop();\n"
        "        stageLoader.active = true;\n"
        "        sw.onScreen = Monitors.focusedScreen || Monitors.mainScreen;\n"
        "        Hyprland.refreshToplevels();\n"
        "        rows.clear();\n"
        "        const list = sw.ranked();\n"
        "        for (let i = 0; i < list.length; i++) rows.append({\n"
        '            "address": list[i]\n'
        "        });\n"
        "        sw.openedBack = back === true;\n"
        "        sw.moved = false;\n"
        "        sw.pointerAt = Qt.point(-1, -1);\n"
        "        sw.pointerLive = false;\n"
        "        sw.glide = false;\n"
        "        sw.index = sw.startIndex();\n"
        "        if (stageLoader.item)\n"
        "            stageLoader.item.view.contentY = 0;\n"
        "        sw.open = true;\n"
        "        settle.restart();\n"
        "        if (stageLoader.item)\n"
        "            stageLoader.item.cardJelly.kickAfter(Math.min(0.06, Theme.dp(14) / Math.max(1, stageLoader.item.card.height)), Math.round(Theme.durFastEffects * 0.4));\n",
        "Switcher.show",
    )
    text = replace_once(
        text,
        "    function ensureVisible() {\n"
        "        if (!view.interactive)\n"
        "            return ;\n\n"
        "        const top = sw.cellY(sw.index);\n"
        "        if (top < view.contentY)\n"
        "            view.contentY = top;\n"
        "        else if (top + sw.fit.h + Theme.dp(12) > view.contentY + view.height)\n"
        "            view.contentY = top + sw.fit.h + Theme.dp(12) - view.height;\n"
        "    }\n",
        "    function ensureVisible() {\n"
        "        const v = stageLoader.item ? stageLoader.item.view : null;\n"
        "        if (!v || !v.interactive)\n"
        "            return ;\n\n"
        "        const top = sw.cellY(sw.index);\n"
        "        if (top < v.contentY)\n"
        "            v.contentY = top;\n"
        "        else if (top + sw.fit.h + Theme.dp(12) > v.contentY + v.height)\n"
        "            v.contentY = top + sw.fit.h + Theme.dp(12) - v.height;\n"
        "    }\n",
        "Switcher.ensureVisible",
    )
    text = replace_once(
        text,
        "    BackgroundEffect.blurRegion: Theme.blurAmount > 0 && sw.open ? cardRegion : null\n",
        "    BackgroundEffect.blurRegion: Theme.blurAmount > 0 && sw.open && !!stageLoader.item ? cardRegion : null\n"
        "    onVisibleChanged: {\n"
        "        if (!visible && !sw.open)\n"
        "            stageUnloadTimer.restart();\n"
        "        else\n"
        "            stageUnloadTimer.stop();\n"
        "    }\n",
        "Switcher.blurRegion",
    )
    text = replace_once(
        text,
        "        readonly property real px: card.x + cardJelly.shiftX\n"
        "        readonly property real py: card.y + cardJelly.shiftY\n"
        "        readonly property real pw: card.width * cardJelly.xScale\n"
        "        readonly property real ph: card.height * cardJelly.yScale\n",
        "        readonly property var _c: stageLoader.item ? stageLoader.item.card : null\n"
        "        readonly property var _j: stageLoader.item ? stageLoader.item.cardJelly : null\n"
        "        readonly property real px: _c && _j ? (_c.x + _j.shiftX) : 0\n"
        "        readonly property real py: _c && _j ? (_c.y + _j.shiftY) : 0\n"
        "        readonly property real pw: _c && _j ? (_c.width * _j.xScale) : 0\n"
        "        readonly property real ph: _c && _j ? (_c.height * _j.yScale) : 0\n",
        "Switcher.cardRegion",
    )

    stage_start = "    Item {\n        id: stage\n"
    idx = text.find(stage_start)
    if idx < 0:
        raise PatchError("Switcher.stage: missing stage block")
    end_idx = text.rfind("\n}\n")
    if end_idx < 0:
        end_idx = text.rfind("\n}")
    if end_idx <= idx:
        raise PatchError("Switcher.stage: missing closing brace")
    inner_body = text[idx + len(stage_start) : end_idx]
    reindented = "\n".join(("            " + ln) if ln else "" for ln in inner_body.splitlines())
    loader_block = (
        "    Timer {\n"
        "        id: stageUnloadTimer\n\n"
        "        interval: 1500\n"
        "        onTriggered: {\n"
        "            if (!sw.open && sw.reveal <= 0.01)\n"
        "                stageLoader.active = false;\n"
        "        }\n"
        "    }\n\n"
        "    Loader {\n"
        "        id: stageLoader\n\n"
        "        active: false\n"
        "        asynchronous: false\n"
        "        anchors.fill: parent\n\n"
        "        sourceComponent: Component {\n"
        "            Item {\n"
        "                id: stage\n\n"
        "                property alias view: view\n"
        "                property alias card: card\n"
        "                property alias cardJelly: cardJelly\n"
        f"{reindented}\n"
        "        }\n"
        "    }\n"
    )
    return text[:idx] + loader_block + text[end_idx:]


def patch_launcher_face(text: str) -> str:
    if "readonly property bool atTop:" not in text:
        text = sub_fn(
            text,
            r"(    readonly property bool listVisible: !face\.pickerMode\n)",
            lambda m: m.group(1) + "    readonly property bool atTop: resultList.currentIndex === 0 && !resultList.scrolled\n",
            "LauncherFace.atTop",
        )

    if "signal pinToggled(" not in text:
        text = replace_once(
            text,
            "    signal hideRequested(int index)\n",
            "    signal hideRequested(int index)\n"
            "    signal pinToggled(int index)\n"
            "    signal pinTopRequested(int index)\n"
            "    signal pinsReordered(var order)\n",
            "LauncherFace.pinSignals",
        )

    if "resultList.closeRowMenu();" not in text:
        text = replace_once(
            text,
            "    function resetSelection() {\n"
            "        resultList.resetSelection();\n"
            "    }\n",
            "    function resetSelection() {\n"
            "        resultList.closeRowMenu();\n"
            "        resultList.resetSelection();\n"
            "    }\n",
            "LauncherFace.resetCloseMenu",
        )
        text = replace_once(
            text,
            "        if (!face.visible) {\n",
            "        if (!face.visible) {\n"
            "            resultList.closeRowMenu();\n",
            "LauncherFace.hideCloseMenu",
        )

    if "onPinToggled:" not in text:
        text = replace_once(
            text,
            "            onHideRequested: (index) => {\n"
            "                return face.hideRequested(index);\n"
            "            }\n",
            "            onHideRequested: (index) => {\n"
            "                return face.hideRequested(index);\n"
            "            }\n"
            "            onPinToggled: (index) => {\n"
            "                return face.pinToggled(index);\n"
            "            }\n"
            "            onPinTopRequested: (index) => {\n"
            "                return face.pinTopRequested(index);\n"
            "            }\n"
            "            onPinsReordered: (order) => {\n"
            "                return face.pinsReordered(order);\n"
            "            }\n",
            "LauncherFace.forwardPinSignals",
        )

    if "if (resultList.rowMenuOpen)" not in text:
        text = replace_once(
            text,
            "            Keys.onEscapePressed: face.closeRequested()\n",
            "            Keys.onEscapePressed: {\n"
            "                if (resultList.rowMenuOpen)\n"
            "                    resultList.closeRowMenu();\n"
            "                else\n"
            "                    face.closeRequested();\n"
            "            }\n",
            "LauncherFace.escapeCloseRowMenu",
        )

    return text


def patch_launcher_list(text: str) -> str:
    if "signal pinToggled(" not in text:
        text = replace_once(
            text,
            "    signal hideRequested(int index)\n"
            "    signal prefixChosen(string prefix)\n",
            "    signal hideRequested(int index)\n"
            "    signal pinToggled(int index)\n"
            "    signal pinTopRequested(int index)\n"
            "    signal pinsReordered(var order)\n"
            "    signal prefixChosen(string prefix)\n\n"
            "    readonly property bool rowMenuOpen: rowMenu.open\n"
            "    property bool draggingPin: false\n"
            "    property bool settlingPin: false\n"
            "    property bool justFinishedDrag: false\n"
            "    property int dragSlotIndex: -1\n"
            "    property int dragPinStart: -1\n"
            "    property int dragPinEnd: -1\n"
            "    property real dragGrabOffsetY: 0\n"
            "    property real dragMinY: 0\n"
            "    property real dragMaxY: 0\n\n"
            "    onQueryChanged: list.closeRowMenu()\n",
            "LauncherList.pinSignalsAndState",
        )

    if "function beginPinDrag(" not in text:
        helpers = (
            "    function closeRowMenu() {\n"
            "        rowMenu.close();\n"
            "    }\n\n"
            "    function pinnedRange() {\n"
            "        var start = -1;\n"
            "        var end = -1;\n"
            "        if (!list.model)\n"
            '            return { "start": -1, "end": -1 };\n'
            "        for (var i = 0; i < list.model.count; i++) {\n"
            "            var r = list.model.get(i);\n"
            "            if (r && r.pinnedRow === true) {\n"
            "                if (start === -1)\n"
            "                    start = i;\n"
            "                end = i;\n"
            "            } else if (start !== -1) {\n"
            "                break;\n"
            "            }\n"
            "        }\n"
            '        return { "start": start, "end": end };\n'
            "    }\n\n"
            "    function pinnedPositionOf(appBase) {\n"
            '        if (!list.model || !appBase || appBase === "")\n'
            "            return -1;\n"
            "        var pos = 0;\n"
            "        for (var i = 0; i < list.model.count; i++) {\n"
            "            var r = list.model.get(i);\n"
            "            if (r && r.pinnedRow === true) {\n"
            "                if (r.appBase === appBase)\n"
            "                    return pos;\n"
            "                pos++;\n"
            "            }\n"
            "        }\n"
            "        return -1;\n"
            "    }\n\n"
            "    function openRowMenu(index, x, y) {\n"
            "        var r = list.rowAt(index);\n"
            '        if (!r || r.kind !== "app" || r.disabled)\n'
            "            return ;\n"
            "        list.currentIndex = index;\n"
            "        rowMenu.showAt(index, r.title, r.pinned === true, list.pinnedPositionOf(r.appBase), x, y);\n"
            "    }\n\n"
            "    function beginPinDrag(index, delegateItem, pointerListY, grabLocalY) {\n"
            "        var range = list.pinnedRange();\n"
            "        if (range.start < 0 || index < range.start || index > range.end || range.end <= range.start)\n"
            "            return false;\n"
            "        var r = list.rowAt(index);\n"
            "        if (!r || r.pinnedRow !== true)\n"
            "            return false;\n"
            "        list.closeRowMenu();\n"
            "        pinSettleTimer.stop();\n"
            "        list.settlingPin = false;\n"
            "        list.dragPinStart = range.start;\n"
            "        list.dragPinEnd = range.end;\n"
            "        list.dragSlotIndex = index;\n"
            "        list.dragGrabOffsetY = grabLocalY;\n"
            "        list.dragMinY = list.rowY(range.start) - view.contentY;\n"
            "        list.dragMaxY = list.rowY(range.end) + list.rowHeight(range.end) - delegateItem.height - view.contentY;\n"
            "        dragGhost.width = delegateItem.width;\n"
            "        dragGhost.height = delegateItem.height;\n"
            "        dragGhost.title = r.title;\n"
            "        dragGhost.subtitle = r.subtitle;\n"
            "        dragGhost.iconName = r.iconName;\n"
            "        dragGhost.appSlot = r.appSlot;\n"
            "        dragGhost.running = r.running === true;\n"
            "        dragGhost.targetY = Math.max(list.dragMinY, Math.min(list.dragMaxY, pointerListY - grabLocalY));\n"
            "        view.interactive = false;\n"
            "        list.currentIndex = index;\n"
            "        list.draggingPin = true;\n"
            "        return true;\n"
            "    }\n\n"
            "    function updatePinDrag(pointerListY) {\n"
            "        if (!list.draggingPin || list.dragSlotIndex < 0)\n"
            "            return ;\n"
            "        var y = Math.max(list.dragMinY, Math.min(list.dragMaxY, pointerListY - list.dragGrabOffsetY));\n"
            "        dragGhost.targetY = y;\n"
            "        var centerY = y + dragGhost.height / 2 + view.contentY;\n"
            "        while (list.dragSlotIndex > list.dragPinStart) {\n"
            "            var prevIdx = list.dragSlotIndex - 1;\n"
            "            var prevMid = list.rowY(prevIdx) + list.rowHeight(prevIdx) * 0.55;\n"
            "            if (centerY < prevMid) {\n"
            "                list.model.move(list.dragSlotIndex, prevIdx, 1);\n"
            "                list.dragSlotIndex = prevIdx;\n"
            "                list.currentIndex = prevIdx;\n"
            "            } else {\n"
            "                break;\n"
            "            }\n"
            "        }\n"
            "        while (list.dragSlotIndex < list.dragPinEnd) {\n"
            "            var nextIdx = list.dragSlotIndex + 1;\n"
            "            var nextMid = list.rowY(nextIdx) + list.rowHeight(nextIdx) * 0.45;\n"
            "            if (centerY > nextMid) {\n"
            "                list.model.move(list.dragSlotIndex, nextIdx, 1);\n"
            "                list.dragSlotIndex = nextIdx;\n"
            "                list.currentIndex = nextIdx;\n"
            "            } else {\n"
            "                break;\n"
            "            }\n"
            "        }\n"
            "    }\n\n"
            "    function finishPinDrag() {\n"
            "        if (!list.draggingPin)\n"
            "            return ;\n"
            "        var order = [];\n"
            "        for (var i = list.dragPinStart; i <= list.dragPinEnd; i++) {\n"
            "            var r = list.rowAt(i);\n"
            '            if (r && r.pinnedRow === true && r.appBase !== "")\n'
            "                order.push(r.appBase);\n"
            "        }\n"
            "        list.draggingPin = false;\n"
            "        list.settlingPin = true;\n"
            "        list.justFinishedDrag = true;\n"
            "        dragGhost.targetY = list.rowY(list.dragSlotIndex) - view.contentY;\n"
            "        if (order.length > 0)\n"
            "            list.pinsReordered(order);\n"
            "        pinSettleTimer.restart();\n"
            "    }\n\n"
        )
        text = replace_once(
            text,
            "    function ts(role) {\n",
            helpers + "    function ts(role) {\n",
            "LauncherList.pinHelpers",
        )

    if "list.draggingPin || list.settlingPin ? 0 : 1" not in text:
        text = replace_once(
            text,
            "        visible: list.hasSelection\n"
            "        z: 0\n",
            "        visible: list.hasSelection\n"
            "        opacity: (list.draggingPin || list.settlingPin) ? 0 : 1\n"
            "        z: 0\n",
            "LauncherList.hideSelectionOnDrag",
        )

    if "list.closeRowMenu();\n                var base = scrollAnim.running" not in text:
        text = replace_once(
            text,
            "            onWheel: (event) => {\n"
            "                event.accepted = true;\n"
            "                var base = scrollAnim.running",
            "            onWheel: (event) => {\n"
            "                event.accepted = true;\n"
            "                list.closeRowMenu();\n"
            "                var base = scrollAnim.running",
            "LauncherList.closeMenuOnWheel",
        )

    if "required property string appBase" not in text:
        text = replace_once(
            text,
            "            required property string appSlot\n"
            "            required property int index\n",
            "            required property string appSlot\n"
            "            required property string appBase\n"
            "            required property bool pinned\n"
            "            required property bool pinnedRow\n"
            "            required property int index\n",
            "LauncherList.delegatePinProps",
        )

    if "list.dragSlotIndex === rowItem.index" not in text:
        text = replace_once(
            text,
            "            opacity: rowItem.disabled ? Theme.disabledContent : 1\n",
            "            readonly property bool isDraggedSlot: (list.draggingPin || list.settlingPin) && list.dragSlotIndex === rowItem.index\n"
            "            opacity: rowItem.isDraggedSlot ? 0.35 : (rowItem.disabled ? Theme.disabledContent : 1)\n",
            "LauncherList.delegateDraggedSlotOpacity",
        )

    if "pinDragArea.pressed" not in text:
        text = replace_once(
            text,
            "                radius: rowTap.pressed ? Theme.shapeXl : (rowItem.hovering ? Theme.shapeLg : Theme.shapeSm)\n"
            "                color: Theme.text\n"
            "                opacity: rowItem.hovering ? (rowTap.pressed ? Theme.statePressed : Theme.stateHover) : 0\n",
            "                radius: (rowTap.pressed || pinDragArea.pressed) ? Theme.shapeXl : (rowItem.hovering ? Theme.shapeLg : Theme.shapeSm)\n"
            "                color: Theme.text\n"
            "                opacity: rowItem.hovering ? ((rowTap.pressed || pinDragArea.pressed) ? Theme.statePressed : Theme.stateHover) : 0\n",
            "LauncherList.stateShapePinPress",
        )

    if "id: dragPlaceholder" not in text:
        text = replace_once(
            text,
            "            // m3 expressive state shapes: the container rounds further as the\n",
            "            Rectangle {\n"
            "                id: dragPlaceholder\n\n"
            "                anchors.fill: parent\n"
            "                visible: rowItem.isDraggedSlot\n"
            "                radius: Theme.shapeXl\n"
            "                color: Theme.alpha(Theme.primary, 0.22)\n"
            "                border.width: 1.5\n"
            "                border.color: Theme.alpha(Theme.primary, 0.7)\n"
            "            }\n\n"
            "            // m3 expressive state shapes: the container rounds further as the\n",
            "LauncherList.dragPlaceholder",
        )

    if "id: rowPinBadge" not in text:
        text = replace_once(
            text,
            "                        width: Math.min(Math.ceil(titleMetrics.width) + Theme.dp(2), Math.max(0, parent.width - (dotMark.visible ? dotMark.width + parent.spacing : 0)))\n",
            "                        width: Math.min(Math.ceil(titleMetrics.width) + Theme.dp(2), Math.max(0, parent.width - (dotMark.visible ? dotMark.width + parent.spacing : 0) - (rowPinBadge.visible ? rowPinBadge.width + parent.spacing : 0)))\n",
            "LauncherList.titleWidthPinBadge",
        )
        text = replace_once(
            text,
            "                        visible: rowItem.running\n"
            "                        color: rowItem.mark\n"
            "                    }\n\n"
            "                }\n",
            "                        visible: rowItem.running\n"
            "                        color: rowItem.mark\n"
            "                    }\n\n"
            "                    Icon {\n"
            "                        id: rowPinBadge\n\n"
            "                        anchors.verticalCenter: titleText.verticalCenter\n"
            '                        name: "keep"\n'
            "                        size: Math.round(13 * list.cs)\n"
            "                        visible: rowItem.pinned && !rowItem.pinnedRow\n"
            "                        color: Theme.alpha(rowItem.mark, 0.58)\n"
            "                    }\n\n"
            "                }\n",
            "LauncherList.rowPinBadgeIcon",
        )

    if "(rowItem.pinnedRow ? Math.round(28 * list.cs) : 0)" not in text:
        text = replace_once(
            text,
            '                width: rowItem.kind === "clip" || rowItem.showsHide ? Math.round(38 * list.cs) : (rowItem.trailing !== "" ? Math.round(28 * list.cs) : (rowItem.showsHint ? hint.implicitWidth + Math.round(26 * list.cs) : 0))\n',
            '                width: rowItem.kind === "clip" || rowItem.showsHide ? Math.round(38 * list.cs) : (rowItem.trailing !== "" ? Math.round(28 * list.cs) : (rowItem.showsHint ? hint.implicitWidth + Math.round(26 * list.cs) : (rowItem.pinnedRow ? Math.round(28 * list.cs) : 0)))\n',
            "LauncherList.trailRoomPinned",
        )

    if "id: pinDragArea" not in text:
        pin_drag_block = (
            "            Icon {\n"
            "                id: dragGrip\n\n"
            "                anchors.right: rowItem.showsHide ? hideButton.left : parent.right\n"
            "                anchors.rightMargin: rowItem.showsHide ? Theme.dp(4) : list.edgeSpace\n"
            "                anchors.verticalCenter: parent.verticalCenter\n"
            '                name: "drag_indicator"\n'
            "                size: Math.round(18 * list.cs)\n"
            "                visible: rowItem.pinnedRow && !rowItem.showsHint\n"
            "                color: rowItem.hovering ? Theme.alpha(rowItem.content, 0.72) : Theme.alpha(rowItem.support, 0.45)\n"
            "            }\n\n"
            "            MouseArea {\n"
            "                id: pinDragArea\n\n"
            "                property bool holding: false\n"
            "                property bool movedPreHold: false\n"
            "                property real startY: 0\n\n"
            "                anchors.fill: parent\n"
            "                anchors.rightMargin: rowItem.showsHide ? Theme.dp(44) : 0\n"
            "                enabled: rowItem.pinnedRow && rowItem.selectable && !rowItem.disabled\n"
            "                acceptedButtons: Qt.LeftButton\n"
            "                pressAndHoldInterval: 230\n"
            "                cursorShape: holding ? Qt.ClosedHandCursor : (rowItem.hovering ? Qt.PointingHandCursor : Qt.ArrowCursor)\n"
            "                onPressed: (mouse) => {\n"
            "                    holding = false;\n"
            "                    movedPreHold = false;\n"
            "                    startY = mouse.y;\n"
            "                }\n"
            "                onPressAndHold: (mouse) => {\n"
            "                    if (movedPreHold)\n"
            "                        return ;\n"
            "                    var p = pinDragArea.mapToItem(list, mouse.x, mouse.y);\n"
            "                    holding = list.beginPinDrag(rowItem.index, rowItem, p.y, mouse.y);\n"
            "                }\n"
            "                onPositionChanged: (mouse) => {\n"
            "                    if (holding) {\n"
            "                        var p = pinDragArea.mapToItem(list, mouse.x, mouse.y);\n"
            "                        list.updatePinDrag(p.y);\n"
            "                    } else if (pressed && Math.abs(mouse.y - startY) > Theme.dp(10)) {\n"
            "                        movedPreHold = true;\n"
            "                    }\n"
            "                }\n"
            "                onReleased: {\n"
            "                    if (holding) {\n"
            "                        holding = false;\n"
            "                        list.finishPinDrag();\n"
            "                    } else if (!movedPreHold && !list.justFinishedDrag) {\n"
            "                        list.currentIndex = rowItem.index;\n"
            "                        list.activated(rowItem.index);\n"
            "                    }\n"
            "                }\n"
            "                onCanceled: {\n"
            "                    if (holding) {\n"
            "                        holding = false;\n"
            "                        list.finishPinDrag();\n"
            "                    }\n"
            "                }\n"
            "            }\n\n"
        )
        text = replace_once(
            text,
            "            Item {\n"
            "                id: hideButton\n",
            pin_drag_block + "            Item {\n"
            "                id: hideButton\n",
            "LauncherList.pinDragAreaAndGrip",
        )

    if "enabled: rowItem.selectable && !rowItem.disabled && !rowItem.pinnedRow" not in text:
        text = replace_once(
            text,
            "            TapHandler {\n"
            "                id: rowTap\n\n"
            "                enabled: rowItem.selectable && !rowItem.disabled\n",
            "            TapHandler {\n"
            "                id: rowTap\n\n"
            "                enabled: rowItem.selectable && !rowItem.disabled && !rowItem.pinnedRow\n",
            "LauncherList.rowTapSkipPinned",
        )

    if "id: rowRightTap" not in text:
        right_tap_block = (
            "            TapHandler {\n"
            "                id: rowRightTap\n\n"
            '                enabled: rowItem.kind === "app" && !rowItem.disabled\n'
            "                acceptedButtons: Qt.RightButton\n"
            "                onTapped: (eventPoint) => {\n"
            "                    var p = rowItem.mapToItem(list, eventPoint.position.x, eventPoint.position.y);\n"
            "                    list.openRowMenu(rowItem.index, p.x, p.y);\n"
            "                }\n"
            "            }\n\n"
        )
        text = replace_once(
            text,
            "            TapHandler {\n"
            "                id: rowTap\n",
            right_tap_block + "            TapHandler {\n"
            "                id: rowTap\n",
            "LauncherList.rowRightTap",
        )

    if "id: dragGhost" not in text:
        overlays = (
            "\n    Timer {\n"
            "        id: pinSettleTimer\n\n"
            "        interval: Theme.durQuick + 20\n"
            "        onTriggered: {\n"
            "            list.settlingPin = false;\n"
            "            list.dragSlotIndex = -1;\n"
            "            list.dragPinStart = -1;\n"
            "            list.dragPinEnd = -1;\n"
            "            list.justFinishedDrag = false;\n"
            "            view.interactive = true;\n"
            "        }\n"
            "    }\n\n"
            "    LauncherDragGhost {\n"
            "        id: dragGhost\n\n"
            "        active: list.draggingPin\n"
            "        settling: list.settlingPin\n"
            "        cs: list.cs\n"
            "        leadSlot: list.leadSlot\n"
            "        edgeSpace: list.edgeSpace\n"
            "        betweenSpace: list.betweenSpace\n"
            "    }\n\n"
            "    LauncherRowMenu {\n"
            "        id: rowMenu\n\n"
            "        onActionChosen: (action, idx) => {\n"
            '            if (action === "pin" || action === "unpin")\n'
            "                list.pinToggled(idx);\n"
            '            else if (action === "moveTop")\n'
            "                list.pinTopRequested(idx);\n"
            '            else if (action === "open") {\n'
            "                list.currentIndex = idx;\n"
            "                list.activated(idx);\n"
            '            } else if (action === "hide")\n'
            "                list.hideRequested(idx);\n"
            "        }\n"
            "    }\n"
            "}"
        )
        text = replace_once(
            text,
            "        Behavior on opacity {\n"
            "            NumberAnimation {\n"
            "                duration: Theme.durQuick\n"
            "            }\n\n"
            "        }\n\n"
            "    }\n\n"
            "}",
            "        Behavior on opacity {\n"
            "            NumberAnimation {\n"
            "                duration: Theme.durQuick\n"
            "            }\n\n"
            "        }\n\n"
            "    }\n" + overlays,
            "LauncherList.dragGhostAndMenu",
        )

    return text


def patch_dock(text: str) -> str:
    if 'if (dockWindow.mode === "clipboard")\n                Clip.refresh();' not in text:
        text = sub_fn(
            text,
            r"(        if \(dockWindow\.menuOpen\) \{\n)(            // opened on the picker)",
            lambda m: (
                m.group(1)
                + '            if (dockWindow.mode === "clipboard")\n'
                + "                Clip.refresh();\n\n"
                + m.group(2)
            ),
            "Dock.clipMenuOpenRefresh",
        )

    if 'focus_or_unminimize("' not in text:
        text = replace_once(
            text,
            'onTriggered: Hyprland.dispatch("hl.dsp.focus({ window = \\"address:" + windowFocus.address + "\\" })")',
            'onTriggered: Hyprland.dispatch("(focus_or_unminimize and focus_or_unminimize(\\"" + windowFocus.address + "\\") or hl.dsp.focus({ window = \\"address:" + windowFocus.address + "\\" }))")',
            "Dock.windowFocus",
        )

    if "focus_or_unminimize(w.address)" not in text:
        text = replace_once(
            text,
            'return "hyprctl eval \'local w=nil for i,win in pairs(hl.get_windows()) do if win.class==\\"" + cls + "\\" then w=win end end if w then hl.dispatch(hl.dsp.focus({window=w})) end\'";',
            'return "hyprctl eval \'local w=nil for i,win in pairs(hl.get_windows()) do if win.class==\\"" + cls + "\\" then w=win end end if w then hl.dispatch((focus_or_unminimize and focus_or_unminimize(w.address) or hl.dsp.focus({window=w}))) end\'";',
            "Dock.focusCommand",
        )

    if "function minimizeAllWindows()" not in text:
        dock_actions = '''    function handleContextAction(id) {
        var appId = contextMenu.appId;
        if (id === "pin")
            dockWindow.pinRunningApp(appId);
        else if (id === "unpin")
            dockWindow.unpinApp(appId);
        else if (id === "newWindow" && contextMenu.command !== "")
            Quickshell.execDetached(["sh", "-c", contextMenu.command]);
        else if (id === "close")
            dockWindow.closeAppWindows(appId, false);
        else if (id === "closeAll")
            dockWindow.closeAllWindows();
        else if (id === "minimize")
            dockWindow.minimizeAppWindows(appId);
        else if (id === "maximize")
            dockWindow.maximizeAppWindows(appId);
        else if (id === "minimizeAll")
            dockWindow.minimizeAllWindows();
        else if (id === "restoreAll")
            dockWindow.restoreAllWindows();
    }

    function closeAllWindows() {
        var ws = Hyprland.focusedWorkspace;
        if (!ws) return;
        var wsName = String(ws.name || "");
        for (var i = 0; i < dockWindow.clientsData.length; i++) {
            var c = dockWindow.clientsData[i];
            var cWsName = c.workspace ? String(c.workspace.name || "") : "";
            if (cWsName === wsName && c.address)
                Hyprland.dispatch("hl.dsp.window.close({window='address:" + c.address + "'})");
        }
    }

    function minimizeAppWindows(appId) {
        for (var i = 0; i < dockWindow.clientsData.length; i++) {
            var c = dockWindow.clientsData[i];
            if (c.class && c.class.toLowerCase() === appId.toLowerCase() && c.address) {
                Hyprland.dispatch("hl.dsp.window.move({window='address:" + c.address + "', workspace='special:minimized', follow=false})");
                break;
            }
        }
    }

    function maximizeAppWindows(appId) {
        for (var i = 0; i < dockWindow.clientsData.length; i++) {
            var c = dockWindow.clientsData[i];
            if (c.class && c.class.toLowerCase() === appId.toLowerCase() && c.address) {
                Hyprland.dispatch("hl.dsp.focus({window='address:" + c.address + "'})");
                Hyprland.dispatch("hl.dsp.window.fullscreen({mode='fullscreen'})");
                break;
            }
        }
    }

    function minimizeAllWindows() {
        var ws = Hyprland.focusedWorkspace;
        if (!ws) return;
        var wsName = String(ws.name || "");
        for (var i = 0; i < dockWindow.clientsData.length; i++) {
            var c = dockWindow.clientsData[i];
            var cWsName = c.workspace ? String(c.workspace.name || "") : "";
            if (cWsName === wsName && c.address)
                Hyprland.dispatch("hl.dsp.window.move({window='address:" + c.address + "', workspace='special:minimized', follow=false})");
        }
    }

    function restoreAllWindows() {
        var ws = Hyprland.focusedWorkspace;
        if (!ws) return;
        var targetWs = String(ws.id || ws.name || "1");
        for (var i = 0; i < dockWindow.clientsData.length; i++) {
            var c = dockWindow.clientsData[i];
            var cWsName = c.workspace ? String(c.workspace.name || "") : "";
            if (cWsName === "special:minimized" && c.address)
                Hyprland.dispatch("hl.dsp.window.move({window='address:" + c.address + "', workspace=" + targetWs + ", follow=false})");
        }
    }'''
        text = sub_fn(
            text,
            r'    function handleContextAction\(id\) \{\n'
            r'        var appId = contextMenu\.appId;\n'
            r'        if \(id === "pin"\)\n'
            r'            dockWindow\.pinRunningApp\(appId\);\n'
            r'        else if \(id === "unpin"\)\n'
            r'            dockWindow\.unpinApp\(appId\);\n'
            r'        else if \(id === "newWindow" && contextMenu\.command !== ""\)\n'
            r'            Quickshell\.execDetached\(\["sh", "-c", contextMenu\.command\]\);\n'
            r'        else if \(id === "close"\)\n'
            r'            dockWindow\.closeAppWindows\(appId, false\);\n'
            r'        else if \(id === "closeAll"\)\n'
            r'            dockWindow\.closeAppWindows\(appId, true\);\n'
            r'    \}',
            lambda _: dock_actions,
            "Dock.handleContextAction",
        )

    if "launcherLoader.item.atTop" not in text:
        new_conn = '''    Connections {
        function onEntriesChanged() {
            if (dockWindow.mode !== "clipboard")
                return ;

            var keepTop = launcherLoader.item && launcherLoader.item.atTop;
            dockWindow.rebuildResults();
            if (keepTop && launcherLoader.item)
                launcherLoader.item.resetSelection();

        }

        target: Clip
    }'''
        text = sub_fn(
            text,
            r'    Connections \{\n        function onEntriesChanged\(\) \{\n            if \(dockWindow\.mode === "clipboard"\)\n                dockWindow\.rebuildResults\(\);\n\n        \}\n\n        target: Clip\n    \}',
            lambda _: new_conn,
            "Dock.onEntriesChanged",
        )

    if '"appBase": opts.appBase || ""' not in text:
        text = replace_once(
            text,
            '            // the app\'s tile in lucid\'s icons, "" to keep its own\n'
            '            "appSlot": opts.appSlot || ""\n',
            '            // the app\'s tile in lucid\'s icons, "" to keep its own\n'
            '            "appSlot": opts.appSlot || "",\n'
            '            "appBase": opts.appBase || "",\n'
            '            "pinned": opts.pinned === true,\n'
            '            "pinnedRow": opts.pinnedRow === true\n',
            "Dock.makeRowPinRoles",
        )

    if "function loadLauncherPins(" not in text:
        pin_storage_helpers = (
            "    property var launcherPinList: []\n"
            "    property bool launcherPinsLoaded: false\n"
            "    property bool launcherPinsDirty: false\n\n"
            "    function loadLauncherPins(forceRebuild) {\n"
            "        var list = [];\n"
            "        try {\n"
            "            var raw = launcherPinsFile.text();\n"
            '            if (raw && raw.trim() !== "") {\n'
            "                var parsed = JSON.parse(raw);\n"
            "                var arr = parsed && parsed.pins ? parsed.pins : [];\n"
            "                var seen = {};\n"
            "                for (var i = 0; i < arr.length; i++) {\n"
            '                    var s = String(arr[i] || "").trim();\n'
            '                    if (s !== "" && !seen[s]) {\n'
            "                        seen[s] = true;\n"
            "                        list.push(s);\n"
            "                    }\n"
            "                }\n"
            "            }\n"
            "        } catch (e) {\n"
            "        }\n"
            "        dockWindow.launcherPinList = list;\n"
            "        dockWindow.launcherPinsLoaded = true;\n"
            "        if (forceRebuild === true)\n"
            "            dockWindow.rebuildResults();\n"
            "    }\n\n"
            "    function launcherPins() {\n"
            "        if (!dockWindow.launcherPinsLoaded)\n"
            "            dockWindow.loadLauncherPins(false);\n"
            "        return dockWindow.launcherPinList;\n"
            "    }\n\n"
            "    function setLauncherPins(next) {\n"
            "        var clean = [];\n"
            "        var seen = {};\n"
            "        if (next && next.length !== undefined) {\n"
            "            for (var i = 0; i < next.length; i++) {\n"
            '                var s = String(next[i] || "").trim();\n'
            '                if (s !== "" && !seen[s]) {\n'
            "                    seen[s] = true;\n"
            "                    clean.push(s);\n"
            "                }\n"
            "            }\n"
            "        }\n"
            "        dockWindow.launcherPinList = clean;\n"
            "        dockWindow.launcherPinsLoaded = true;\n"
            "        dockWindow.launcherPinsDirty = true;\n"
            "        dockWindow.saveLauncherPins();\n"
            "    }\n\n"
            "    function saveLauncherPins() {\n"
            "        Quickshell.execDetached([\n"
            '            "sh", "-c",\n'
            '            "mkdir -p \\"$HOME/.local/state/lucid\\" && printf \'%s\\\\n\' \\"$1\\" > \\"$HOME/.local/state/lucid/launcher-pins.json.tmp\\" && mv -f \\"$HOME/.local/state/lucid/launcher-pins.json.tmp\\" \\"$HOME/.local/state/lucid/launcher-pins.json\\"",\n'
            '            "sh",\n'
            '            JSON.stringify({ "pins": dockWindow.launcherPinList }, null, 2)\n'
            "        ]);\n"
            "    }\n\n"
        )
        old_helpers = (
            "    function launcherPins() {\n"
            "        var p = launcherPinsAdapter.pins;\n"
            "        return Array.isArray(p) ? p : [];\n"
            "    }\n\n"
            "    function saveLauncherPins() {\n"
            "        launcherPinsSaveTimer.restart();\n"
            "    }\n\n"
        )
        if old_helpers in text:
            text = replace_once(text, old_helpers, pin_storage_helpers, "Dock.migratePinStorageHelpers")
        else:
            text = replace_once(
                text,
                "    function rowForApp(app) {\n"
                '        return dockWindow.makeRow("app", "app-" + app.name, OwnApps.shown(app.base, app.name), Prefs.launcherAppDescriptions ? OwnApps.shown(app.base, app.desc) : "", {\n'
                '            "iconName": app.iconName,\n'
                '            "appSlot": dockWindow.slotOfApp(app),\n'
                '            "payload": app.command,\n'
                '            "running": dockWindow.runningAppNames[app.name] === true\n'
                "        });\n"
                "    }\n",
                pin_storage_helpers
                + "    function isLauncherPinned(base) {\n"
                '        if (!base || base === "")\n'
                "            return false;\n"
                "        return dockWindow.launcherPins().indexOf(base) !== -1;\n"
                "    }\n\n"
                "    function rowForApp(app, pinnedRow) {\n"
                "        var isPin = dockWindow.isLauncherPinned(app.base);\n"
                "        var asPinRow = pinnedRow === true;\n"
                '        return dockWindow.makeRow("app", (asPinRow ? "pin-" + app.base : "app-" + app.name), OwnApps.shown(app.base, app.name), Prefs.launcherAppDescriptions ? OwnApps.shown(app.base, app.desc) : "", {\n'
                '            "iconName": app.iconName,\n'
                '            "appSlot": dockWindow.slotOfApp(app),\n'
                '            "appBase": app.base,\n'
                '            "pinned": isPin,\n'
                '            "pinnedRow": asPinRow,\n'
                '            "payload": app.command,\n'
                '            "running": dockWindow.runningAppNames[app.name] === true\n'
                "        });\n"
                "    }\n",
                "Dock.rowForAppAndPinHelpers",
            )

    if 'dockWindow.headerRow("Закреплённые")' not in text:
        text = replace_once(
            text,
            "                var often = Prefs.launcherFrequentFirst ? scored.filter(function(x) {\n"
            "                    return x.uses > 0;\n"
            "                }).sort(function(a, b) {\n"
            "                    return b.uses - a.uses;\n"
            "                }).slice(0, 5) : [];\n"
            "                // one frequent app ahead of a full alphabet is not worth the break\n"
            "                if (often.length < 2)\n"
            "                    often = [];\n\n"
            "                if (often.length > 0) {\n"
            '                    rows.push(dockWindow.headerRow(I18n.tr("Frequent")));\n'
            "                    for (var f = 0; f < often.length; f++) rows.push(dockWindow.rowForApp(often[f].app));\n"
            '                    rows.push(dockWindow.headerRow(I18n.tr("All apps")));\n'
            "                }\n"
            "                for (var r = 0; r < rest.length; r++) rows.push(dockWindow.rowForApp(rest[r].app));\n",
            "                var byBase = {};\n"
            "                for (var sb = 0; sb < scored.length; sb++) byBase[scored[sb].app.base] = scored[sb].app;\n"
            "                var pinnedApps = [];\n"
            "                if (Prefs.launcherFrequentFirst) {\n"
            "                    var pins = dockWindow.launcherPins();\n"
            "                    for (var pi = 0; pi < pins.length; pi++) {\n"
            "                        if (byBase[pins[pi]])\n"
            "                            pinnedApps.push(byBase[pins[pi]]);\n"
            "                    }\n"
            "                }\n"
            "                if (pinnedApps.length > 0) {\n"
            '                    rows.push(dockWindow.headerRow("Закреплённые"));\n'
            "                    for (var pa = 0; pa < pinnedApps.length; pa++) rows.push(dockWindow.rowForApp(pinnedApps[pa], true));\n"
            '                    rows.push(dockWindow.headerRow(I18n.tr("All apps")));\n'
            "                }\n"
            "                for (var r = 0; r < rest.length; r++) rows.push(dockWindow.rowForApp(rest[r].app, false));\n",
            "Dock.pinnedSectionInRebuild",
        )

    if "function toggleLauncherPin(" not in text:
        text = replace_once(
            text,
            "    function hideResult(index) {\n"
            "        var row = resultsModel.get(index);\n"
            '        if (!row || row.kind !== "app")\n'
            "            return ;\n\n"
            "        var app = null;\n"
            "        for (var i = 0; i < dockWindow.scannedApps.length; i++) {\n"
            '            if ("app-" + dockWindow.scannedApps[i].name === row.key) {\n'
            "                app = dockWindow.scannedApps[i];\n"
            "                break;\n"
            "            }\n"
            "        }\n"
            "        if (app)\n"
            "            Prefs.setLauncherHidden(app.base, true);\n\n"
            "    }\n",
            "    function toggleLauncherPin(index) {\n"
            "        var row = resultsModel.get(index);\n"
            '        if (!row || row.kind !== "app" || !row.appBase || row.appBase === "")\n'
            "            return ;\n"
            "        var pins = dockWindow.launcherPins().slice();\n"
            "        var pos = pins.indexOf(row.appBase);\n"
            "        if (pos !== -1)\n"
            "            pins.splice(pos, 1);\n"
            "        else\n"
            "            pins.push(row.appBase);\n"
            "        dockWindow.setLauncherPins(pins);\n"
            "        dockWindow.rebuildResults();\n"
            "    }\n\n"
            "    function pinLauncherToTop(index) {\n"
            "        var row = resultsModel.get(index);\n"
            '        if (!row || row.kind !== "app" || !row.appBase || row.appBase === "")\n'
            "            return ;\n"
            "        var pins = dockWindow.launcherPins().filter(function(b) {\n"
            "            return b !== row.appBase;\n"
            "        });\n"
            "        pins.unshift(row.appBase);\n"
            "        dockWindow.setLauncherPins(pins);\n"
            "        dockWindow.rebuildResults();\n"
            "    }\n\n"
            "    function reorderLauncherPins(order) {\n"
            "        if (!Array.isArray(order))\n"
            "            return ;\n"
            "        dockWindow.setLauncherPins(order);\n"
            "    }\n\n"
            "    function hideResult(index) {\n"
            "        var row = resultsModel.get(index);\n"
            '        if (!row || row.kind !== "app")\n'
            "            return ;\n\n"
            "        var app = null;\n"
            "        for (var i = 0; i < dockWindow.scannedApps.length; i++) {\n"
            '            if ((row.appBase !== "" && dockWindow.scannedApps[i].base === row.appBase) || ("app-" + dockWindow.scannedApps[i].name === row.key)) {\n'
            "                app = dockWindow.scannedApps[i];\n"
            "                break;\n"
            "            }\n"
            "        }\n"
            "        if (app) {\n"
            "            if (dockWindow.isLauncherPinned(app.base)) {\n"
            "                dockWindow.setLauncherPins(dockWindow.launcherPins().filter(function(b) {\n"
            "                    return b !== app.base;\n"
            "                }));\n"
            "            }\n"
            "            Prefs.setLauncherHidden(app.base, true);\n"
            "        }\n\n"
            "    }\n",
            "Dock.pinMethodsAndHideFix",
        )
    elif "dockWindow.setLauncherPins(" not in text:
        text = replace_once(
            text,
            "        launcherPinsAdapter.pins = pins;\n"
            "        dockWindow.saveLauncherPins();\n"
            "        dockWindow.rebuildResults();\n"
            "    }\n\n"
            "    function pinLauncherToTop(index) {\n"
            "        var row = resultsModel.get(index);\n"
            '        if (!row || row.kind !== "app" || !row.appBase || row.appBase === "")\n'
            "            return ;\n"
            "        var pins = dockWindow.launcherPins().filter(function(b) {\n"
            "            return b !== row.appBase;\n"
            "        });\n"
            "        pins.unshift(row.appBase);\n"
            "        launcherPinsAdapter.pins = pins;\n"
            "        dockWindow.saveLauncherPins();\n"
            "        dockWindow.rebuildResults();\n"
            "    }\n\n"
            "    function reorderLauncherPins(order) {\n"
            "        if (!Array.isArray(order))\n"
            "            return ;\n"
            "        launcherPinsAdapter.pins = order.slice();\n"
            "        dockWindow.saveLauncherPins();\n",
            "        dockWindow.setLauncherPins(pins);\n"
            "        dockWindow.rebuildResults();\n"
            "    }\n\n"
            "    function pinLauncherToTop(index) {\n"
            "        var row = resultsModel.get(index);\n"
            '        if (!row || row.kind !== "app" || !row.appBase || row.appBase === "")\n'
            "            return ;\n"
            "        var pins = dockWindow.launcherPins().filter(function(b) {\n"
            "            return b !== row.appBase;\n"
            "        });\n"
            "        pins.unshift(row.appBase);\n"
            "        dockWindow.setLauncherPins(pins);\n"
            "        dockWindow.rebuildResults();\n"
            "    }\n\n"
            "    function reorderLauncherPins(order) {\n"
            "        if (!Array.isArray(order))\n"
            "            return ;\n"
            "        dockWindow.setLauncherPins(order);\n",
            "Dock.migrateSetLauncherPins",
        )
        text = replace_once(
            text,
            "                launcherPinsAdapter.pins = dockWindow.launcherPins().filter(function(b) {\n"
            "                    return b !== app.base;\n"
            "                });\n"
            "                dockWindow.saveLauncherPins();\n",
            "                dockWindow.setLauncherPins(dockWindow.launcherPins().filter(function(b) {\n"
            "                    return b !== app.base;\n"
            "                }));\n",
            "Dock.migrateHideSetLauncherPins",
        )

    if 'row.key.indexOf("pin-")' not in text:
        text = replace_once(
            text,
            "            // counted by the English name: the title may be a translation\n"
            "            dockWindow.recordLaunch(row.key.substring(4));\n",
            "            // counted by the English name: the title may be a translation\n"
            '            var launchApp = (row.key.indexOf("pin-") === 0 && row.appBase !== "") ? dockWindow.desktopIndex[row.appBase.toLowerCase()] : null;\n'
            '            dockWindow.recordLaunch(launchApp ? launchApp.name : (row.key.indexOf("pin-") === 0 ? row.title : row.key.substring(4)));\n',
            "Dock.activateResultPinLaunchKey",
        )

    if "dockWindow.loadLauncherPins(true);" not in text:
        new_pins_file = (
            "    FileView {\n"
            "        id: launcherPinsFile\n\n"
            '        path: Quickshell.env("HOME") + "/.local/state/lucid/launcher-pins.json"\n'
            "        blockLoading: true\n"
            "        printErrors: false\n"
            "        onLoaded: {\n"
            "            if (!dockWindow.launcherPinsDirty)\n"
            "                dockWindow.loadLauncherPins(true);\n"
            "        }\n"
            "    }\n\n"
        )
        old_pins_file = (
            "    FileView {\n"
            "        id: launcherPinsFile\n\n"
            '        path: Quickshell.env("HOME") + "/.local/state/lucid/launcher-pins.json"\n'
            "        blockLoading: true\n"
            "        printErrors: false\n\n"
            "        adapter: JsonAdapter {\n"
            "            id: launcherPinsAdapter\n\n"
            "            property var pins: []\n"
            "        }\n\n"
            "    }\n\n"
            "    Timer {\n"
            "        id: launcherPinsSaveTimer\n\n"
            "        interval: 150\n"
            "        onTriggered: {\n"
            '            Quickshell.execDetached(["mkdir", "-p", Quickshell.env("HOME") + "/.local/state/lucid"]);\n'
            "            launcherPinsFile.writeAdapter();\n"
            "        }\n"
            "    }\n\n"
        )
        if old_pins_file in text:
            text = replace_once(text, old_pins_file, new_pins_file, "Dock.migrateLauncherPinsFile")
        else:
            text = replace_once(
                text,
                "    FileView {\n"
                "        id: wallpaperStateFile\n",
                new_pins_file
                + "    FileView {\n"
                "        id: wallpaperStateFile\n",
                "Dock.launcherPinsFile",
            )

    if "onPinToggled:" not in text:
        text = replace_once(
            text,
            "                onHideRequested: (index) => dockWindow.hideResult(index)\n",
            "                onHideRequested: (index) => dockWindow.hideResult(index)\n"
            "                onPinToggled: (index) => dockWindow.toggleLauncherPin(index)\n"
            "                onPinTopRequested: (index) => dockWindow.pinLauncherToTop(index)\n"
            "                onPinsReordered: (order) => dockWindow.reorderLauncherPins(order)\n",
            "Dock.wireLauncherPinSignals",
        )

    if "/.local/bin/lucid-rs" not in text:
        text = replace_once(
            text,
            '        readonly property string script: Qt.resolvedUrl("./wallpaper-thumbs.sh").toString().replace("file://", "")\n',
            '        readonly property string script: Qt.resolvedUrl("./wallpaper-thumbs.sh").toString().replace("file://", "")\n'
            '        readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
            '        property bool rustFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n',
            "Dock.wallpaperRustProps",
        )
        text = replace_once(
            text,
            '            wallpaperScanner.command = [wallpaperScanner.script, Prefs.wallpaperDir].concat(Prefs.liveWallpapers ? ["live"] : []).concat(inUse !== "" ? ["--also", inUse] : []);\n',
            '            wallpaperScanner.command = (wallpaperScanner.rustFallback ? [wallpaperScanner.script, Prefs.wallpaperDir] : [wallpaperScanner.rustBin, "wallpaper-thumbs", Prefs.wallpaperDir]).concat(Prefs.liveWallpapers ? ["live"] : []).concat(inUse !== "" ? ["--also", inUse] : []);\n',
            "Dock.wallpaperRustCmd",
        )
        text = replace_once(
            text,
            '        onExited: {\n'
            '            if (!wallpaperScanner.again)\n'
            '                return ;\n'
            '\n'
            '            wallpaperScanner.again = false;\n'
            '            wallpaperScanner.scan(wallpaperScanner.applyFallbackIfEmpty);\n'
            '        }\n',
            '        onExited: (code) => {\n'
            '            if (!wallpaperScanner.rustFallback && code !== 0) {\n'
            '                wallpaperScanner.rustFallback = true;\n'
            '                wallpaperScanner.again = false;\n'
            '                wallpaperScanner.scan(wallpaperScanner.applyFallbackIfEmpty);\n'
            '                return ;\n'
            '            }\n'
            '            if (!wallpaperScanner.again)\n'
            '                return ;\n'
            '\n'
            '            wallpaperScanner.again = false;\n'
            '            wallpaperScanner.scan(wallpaperScanner.applyFallbackIfEmpty);\n'
            '        }\n',
            "Dock.wallpaperRustFallback",
        )

    if '"app-scan"' not in text:
        text = replace_once(
            text,
            "    property bool morphing: false\n",
            "    property bool morphing: false\n"
            '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
            '    property bool rustAppFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
            "    property bool rustAppOk: false\n"
            '    property bool rustWallFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
            "    property bool wallRewatching: false\n"
            "    property bool wallWantRestart: false\n",
            "Dock.rustAppWallProps",
        )
        text = replace_once(
            text,
            '    property string appliedWallpaper: ""\n',
            '    property string appliedWallpaper: ""\n'
            "    onAppliedWallpaperChanged: dockWindow.restartWallWatcher()\n",
            "Dock.onAppliedWallpaperChanged",
        )
        text = replace_once(
            text,
            '    readonly property bool pickerMode: dockWindow.mode === "wallpaper" || dockWindow.mode === "live"\n',
            '    readonly property bool pickerMode: dockWindow.mode === "wallpaper" || dockWindow.mode === "live"\n'
            "    onPickerModeChanged: dockWindow.restartWallWatcher()\n",
            "Dock.onPickerModeChanged",
        )
        text = replace_once(
            text,
            "        appScanner.running = true;\n"
            "        if (Prefs.loaded)\n"
            "            wallpaperScanner.scan(false);\n",
            "        appScanner.running = true;\n"
            "        if (Prefs.loaded) {\n"
            "            wallpaperScanner.scan(false);\n"
            "            dockWindow.restartWallWatcher();\n"
            "        }\n",
            "Dock.onCompletedWallWatch",
        )
        text = replace_once(
            text,
            "        function onWallpaperDirChanged() {\n"
            "            wallpaperScanner.scan(false);\n"
            "        }\n",
            "        function onWallpaperDirChanged() {\n"
            "            wallpaperScanner.scan(false);\n"
            "            dockWindow.restartWallWatcher();\n"
            "        }\n",
            "Dock.onWallpaperDirChanged",
        )
        text = replace_once(
            text,
            "        function onLoadedChanged() {\n"
            "            if (Prefs.loaded)\n"
            "                wallpaperScanner.scan(false);\n",
            "        function onLoadedChanged() {\n"
            "            if (Prefs.loaded) {\n"
            "                wallpaperScanner.scan(false);\n"
            "                dockWindow.restartWallWatcher();\n"
            "            }\n",
            "Dock.onLoadedWallWatch",
        )
        legacy_app_cmd = (
            '        command: ["sh", "-c", "for d in \\"$HOME/.local/share/applications\\" '
            '\\"$HOME/.local/share/flatpak/exports/share/applications\\" '
            "/var/lib/flatpak/exports/share/applications /usr/local/share/applications "
            "/usr/share/applications /var/lib/snapd/desktop/applications; do [ -d \\\"$d\\\" ] "
            "&& find \\\"$d\\\" -maxdepth 1 -name '*.desktop' -print0; done | awk -v RS='\\\\0' -F/ "
            "'!seen[$NF]++ { printf \\\"%s%c\\\", $0, 0 }' | xargs -0 -r awk -v "
            'de=\\"${XDG_CURRENT_DESKTOP:-Hyprland}\\" \'function clean(v) { gsub(/\\\\|/, \\" \\", v); '
            'gsub(/\\\\r/, \\"\\", v); return v } function inde(l,   i, j, n, m, a, b) { '
            'n = split(l, a, \\";\\"); m = split(de, b, \\":\\"); for (i = 1; i <= n; i++) { '
            'if (a[i] == \\"\\") continue; for (j = 1; j <= m; j++) if (a[i] == b[j]) return 1 } '
            "return 0 } function flush(   n, e, ids, na, k, id, ae, al) { n = clean(name); e = clean(ex); "
            'if (nodisp || hidden) return; if (type != \\"\\" && type != \\"Application\\") return; '
            'if (only != \\"\\" && !inde(only)) return; if (notin != \\"\\" && inde(notin)) return; '
            'if (n == \\"\\" || e == \\"\\") return; gsub(/ ?%[a-zA-Z]/, \\"\\", e); '
            'sub(/[ \\\\t]+$/, \\"\\", e); if (term == \\"true\\") e = \\"kitty -e \\" e; al = \\"\\"; '
            'na = split(actlist, ids, \\";\\"); for (k = 1; k <= na; k++) { id = ids[k]; '
            'if (id == \\"\\" || !(id in AN) || !(id in AE)) continue; ae = clean(AE[id]); '
            'gsub(/ ?%[a-zA-Z]/, \\"\\", ae); sub(/[ \\\\t]+$/, \\"\\", ae); if (ae == \\"\\") continue; '
            'if (term == \\"true\\") ae = \\"kitty -e \\" ae; al = al (al == \\"\\" ? \\"\\" : \\"\\\\036\\") '
            'clean(AN[id]) \\"\\\\037\\" ae } print n \\"|\\" clean(icon) \\"|\\" '
            'clean(kw \\" \\" gen \\" \\" com \\" \\" cats) \\"|\\" e \\"|\\" clean(wm) \\"|\\" base '
            '\\"|\\" al \\"|\\" clean(com != \\"\\" ? com : gen) \\"|\\" clean(cats) } BEGINFILE { '
            'name=\\"\\"; icon=\\"\\"; ex=\\"\\"; kw=\\"\\"; gen=\\"\\"; com=\\"\\"; cats=\\"\\"; '
            'wm=\\"\\"; type=\\"\\"; term=\\"\\"; only=\\"\\"; notin=\\"\\"; nodisp=0; hidden=0; insec=0; '
            'actlist=\\"\\"; act=\\"\\"; delete AN; delete AE; base=FILENAME; sub(/.*\\\\//, \\"\\", base); '
            'sub(/\\\\.desktop$/, \\"\\", base) } /^[ \\\\t]*\\\\[/ { insec = ($0 ~ /^\\\\[Desktop Entry\\\\]/) '
            '? 1 : 0; act = \\"\\"; if ($0 ~ /^\\\\[Desktop Action /) { act = $0; '
            'sub(/^\\\\[Desktop Action /, \\"\\", act); sub(/\\\\].*$/, \\"\\", act) } next } '
            'act != \\"\\" && /^Name=/ { if (!(act in AN)) AN[act] = substr($0, 6); next } '
            'act != \\"\\" && /^Exec=/ { if (!(act in AE)) AE[act] = substr($0, 6); next } '
            '!insec { next } /^Actions=/ { if (actlist == \\"\\") actlist = substr($0, 9) } '
            '/^Name=/ { if (name == \\"\\") name = substr($0, 6) } '
            '/^Icon=/ { if (icon == \\"\\") icon = substr($0, 6) } '
            '/^Exec=/ { if (ex == \\"\\") ex = substr($0, 6) } '
            '/^Keywords=/ { if (kw == \\"\\") { kw = substr($0, 10); gsub(/;/, \\" \\", kw) } } '
            '/^GenericName=/ { if (gen == \\"\\") gen = substr($0, 13) } '
            '/^Comment=/ { if (com == \\"\\") com = substr($0, 9) } '
            '/^Categories=/ { if (cats == \\"\\") { cats = substr($0, 12); gsub(/;/, \\" \\", cats) } } '
            '/^StartupWMClass=/ { if (wm == \\"\\") wm = substr($0, 16) } '
            '/^Type=/ { if (type == \\"\\") type = substr($0, 6) } '
            '/^Terminal=/ { if (term == \\"\\") term = substr($0, 10) } '
            '/^OnlyShowIn=/ { if (only == \\"\\") only = substr($0, 12) } '
            '/^NotShowIn=/ { if (notin == \\"\\") notin = substr($0, 11) } '
            '/^NoDisplay=true/ { nodisp = 1 } /^Hidden=true/ { hidden = 1 } ENDFILE { flush() }\'"]\n'
        )
        legacy_app_inner = legacy_app_cmd.split('["sh", "-c", ', 1)[1].rstrip("]\n")
        text = replace_once(
            text,
            "    Process {\n"
            "        id: appScanner\n\n"
            + legacy_app_cmd,
            "    Process {\n"
            "        id: appScanner\n\n"
            f"        readonly property string legacyScript: {legacy_app_inner}\n"
            '        command: dockWindow.rustAppFallback ? ["sh", "-c", appScanner.legacyScript] : [dockWindow.rustBin, "app-scan"]\n'
            "        onStarted: dockWindow.rustAppOk = false\n"
            "        onExited: (code) => {\n"
            "            if (!dockWindow.rustAppFallback && !dockWindow.rustAppOk && code !== 0 && !appScanner.running) {\n"
            "                dockWindow.rustAppFallback = true;\n"
            "                appScanner.running = true;\n"
            "            }\n"
            "        }\n",
            "Dock.appScannerCmd",
        )
        text = replace_once(
            text,
            "                dockWindow.scannedApps = arr;\n",
            "                dockWindow.rustAppOk = true;\n"
            "                dockWindow.scannedApps = arr;\n",
            "Dock.appScannerOk",
        )
        text = replace_once(
            text,
            "    Timer {\n"
            "        interval: 20000\n"
            "        running: true\n"
            "        repeat: true\n"
            "        onTriggered: appScanner.running = true\n"
            "    }\n",
            "    Timer {\n"
            "        interval: 20000\n"
            "        running: dockWindow.rustAppFallback\n"
            "        repeat: true\n"
            "        onTriggered: appScanner.running = true\n"
            "    }\n\n"
            "    Process {\n"
            "        id: appWatcher\n\n"
            "        running: !dockWindow.rustAppFallback\n"
            '        command: [dockWindow.rustBin, "app-watch"]\n'
            "        onExited: (code) => {\n"
            "            if (!dockWindow.rustAppFallback && code !== 0 && !appWatcher.running)\n"
            "                dockWindow.rustAppFallback = true;\n"
            "        }\n\n"
            "        stdout: SplitParser {\n"
            "            onRead: appScanner.running = true\n"
            "        }\n\n"
            "    }\n",
            "Dock.appWatcher",
        )
        text = replace_once(
            text,
            "    Process {\n"
            "        id: wallpaperWatch\n\n"
            "        stdout: StdioCollector {\n"
            "            onStreamFinished: {\n"
            "                var out = text.trim();\n"
            '                var missing = out.indexOf("MISSING") !== -1;\n'
            '                var first = "";\n'
            "                var m = out.match(/FIRST:(.*)/);\n"
            "                if (m)\n"
            "                    first = m[1].trim();\n\n"
            '                var onFallback = dockWindow.appliedWallpaper === "" || dockWindow.appliedWallpaper === dockWindow.fallbackWallpaper;\n'
            "                if (onFallback) {\n"
            '                    if (first !== "")\n'
            "                        dockWindow.applyWallpaper(first);\n\n"
            "                } else if (missing) {\n"
            '                    dockWindow.applyWallpaper(first !== "" ? first : dockWindow.fallbackWallpaper);\n'
            "                }\n"
            "            }\n"
            "        }\n\n"
            "    }\n\n"
            "    Timer {\n"
            "        interval: 30000\n"
            "        running: true\n"
            "        repeat: true\n",
            "    function applyWallWatchResult(missing, first) {\n"
            '        var onFallback = dockWindow.appliedWallpaper === "" || dockWindow.appliedWallpaper === dockWindow.fallbackWallpaper;\n'
            "        if (onFallback) {\n"
            '            if (first !== "")\n'
            "                dockWindow.applyWallpaper(first);\n\n"
            "        } else if (missing) {\n"
            '            dockWindow.applyWallpaper(first !== "" ? first : dockWindow.fallbackWallpaper);\n'
            "        }\n"
            "    }\n\n"
            "    function restartWallWatcher() {\n"
            '        if (dockWindow.rustWallFallback || dockWindow.pickerMode || Prefs.wallpaperDir === "") {\n'
            "            if (wallWatcher.running) {\n"
            "                dockWindow.wallWantRestart = false;\n"
            "                dockWindow.wallRewatching = true;\n"
            "                wallWatcher.running = false;\n"
            "            }\n"
            "            return ;\n"
            "        }\n"
            "        if (wallWatcher.running) {\n"
            "            dockWindow.wallWantRestart = true;\n"
            "            dockWindow.wallRewatching = true;\n"
            "            wallWatcher.running = false;\n"
            "            return ;\n"
            "        }\n"
            '        wallWatcher.command = [dockWindow.rustBin, "wall-watch", Prefs.wallpaperDir, dockWindow.appliedWallpaper];\n'
            "        wallWatcher.running = true;\n"
            "    }\n\n"
            "    Process {\n"
            "        id: wallpaperWatch\n\n"
            "        stdout: StdioCollector {\n"
            "            onStreamFinished: {\n"
            "                var out = text.trim();\n"
            '                var missing = out.indexOf("MISSING") !== -1;\n'
            '                var first = "";\n'
            "                var m = out.match(/FIRST:(.*)/);\n"
            "                if (m)\n"
            "                    first = m[1].trim();\n\n"
            "                dockWindow.applyWallWatchResult(missing, first);\n"
            "            }\n"
            "        }\n\n"
            "    }\n\n"
            "    Process {\n"
            "        id: wallWatcher\n\n"
            "        onExited: (code) => {\n"
            "            if (dockWindow.wallRewatching) {\n"
            "                dockWindow.wallRewatching = false;\n"
            "                if (dockWindow.wallWantRestart) {\n"
            "                    dockWindow.wallWantRestart = false;\n"
            "                    dockWindow.restartWallWatcher();\n"
            "                }\n"
            "                return ;\n"
            "            }\n"
            "            if (!dockWindow.rustWallFallback && code !== 0 && !wallWatcher.running)\n"
            "                dockWindow.rustWallFallback = true;\n"
            "        }\n\n"
            "        stdout: SplitParser {\n"
            "            onRead: (line) => {\n"
            "                try {\n"
            "                    var st = JSON.parse(line);\n"
            '                    dockWindow.applyWallWatchResult(!!st.missing, st.first || "");\n'
            "                } catch (e) {\n"
            "                }\n"
            "            }\n"
            "        }\n\n"
            "    }\n\n"
            "    Timer {\n"
            "        interval: 30000\n"
            "        running: dockWindow.rustWallFallback\n"
            "        repeat: true\n",
            "Dock.wallWatcher",
        )

    return text


def patch_shell(text: str) -> str:
    if not re.search(r"^\s*import Quickshell\.Io\s*$", text, re.MULTILINE):
        text = replace_once(
            text,
            "import Quickshell.Hyprland\n",
            "import Quickshell.Hyprland\nimport Quickshell.Io\n",
            "shell.importIo",
        )

    if "barAutoSyncTimer.restart();" not in text:
        text = sub_fn(
            text,
            r'(        if \(Prefs\.audioCombine !== ""\)\n            void Audio\.sink;\n\n)(    \})',
            lambda m: m.group(1) + "        barAutoSyncTimer.restart();\n" + m.group(2),
            "shell.onCompleted",
        )

    if 'target: "tray"' not in text:
        tray_ipc = '''    IpcHandler {
        target: "tray"

        function open(): void {
            const b = root.mainBar();
            if (b && b.sysTrayModule) {
                if (b.sysTrayModule.compactClicked)
                    b.sysTrayModule.compactClicked();
                b.sysTrayModule.expanded = true;
            }
        }

        function toggle(): void {
            const b = root.mainBar();
            if (b && b.sysTrayModule) {
                if (b.sysTrayModule.expanded) {
                    b.sysTrayModule.expanded = false;
                } else {
                    if (b.sysTrayModule.compactClicked)
                        b.sysTrayModule.compactClicked();
                    b.sysTrayModule.expanded = true;
                }
            }
        }

        function close(): void {
            const b = root.mainBar();
            if (b && b.sysTrayModule)
                b.sysTrayModule.expanded = false;
        }
    }

'''
        text = sub_fn(
            text,
            r'(    IpcHandler \{\n        target: "clock")',
            lambda m: tray_ipc + m.group(1),
            "shell.trayIpc",
        )

    if 'target: "bar"' not in text or "id: barProbeProc" not in text:
        bar_sync_block = '''    IpcHandler {
        target: "bar"

        function toggle(): void {
            Prefs.setSurface("barEnabled", !Prefs.barEnabled);
        }

        function open(): void {
            Prefs.setSurface("barEnabled", true);
        }

        function close(): void {
            Prefs.setSurface("barEnabled", false);
        }
    }

    property var lastHasWindowsOnScreen: null
    property string lastActiveScreenKey: ""
    property int lastWinCountOnScreen: -1

    function probeBarVisibility() {
        barProbeProc.running = false;
        barProbeProc.running = true;
    }

    Process {
        id: barProbeProc

        running: true
        command: ["sh", "-c", "printf '{\\"monitors\\":'; hyprctl -j monitors; printf ',\\"workspaces\\":'; hyprctl -j workspaces; printf '}'"]

        stdout: StdioCollector {
            onStreamFinished: {
                if (!Prefs.loaded || Edit.active || Prefs.barRelocating)
                    return;
                try {
                    const data = JSON.parse(this.text);
                    const mons = Array.isArray(data.monitors) ? data.monitors : [];
                    const wss = Array.isArray(data.workspaces) ? data.workspaces : [];
                    if (mons.length === 0)
                        return;

                    const mon = mons.find((m) => m.focused === true) || mons[0];
                    const activeName = mon && mon.activeWorkspace && mon.activeWorkspace.name ? String(mon.activeWorkspace.name) : "";
                    const specialName = mon && mon.specialWorkspace && mon.specialWorkspace.name ? String(mon.specialWorkspace.name) : "";
                    const screenKey = activeName + ":" + specialName;

                    let winCount = 0;
                    for (let i = 0; i < wss.length; i++) {
                        const w = wss[i];
                        if (!w)
                            continue;
                        const wName = String(w.name || "");
                        if ((activeName !== "" && wName === activeName) || (specialName !== "" && wName === specialName))
                            winCount += Number(w.windows) || 0;
                    }

                    const hasWins = winCount > 0;
                    const prevHasWins = root.lastHasWindowsOnScreen;
                    const prevScreenKey = root.lastActiveScreenKey;
                    const prevWinCount = root.lastWinCountOnScreen;

                    root.lastHasWindowsOnScreen = hasWins;
                    root.lastActiveScreenKey = screenKey;
                    root.lastWinCountOnScreen = winCount;

                    if (prevHasWins !== hasWins || prevScreenKey !== screenKey || (hasWins && winCount > prevWinCount)) {
                        Prefs.setSurface("barEnabled", !hasWins);
                    }
                } catch (e) {
                }
            }
        }
    }

    Connections {
        target: Prefs

        function onLoadedChanged() {
            if (Prefs.loaded)
                barAutoSyncTimer.restart();
        }
    }

    Timer {
        id: barAutoSyncTimer

        interval: 20
        onTriggered: root.probeBarVisibility()
    }

    Connections {
        target: Hyprland

        function onRawEvent(event) {
            switch (event.name) {
            case "openwindow":
            case "closewindow":
            case "movewindow":
            case "movewindowv2":
            case "workspace":
            case "workspacev2":
            case "focusedmon":
            case "focusedmonv2":
            case "activespecial":
            case "activespecialv2":
                barAutoSyncTimer.restart();
                break;
            }
        }
    }

'''
        text = sub_fn(
            text,
            r'(    IpcHandler \{\n        target: "controlcentre"[\s\S]*?\n    \}\n\n)((?:    //[^\n]*\n)*    Variants \{\n        id: bars)',
            lambda m: m.group(1) + bar_sync_block + m.group(2),
            "shell.barIpcAndAutoSync",
        )

    if "readonly property var sysTrayModule: sysTrayMod" not in text:
        text = replace_once(
            text,
            "            readonly property var systemModule: systemMod\n",
            "            readonly property var systemModule: systemMod\n            readonly property var sysTrayModule: sysTrayMod\n",
            "shell.sysTrayModule",
        )

    if "id: shotTextPicker" not in text:
        text = sub_fn(
            text,
            r"(    ShotOverlay \{\n        id: shotOverlay\n[\s\S]*?        pins: shotPins\n)(?!\s*textPicker:)",
            lambda m: m.group(1) + "        textPicker: shotTextPicker\n",
            "shell.shotOverlayTextPicker",
        )
        text = sub_fn(
            text,
            r"(    ShotCards \{\n        id: shotCards\n[\s\S]*?        overlay: shotOverlay\n)(?!\s*textPicker:)",
            lambda m: m.group(1) + "        textPicker: shotTextPicker\n",
            "shell.shotCardsTextPicker",
        )
        picker_block = (
            "\n    ShotTextPicker {\n"
            "        id: shotTextPicker\n\n"
            "        engine: shotEngine\n"
            "        onNotify: (icon, text, warn) => {\n"
            "            return toastMod.popup(icon, text, warn);\n"
            "        }\n"
            "    }\n"
        )
        text = sub_fn(
            text,
            r"(    ShotCards \{\n        id: shotCards\n[\s\S]*?\n    \}\n)",
            lambda m: m.group(1) + picker_block,
            "shell.shotTextPickerInstance",
        )

    if "id: editLayerLoader" not in text:
        old_edit = "    EditLayer {\n    }\n"
        new_edit = '''    Timer {
        id: editUnloadTimer

        interval: 800
        repeat: false
    }

    Connections {
        function onActiveChanged() {
            if (!Edit.active)
                editUnloadTimer.restart();
            else
                editUnloadTimer.stop();
        }

        target: Edit
    }

    LazyLoader {
        id: editLayerLoader

        active: Edit.active || editUnloadTimer.running

        component: Component {
            EditLayer {
            }
        }
    }
'''
        text = replace_once(text, old_edit, new_edit, "shell.lazyEditLayer")

    if "id: updateSheetUnloadTimer" not in text:
        old_update = "    UpdateSheet {\n        id: updateSheetMod\n    }\n"
        new_update = '''    Timer {
        id: updateSheetUnloadTimer

        interval: 500
        repeat: false
    }

    Connections {
        function onSheetOpenChanged() {
            if (!Updates.sheetOpen)
                updateSheetUnloadTimer.restart();
            else
                updateSheetUnloadTimer.stop();
        }

        target: Updates
    }

    LazyLoader {
        id: updateSheetMod

        active: (Updates.sheetOpen && Updates.flow !== "") || updateSheetUnloadTimer.running

        component: Component {
            UpdateSheet {
            }
        }
    }
'''
        text = replace_once(text, old_update, new_update, "shell.lazyUpdateSheet")

    if "id: polkitUnloadTimer" not in text:
        old_auth = "    Auth {\n        id: polkitMod\n    }\n"
        new_auth = '''    Timer {
        id: polkitUnloadTimer

        interval: 500
        repeat: false
    }

    Connections {
        function onOpenChanged() {
            if (!Polkit.open)
                polkitUnloadTimer.restart();
            else
                polkitUnloadTimer.stop();
        }

        target: Polkit
    }

    LazyLoader {
        id: polkitMod

        active: Polkit.open || polkitUnloadTimer.running

        component: Component {
            Auth {
            }
        }
    }
'''
        text = replace_once(text, old_auth, new_auth, "shell.lazyAuth")

        old_inst = '''    Instantiator {
        model: [toastMod, keyboardMod, polkitMod, keybindSheetMod, whatsNewMod]

        Binding {
            required property var modelData

            target: modelData
            property: "screen"
            value: Monitors.shellPlacement
            when: Monitors.shellPlacement !== null
        }

    }'''
        new_inst = '''    Instantiator {
        model: [toastMod, keyboardMod, keybindSheetMod, whatsNewMod]

        Binding {
            required property var modelData

            target: modelData
            property: "screen"
            value: Monitors.shellPlacement
            when: Monitors.shellPlacement !== null
        }

    }

    Binding {
        target: polkitMod.item
        property: "screen"
        value: Monitors.shellPlacement
        when: polkitMod.item !== null && Monitors.shellPlacement !== null
    }'''
        text = replace_once(text, old_inst, new_inst, "shell.polkitScreenBinding")

    if "bar.panelKeyboardOpen" not in text:
        old_kf = (
            "            // the launcher's search takes the keyboard here while the bar holds it\n"
            "            WlrLayershell.keyboardFocus: dock.launcherHost === launcherPanel ? WlrKeyboardFocus.OnDemand : WlrKeyboardFocus.None"
        )
        new_kf = (
            "            // bar panels (Wi-Fi password, Bluetooth rename, clock search, notification reply)\n"
            "            // and the hosted launcher all need OnDemand keyboard focus while open\n"
            "            readonly property bool panelKeyboardOpen: bar.modules.some((m) => {\n"
            "                return m.expanded === true && m.hoverOpen !== true;\n"
            "            })\n"
            "            WlrLayershell.keyboardFocus: (dock.launcherHost === launcherPanel || bar.panelKeyboardOpen || Notifs.replying) ? WlrKeyboardFocus.OnDemand : WlrKeyboardFocus.None"
        )
        text = replace_once(text, old_kf, new_kf, "shell.panelKeyboardFocus")

    return text


def patch_shot_overlay(text: str) -> str:
    if "id: stageLoader" not in text:
        if "property var fsGuard: null" not in text:
            text = replace_once(
                text,
                "    property var previous: null\n",
                "    property var previous: null\n"
                "    property var fsGuard: null\n",
                "ShotOverlay.fsGuard",
            )

        if "fsUnlockDelay.stop();" not in text:
            text = replace_once(
                text,
                "        overlay.previous = ToplevelManager.activeToplevel;\n",
                "        fsUnlockDelay.stop();\n"
                "        overlay.fsGuard = null;\n"
                "        overlay.previous = ToplevelManager.activeToplevel;\n",
                "ShotOverlay.prepareResetFsGuard",
            )

        if "lucid_shot_lock_fullscreen" not in text:
            text = replace_once(
                text,
                "        stage.reset(overlay.wantMode, overlay.wantTarget);\n"
                "        overlay.open = true;\n",
                "        stage.reset(overlay.wantMode, overlay.wantTarget);\n"
                "        fsUnlockDelay.stop();\n"
                "        Quickshell.execDetached([\"hyprctl\", \"eval\", \"if lucid_shot_lock_fullscreen then lucid_shot_lock_fullscreen() end\"]);\n"
                "        overlay.open = true;\n",
                "ShotOverlay.lockFullscreen",
            )

        if '"fullscreenMode":' not in text:
            text = replace_once(
                text,
                '                "fullscreen": c.fullscreen > 0 || c.fullscreen === true,\n',
                '                "fullscreen": c.fullscreen > 0 || c.fullscreen === true,\n'
                '                "fullscreenMode": typeof c.fullscreen === "number" ? c.fullscreen : (c.fullscreen ? 2 : 0),\n'
                '                "fullscreenClient": typeof c.fullscreenClient === "number" ? c.fullscreenClient : 0,\n',
                "ShotOverlay.fullscreenModes",
            )

        if "const fsWin = list.find" not in text:
            text = replace_once(
                text,
                "        stage.windows = list;\n"
                "    }\n",
                "        if (!overlay.open) {\n"
                "            const fsWin = list.find((w) => w.fullscreen && w.address !== \"\");\n"
                "            overlay.fsGuard = fsWin ? {\n"
                '                "address": fsWin.address,\n'
                '                "internal": fsWin.fullscreenMode || 2,\n'
                '                "client": fsWin.fullscreenClient || fsWin.fullscreenMode || 2\n'
                "            } : null;\n"
                "        }\n"
                "        stage.windows = list;\n"
                "    }\n",
                "ShotOverlay.captureFsGuard",
            )

        if "fsUnlockDelay.restart();" not in text:
            text = replace_once(
                text,
                "        if (!overlay.visible) {\n"
                "            overlay.unmappedAt = Date.now();\n"
                "            stage.park();\n"
                "        }\n",
                "        if (!overlay.visible) {\n"
                "            overlay.unmappedAt = Date.now();\n"
                "            stage.park();\n"
                "            fsUnlockDelay.restart();\n"
                "        }\n",
                "ShotOverlay.unlockOnHide",
            )

        if "overlay.fsGuard = null;\n            overlay.close();" not in text:
            text = replace_once(
                text,
                "        onSettingsRequested: {\n"
                "            overlay.close();\n",
                "        onSettingsRequested: {\n"
                "            overlay.fsGuard = null;\n"
                "            overlay.close();\n",
                "ShotOverlay.clearFsGuardOnSettings",
            )

        if "id: fsUnlockDelay" not in text:
            text = replace_once(
                text,
                "    Timer {\n"
                "        id: handBack\n",
                "    Timer {\n"
                "        id: fsUnlockDelay\n"
                "\n"
                "        interval: 180\n"
                "        onTriggered: {\n"
                "            if (overlay.open || overlay.visible)\n"
                "                return ;\n"
                "            const g = overlay.fsGuard;\n"
                "            overlay.fsGuard = null;\n"
                "            const cmd = (g && g.address)\n"
                "                ? (\"if lucid_shot_unlock_fullscreen then lucid_shot_unlock_fullscreen('\" + g.address + \"', \" + (g.internal || 2) + \", \" + (g.client || 2) + \") end\")\n"
                "                : \"if lucid_shot_unlock_fullscreen then lucid_shot_unlock_fullscreen() end\";\n"
                '            Quickshell.execDetached(["hyprctl", "eval", cmd]);\n'
                "        }\n"
                "    }\n"
                "\n"
                "    Timer {\n"
                "        id: handBack\n",
                "ShotOverlay.fsUnlockDelay",
            )

        if "property var textPicker:" not in text:
            text = replace_once(
                text,
                "    property var pins: null\n",
                "    property var pins: null\n"
                "    property var textPicker: null\n",
                "ShotOverlay.textPickerProp",
            )

        if "textPicker: overlay.textPicker" not in text:
            text = replace_once(
                text,
                "        pins: overlay.pins\n",
                "        pins: overlay.pins\n"
                "        textPicker: overlay.textPicker\n",
                "ShotOverlay.stageTextPicker",
            )

        text = replace_once(
            text,
            "    readonly property Item stageItem: stage\n",
            "    readonly property var stage: stageLoader.item\n"
            "    readonly property Item stageItem: stageLoader.item\n\n"
            "    function ensureStage() {\n"
            "        stageUnloadTimer.stop();\n"
            "        if (!stageLoader.active)\n"
            "            stageLoader.active = true;\n"
            "        return stageLoader.item;\n"
            "    }\n",
            "ShotOverlay.stageLoaderProps",
        )
        text = replace_once(
            text,
            '        if (freeze.running || (overlay.open && !overlay.closing && stage.phase !== "idle"))\n',
            '        if (freeze.running || (overlay.open && !overlay.closing && stage && stage.phase !== "idle"))\n',
            "ShotOverlay.beginGuard",
        )
        text = replace_once(
            text,
            "            if (!overlay.screen || overlay.screen.name !== Monitors.focusedScreen.name || overlay.screen.height !== Monitors.focusedScreen.height)\n"
            "                stage.sized = false;\n",
            "            if (!overlay.screen || overlay.screen.name !== Monitors.focusedScreen.name || overlay.screen.height !== Monitors.focusedScreen.height) {\n"
            "                if (stage)\n"
            "                    stage.sized = false;\n"
            "            }\n",
            "ShotOverlay.prepareSizedGuard",
        )
        text = replace_once(
            text,
            '        if (overlay.wantEdit !== "") {\n'
            '            probe.command = ["sh", "-c", "mkdir -p \\"$1\\"; magick identify -format \'%w %h\' \\"$2\\" 2>/dev/null || identify -format \'%w %h\' \\"$2\\"", "sh", overlay.runDir, overlay.wantEdit];\n'
            "            probe.running = true;\n"
            "            return ;\n"
            "        }\n"
            "        overlay.freezes++;\n"
            '        overlay.freezePath = overlay.runDir + "/freeze-" + Date.now() + ".png";\n'
            "        freeze.command = overlay.freezeCommand();\n"
            "        freeze.running = true;\n",
            '        if (overlay.wantEdit !== "") {\n'
            "            overlay.ensureStage();\n"
            '            probe.command = ["sh", "-c", "mkdir -p \\"$1\\"; if [ \\"${LUCID_USE_PYTHON:-0}\\" != \\"1\\" ] && [ -x \\"$HOME/.local/bin/lucid-rs\\" ]; then \\"$HOME/.local/bin/lucid-rs\\" shot-dims \\"$2\\" 2>/dev/null && exit 0; fi; magick identify -format \'%w %h\' \\"$2\\" 2>/dev/null || identify -format \'%w %h\' \\"$2\\"", "sh", overlay.runDir, overlay.wantEdit];\n'
            "            probe.running = true;\n"
            "            return ;\n"
            "        }\n"
            "        overlay.ensureStage();\n"
            "        overlay.freezes++;\n"
            '        overlay.freezePath = overlay.runDir + "/freeze-" + Date.now() + ".png";\n'
            "        freeze.command = overlay.freezeCommand();\n"
            "        freeze.running = true;\n",
            "ShotOverlay.prepareEnsureAndDims",
        )
        text = replace_once(
            text,
            "        overlay.contentItem.opacity = 1;\n"
            "        overlay.applyOptions();\n",
            "        overlay.contentItem.opacity = 1;\n"
            "        if (!overlay.ensureStage())\n"
            "            return ;\n"
            "        overlay.applyOptions();\n",
            "ShotOverlay.showEnsureStage",
        )
        text = replace_once(
            text,
            "        overlay.open = false;\n"
            "        stage.leave();\n",
            "        overlay.open = false;\n"
            "        if (stage)\n"
            "            stage.leave();\n",
            "ShotOverlay.closeLeaveGuard",
        )
        text = replace_once(
            text,
            "    function applyOptions() {\n"
            "        const o = opts;\n",
            "    function applyOptions() {\n"
            "        if (!overlay.ensureStage())\n"
            "            return ;\n"
            "        const o = opts;\n",
            "ShotOverlay.applyOptionsGuard",
        )
        text = replace_once(
            text,
            "    function saveOptions() {\n"
            "        if (stage.editing)\n",
            "    function saveOptions() {\n"
            "        if (!stage || stage.editing)\n",
            "ShotOverlay.saveOptionsGuard",
        )
        text = replace_once(
            text,
            "        if (LockStyle.editorShown && LockStyle.editorScreen === overlay.outputName()) {\n"
            "            stage.windows = LockStyle.shotTargets.map((t) => {\n",
            "        if (LockStyle.editorShown && LockStyle.editorScreen === overlay.outputName()) {\n"
            "            if (!stage)\n"
            "                return ;\n"
            "            stage.windows = LockStyle.shotTargets.map((t) => {\n",
            "ShotOverlay.adoptLockTargetsGuard",
        )
        text = replace_once(
            text,
            "        } catch (e) {\n"
            "            stage.windows = [];\n"
            "            return ;\n"
            "        }\n"
            "        const name = overlay.outputName();\n"
            "        const mon = (data.monitors || []).find((m) => {\n"
            "            return m.name === name;\n"
            "        });\n"
            "        if (!mon) {\n"
            "            stage.windows = [];\n"
            "            return ;\n"
            "        }\n",
            "        } catch (e) {\n"
            "            if (stage)\n"
            "                stage.windows = [];\n"
            "            return ;\n"
            "        }\n"
            "        const name = overlay.outputName();\n"
            "        const mon = (data.monitors || []).find((m) => {\n"
            "            return m.name === name;\n"
            "        });\n"
            "        if (!mon) {\n"
            "            if (stage)\n"
            "                stage.windows = [];\n"
            "            return ;\n"
            "        }\n",
            "ShotOverlay.adoptErrorGuards",
        )
        text = replace_once(
            text,
            "        stage.windows = list;\n    }\n",
            "        if (stage)\n            stage.windows = list;\n    }\n",
            "ShotOverlay.adoptListGuard",
        )
        text = replace_once(
            text,
            "    WlrLayershell.keyboardFocus: overlay.open && !stage.passThrough ? WlrKeyboardFocus.OnDemand : WlrKeyboardFocus.None\n"
            "    mask: overlay.closing ? emptyRegion : (stage.passThrough ? countdownRegion : null)\n"
            "    onVisibleChanged: {\n"
            "        if (!overlay.visible) {\n"
            "            overlay.unmappedAt = Date.now();\n"
            "            stage.park();\n"
            "            fsUnlockDelay.restart();\n"
            "        }\n"
            "    }\n",
            "    WlrLayershell.keyboardFocus: overlay.open && !(stage && stage.passThrough) ? WlrKeyboardFocus.OnDemand : WlrKeyboardFocus.None\n"
            "    mask: overlay.closing ? emptyRegion : ((stage && stage.passThrough) ? countdownRegion : null)\n"
            "    onVisibleChanged: {\n"
            "        if (!overlay.visible) {\n"
            "            overlay.unmappedAt = Date.now();\n"
            "            if (stage)\n"
            "                stage.park();\n"
            "            fsUnlockDelay.restart();\n"
            "            stageUnloadTimer.restart();\n"
            "        }\n"
            "    }\n",
            "ShotOverlay.windowPropsAndVisible",
        )
        text = replace_once(
            text,
            "        item: stage.countdownItem\n",
            "        item: stage ? stage.countdownItem : null\n",
            "ShotOverlay.countdownRegionGuard",
        )
        old_stage_block = (
            "    ShotStage {\n"
            "        id: stage\n\n"
            "        anchors.fill: parent\n"
            "        engine: overlay.engine\n"
            "        cards: overlay.cards\n"
            "        pins: overlay.pins\n"
            "        textPicker: overlay.textPicker\n"
            "        onCloseRequested: overlay.close()\n"
            "        onFinished: overlay.finish()\n"
            "        onNotify: (icon, text, warn) => {\n"
            "            return overlay.notify(icon, text, warn);\n"
            "        }\n"
            "        onSwatch: (hex, text) => {\n"
            "            return overlay.swatch(hex, text);\n"
            "        }\n"
            "        onSettingsRequested: {\n"
            "            overlay.fsGuard = null;\n"
            "            overlay.close();\n"
            '            Quickshell.execDetached(["sh", "-c", "sleep 0.25; qs ipc call settings show capture"]);\n'
            "        }\n"
            "    }\n"
        )
        new_stage_block = (
            "    Timer {\n"
            "        id: stageUnloadTimer\n\n"
            "        interval: 1500\n"
            "        onTriggered: {\n"
            "            if (!overlay.open && !overlay.closing && !overlay.visible && !freeze.running && !probe.running)\n"
            "                stageLoader.active = false;\n"
            "        }\n"
            "    }\n\n"
            "    Loader {\n"
            "        id: stageLoader\n\n"
            "        anchors.fill: parent\n"
            "        active: false\n"
            "        asynchronous: false\n"
            "        sourceComponent: Component {\n"
            "            ShotStage {\n"
            "                engine: overlay.engine\n"
            "                cards: overlay.cards\n"
            "                pins: overlay.pins\n"
            "                textPicker: overlay.textPicker\n"
            "                onCloseRequested: overlay.close()\n"
            "                onFinished: overlay.finish()\n"
            "                onNotify: (icon, text, warn) => {\n"
            "                    return overlay.notify(icon, text, warn);\n"
            "                }\n"
            "                onSwatch: (hex, text) => {\n"
            "                    return overlay.swatch(hex, text);\n"
            "                }\n"
            "                onSettingsRequested: {\n"
            "                    overlay.fsGuard = null;\n"
            "                    overlay.close();\n"
            '                    Quickshell.execDetached(["sh", "-c", "sleep 0.25; qs ipc call settings show capture"]);\n'
            "                }\n"
            "            }\n"
            "        }\n"
            "    }\n"
        )
        text = replace_once(text, old_stage_block, new_stage_block, "ShotOverlay.stageLoader")
        text = replace_once(
            text,
            "            if (stage.passThrough)\n                handBack.restart();\n",
            "            if (stage && stage.passThrough)\n                handBack.restart();\n",
            "ShotOverlay.connPassThroughGuard",
        )
        text = replace_once(
            text,
            "            if (overlay.previous && stage.passThrough)\n",
            "            if (overlay.previous && stage && stage.passThrough)\n",
            "ShotOverlay.handBackGuard",
        )
        text = replace_once(
            text,
            "            if (stage.width > 0 && stage.height > 0) {\n",
            "            if (stage && stage.width > 0 && stage.height > 0) {\n",
            "ShotOverlay.wholeGuard",
        )
        text = replace_once(
            text,
            "            stage.editing = false;\n",
            "            if (!overlay.ensureStage())\n                return ;\n            stage.editing = false;\n",
            "ShotOverlay.freezeEnsure",
        )
        text = replace_once(
            text,
            "                stage.editing = true;\n",
            "                if (!overlay.ensureStage())\n                    return ;\n                stage.editing = true;\n",
            "ShotOverlay.probeEnsure",
        )
        text = replace_once(
            text,
            '        function text(): void {\n            if (overlay.open)\n                stage.setMode("text");\n',
            '        function text(): void {\n            if (overlay.open && stage)\n                stage.setMode("text");\n',
            "ShotOverlay.ipcTextGuard",
        )
        text = replace_once(
            text,
            '        function color(): void {\n            if (overlay.open)\n                stage.setMode("colour");\n',
            '        function color(): void {\n            if (overlay.open && stage)\n                stage.setMode("colour");\n',
            "ShotOverlay.ipcColorGuard",
        )
        text = replace_once(
            text,
            '            if (overlay.open)\n                stage.setMode("record");\n',
            '            if (overlay.open && stage)\n                stage.setMode("record");\n',
            "ShotOverlay.ipcRecordGuard",
        )
        text = replace_once(
            text,
            '                "phase": stage.phase,\n'
            '                "mode": stage.mode,\n'
            '                "target": stage.target,\n'
            '                "selection": [stage.selX, stage.selY, stage.selW, stage.selH],\n'
            '                "windows": stage.windows.length,\n'
            '                "frame": [stage.baseSize.width, stage.baseSize.height],\n',
            '                "phase": stage ? stage.phase : "idle",\n'
            '                "mode": stage ? stage.mode : "shot",\n'
            '                "target": stage ? stage.target : "region",\n'
            '                "selection": stage ? [stage.selX, stage.selY, stage.selW, stage.selH] : [0, 0, 0, 0],\n'
            '                "windows": stage ? stage.windows.length : 0,\n'
            '                "frame": stage ? [stage.baseSize.width, stage.baseSize.height] : [0, 0],\n',
            "ShotOverlay.ipcStatusGuard",
        )

    return text


def patch_shot_stage(text: str) -> str:
    if "property var textPicker:" not in text:
        text = replace_once(
            text,
            "    property var pins: null\n",
            "    property var pins: null\n"
            "    property var textPicker: null\n",
            "ShotStage.textPickerProp",
        )

    if "stageText.startSelection();" not in text:
        old_picker_block = (
            "        if (stage.textPicker) {\n"
            "            const px = Math.max(0, Math.round((stage.selX - stage.baseRect.x) * stage.ratio));\n"
            "            const py = Math.max(0, Math.round((stage.selY - stage.baseRect.y) * stage.ratio));\n"
            "            const pw = Math.max(1, Math.round(stage.selW * stage.ratio));\n"
            "            const ph = Math.max(1, Math.round(stage.selH * stage.ratio));\n"
            "            stage.textPicker.openFromFrame(stage.basePath, {\n"
            '                "x": px,\n'
            '                "y": py,\n'
            '                "w": pw,\n'
            '                "h": ph\n'
            "            }, stage.screenName);\n"
            "            stage.finished();\n"
            "            return ;\n"
            "        }\n\n"
        )
        if old_picker_block in text:
            text = replace_once(
                text,
                old_picker_block,
                "        stageText.startSelection();\n"
                "        return ;\n\n",
                "ShotStage.migrateReadSelection",
            )
        else:
            text = replace_once(
                text,
                "    function readSelection() {\n"
                "        if (!stage.hasSel || !stage.engine)\n"
                "            return ;\n",
                "    function readSelection() {\n"
                "        if (!stage.hasSel || !stage.engine)\n"
                "            return ;\n\n"
                "        stageText.startSelection();\n"
                "        return ;\n",
                "ShotStage.readSelectionInPlace",
            )

    new_hint = (
        '        case "textpick":\n'
        '            return "Выделяйте любой текст как в браузере · 2× слово · 3× строка · Ctrl+C — копировать";\n'
    )
    old_hint = (
        '        case "textpick":\n'
        '            return "Выделите слова прямо в области · Ctrl+C — копировать · 2× клик — строка · ПКМ — назад";\n'
    )
    if old_hint in text:
        text = replace_once(text, old_hint, new_hint, "ShotStage.migrateHintTextpick")
    elif 'case "textpick":' not in text:
        text = replace_once(
            text,
            '        case "read":\n'
            '            return I18n.tr("Reading the text…");\n',
            '        case "read":\n'
            '            return I18n.tr("Reading the text…");\n' + new_hint,
            "ShotStage.hintTextpick",
        )

    if "stage.timer = 0;\n        stage.readId = \"\";\n        stageText.reset();" not in text:
        text = replace_once(
            text,
            "        stage.timer = 0;\n"
            '        stage.readId = "";\n',
            "        stage.timer = 0;\n"
            '        stage.readId = "";\n'
            "        stageText.reset();\n",
            "ShotStage.resetStageText",
        )

    if "stage.moving = false;\n        stage.readId = \"\";\n        stageText.reset();" not in text:
        text = replace_once(
            text,
            "        stage.moving = false;\n"
            '        stage.readId = "";\n',
            "        stage.moving = false;\n"
            '        stage.readId = "";\n'
            "        stageText.reset();\n",
            "ShotStage.parkStageText",
        )

    if "stageText.handleKey(e);" not in text:
        text = replace_once(
            text,
            '        if (stage.passThrough || stage.phase === "read")\n'
            "            return ;\n",
            '        if (stage.passThrough || stage.phase === "read")\n'
            "            return ;\n\n"
            '        if (stage.phase === "textpick") {\n'
            "            stageText.handleKey(e);\n"
            "            return ;\n"
            "        }\n",
            "ShotStage.keyTextpick",
        )

    if 'stage.phase !== "fly" && stage.phase !== "textpick"' not in text:
        text = replace_once(
            text,
            '        enabled: !stage.passThrough && stage.phase !== "fly"\n',
            '        enabled: !stage.passThrough && stage.phase !== "fly" && stage.phase !== "textpick"\n',
            "ShotStage.inputTextpick",
        )

    if 'stage.phase === "read" || stage.phase === "textpick" || stage.phase === "timer"' not in text:
        text = replace_once(
            text,
            '        visible: stage.hasSel && (stage.phase === "drag" || stage.phase === "adjust" || stage.phase === "mark" || stage.phase === "read" || stage.phase === "timer")\n',
            '        visible: stage.hasSel && (stage.phase === "drag" || stage.phase === "adjust" || stage.phase === "mark" || stage.phase === "read" || stage.phase === "textpick" || stage.phase === "timer")\n',
            "ShotStage.frameTextpick",
        )

    if "stageText.selectedCount === 0" not in text:
        text = replace_once(
            text,
            '        readonly property bool want: stage.hint !== "" && (stage.hintFresh || stage.phase === "read") && stage.phase !== "fly"\n',
            '        readonly property bool want: stage.hint !== "" && (stage.hintFresh || stage.phase === "read" || (stage.phase === "textpick" && stageText.selectedCount === 0)) && stage.phase !== "fly"\n',
            "ShotStage.hintChipWantTextpick",
        )

    if '(stage.phase === "read" || stage.phase === "textpick") ? "document_scanner"' not in text:
        text = replace_once(
            text,
            '        icon: stage.phase === "read" ? "document_scanner" : "info"\n',
            '        icon: (stage.phase === "read" || stage.phase === "textpick") ? "document_scanner" : "info"\n',
            "ShotStage.hintChipIconTextpick",
        )

    if '!stage.passThrough && stage.phase !== "textpick"' not in text:
        text = replace_once(
            text,
            "        visible: opacity > 0.01 && !stage.passThrough\n",
            '        visible: opacity > 0.01 && !stage.passThrough && stage.phase !== "textpick"\n',
            "ShotStage.toolbarVisibleTextpick",
        )

    if "id: stageText" not in text:
        text = replace_once(
            text,
            "    RectangularShadow {\n"
            "        anchors.fill: cut\n",
            "    ShotStageText {\n"
            "        id: stageText\n\n"
            "        anchors.fill: parent\n"
            "        stage: stage\n"
            "        z: 9\n"
            "    }\n\n"
            "    RectangularShadow {\n"
            "        anchors.fill: cut\n",
            "ShotStage.stageTextInstance",
        )

    return text


def patch_shot_cards(text: str) -> str:
    if "property var textPicker:" not in text:
        text = replace_once(
            text,
            "    property var overlay: null\n",
            "    property var overlay: null\n"
            "    property var textPicker: null\n",
            "ShotCards.textPickerProp",
        )

    if "stack.textPicker.openFromFile" not in text:
        text = replace_once(
            text,
            "    function readText(e) {\n",
            "    function readText(e) {\n"
            "        if (stack.textPicker && e && e.file) {\n"
            '            stack.textPicker.openFromFile(e.file, e.screen || "");\n'
            "            stack.dismiss(e.id);\n"
            "            return ;\n"
            "        }\n",
            "ShotCards.readTextPicker",
        )

    return text


def patch_bt_agent(text: str) -> str:
    if "/.local/bin/lucid-rs" in text:
        return text

    text = replace_once(
        text,
        '    property int restarts: 0\n',
        '    property int restarts: 0\n'
        '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
        '    property bool rustFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
        '    property bool rustEverReady: false\n',
        "BtAgent.rustProps",
    )
    text = replace_once(
        text,
        '        command: ["python3", Qt.resolvedUrl("lucidprefs/bt-agent.py").toString().replace("file://", "")]\n',
        '        command: root.rustFallback ? ["python3", Qt.resolvedUrl("lucidprefs/bt-agent.py").toString().replace("file://", "")] : [root.rustBin, "bt-agent"]\n',
        "BtAgent.command",
    )
    text = replace_once(
        text,
        '            if (!root.active) {\n'
        '                root.status = "off";\n'
        '                return ;\n'
        '            }\n'
        '            root.status = "error";\n',
        '            if (!root.active) {\n'
        '                root.status = "off";\n'
        '                return ;\n'
        '            }\n'
        '            if (!root.rustFallback && !root.rustEverReady) {\n'
        '                root.rustFallback = true;\n'
        '                root.detail = "";\n'
        '                restart.restart();\n'
        '                return ;\n'
        '            }\n'
        '            root.status = "error";\n',
        "BtAgent.fallback",
    )
    text = replace_once(
        text,
        '                if (root.status === "ready")\n'
        '                    root.restarts = 0;\n',
        '                if (root.status === "ready") {\n'
        '                    root.restarts = 0;\n'
        '                    root.rustEverReady = true;\n'
        '                }\n',
        "BtAgent.readyTrack",
    )
    return text


def patch_bt_receive(text: str) -> str:
    if "/.local/bin/lucid-rs" in text:
        return text

    text = replace_once(
        text,
        '    property int restarts: 0\n',
        '    property int restarts: 0\n'
        '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
        '    property bool rustFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
        '    property bool rustEverReady: false\n',
        "BtReceive.rustProps",
    )
    text = replace_once(
        text,
        '        command: ["python3", Qt.resolvedUrl("lucidprefs/bt-receive.py").toString().replace("file://", "")]\n',
        '        command: root.rustFallback ? ["python3", Qt.resolvedUrl("lucidprefs/bt-receive.py").toString().replace("file://", "")] : [root.rustBin, "bt-receive"]\n',
        "BtReceive.command",
    )
    text = replace_once(
        text,
        '            if (!root.active) {\n'
        '                root.status = "off";\n'
        '                return ;\n'
        '            }\n'
        '            root.status = "error";\n',
        '            if (!root.active) {\n'
        '                root.status = "off";\n'
        '                return ;\n'
        '            }\n'
        '            if (!root.rustFallback && !root.rustEverReady) {\n'
        '                root.rustFallback = true;\n'
        '                root.detail = "";\n'
        '                restart.restart();\n'
        '                return ;\n'
        '            }\n'
        '            root.status = "error";\n',
        "BtReceive.fallback",
    )
    text = replace_once(
        text,
        '                    if (root.status === "ready")\n'
        '                        root.restarts = 0;\n',
        '                    if (root.status === "ready") {\n'
        '                        root.restarts = 0;\n'
        '                        root.rustEverReady = true;\n'
        '                    }\n',
        "BtReceive.readyTrack",
    )
    return text


def patch_net(text: str) -> str:
    if "/.local/bin/lucid-rs" not in text:
        text = replace_once(
            text,
            '    readonly property string helper: Qt.resolvedUrl("lucidprefs/netinfo.py").toString().replace("file://", "")\n',
            '    readonly property string helper: Qt.resolvedUrl("lucidprefs/netinfo.py").toString().replace("file://", "")\n'
            '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
            '    property bool rustFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
            '    property bool rustNetOk: false\n',
            "Net.rustProps",
        )
        text = replace_once(
            text,
            '        detailProc.command = ["python3", root.helper, "--conn", uuid];\n',
            '        detailProc.command = root.rustFallback ? ["python3", root.helper, "--conn", uuid] : [root.rustBin, "netinfo", "--conn", uuid];\n',
            "Net.detailCmd",
        )
        text = replace_once(
            text,
            '        shareProc.command = ["python3", root.helper, "--secret", ssid];\n',
            '        shareProc.command = root.rustFallback ? ["python3", root.helper, "--secret", ssid] : [root.rustBin, "netinfo", "--secret", ssid];\n',
            "Net.shareCmd",
        )
        text = replace_once(
            text,
            '        command: ["python3", root.helper]\n',
            '        command: root.rustFallback ? ["python3", root.helper] : [root.rustBin, "netinfo"]\n'
            '        onExited: (code) => {\n'
            '            if (!root.rustFallback && !root.rustNetOk && code !== 0 && !infoProc.running) {\n'
            '                root.rustFallback = true;\n'
            '                root.refresh();\n'
            '            }\n'
            '        }\n',
            "Net.infoCmd",
        )
        text = replace_once(
            text,
            '                    root.connectivity = d.connectivity || "";\n',
            '                    root.rustNetOk = true;\n'
            '                    root.connectivity = d.connectivity || "";\n',
            "Net.infoOkTrack",
        )
        text = replace_once(
            text,
            '    Process {\n        id: detailProc\n',
            '    Process {\n        id: detailProc\n'
            '        onExited: (code) => {\n'
            '            if (!root.rustFallback && !root.rustNetOk && code !== 0 && !detailProc.running && root.detailUuid !== "") {\n'
            '                root.rustFallback = true;\n'
            '                root.loadDetail(root.detailUuid);\n'
            '            }\n'
            '        }\n',
            "Net.detailFallback",
        )
        text = replace_once(
            text,
            '    Process {\n        id: shareProc\n',
            '    Process {\n        id: shareProc\n'
            '        onExited: (code) => {\n'
            '            if (!root.rustFallback && !root.rustNetOk && code !== 0 && !shareProc.running && root.sharedSsid !== "") {\n'
            '                root.rustFallback = true;\n'
            '                root.loadShare(root.sharedSsid);\n'
            '            }\n'
            '        }\n',
            "Net.shareFallback",
        )
    if '"net-watch"' not in text:
        text = replace_once(
            text,
            '    Process {\n'
            '        id: monitor\n'
            '\n'
            '        running: true\n'
            '        command: ["nmcli", "monitor"]\n',
            '    Process {\n'
            '        id: monitor\n'
            '\n'
            '        property bool rustWatchFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
            '\n'
            '        running: true\n'
            '        command: monitor.rustWatchFallback ? ["nmcli", "monitor"] : [root.rustBin, "net-watch"]\n'
            '        onExited: (code) => {\n'
            '            if (!monitor.rustWatchFallback && code !== 0 && !monitor.running) {\n'
            '                monitor.rustWatchFallback = true;\n'
            '                monitor.running = true;\n'
            '            }\n'
            '        }\n',
            "Net.monitorWatch",
        )
    text = replace_once(
        text,
        "    Timer {\n"
        "        interval: 20000\n"
        "        repeat: true\n"
        "        running: true\n"
        "        triggeredOnStart: true\n"
        "        onTriggered: root.refresh()\n"
        "    }\n",
        "    Timer {\n"
        "        interval: 120000\n"
        "        repeat: true\n"
        "        running: true\n"
        "        triggeredOnStart: true\n"
        "        onTriggered: root.refresh()\n"
        "    }\n",
        "Net.fallbackPollTimer",
    )
    return text


def patch_pinned_windows(text: str) -> str:
    if "/.local/bin/lucid-rs" in text:
        return text

    text = replace_once(
        text,
        '    readonly property string helper: Qt.resolvedUrl("pinned-windows.py").toString().replace("file://", "")\n',
        '    readonly property string helper: Qt.resolvedUrl("pinned-windows.py").toString().replace("file://", "")\n'
        '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
        '    property bool rustFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n',
        "PinnedWindows.rustProps",
    )
    text = replace_once(
        text,
        '        command: ["python3", root.helper]\n',
        '        command: root.rustFallback ? ["python3", root.helper] : [root.rustBin, "pinned-windows"]\n'
        '        onExited: (code) => {\n'
        '            if (!root.rustFallback && code !== 0 && root.active && root.anyPinned) {\n'
        '                root.rustFallback = true;\n'
        '                watcher.running = true;\n'
        '            }\n'
        '        }\n',
        "PinnedWindows.command",
    )
    return text


def patch_osd_kbd_watch(text: str) -> str:
    if "/.local/bin/lucid-rs" not in text:
        text = replace_once(
            text,
            '    readonly property string kbdWatcher: Qt.resolvedUrl("kbd-backlight-watch.py").toString().replace("file://", "")\n',
            '    readonly property string kbdWatcher: Qt.resolvedUrl("kbd-backlight-watch.py").toString().replace("file://", "")\n'
            '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
            '    property bool rustFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n',
            "Osd.rustProps",
        )
        text = replace_once(
            text,
            '        kbdWatchProc.command = ["python3", osdWindow.kbdWatcher, "/sys/class/leds/" + osdWindow.kbdDevice];\n',
            '        kbdWatchProc.command = osdWindow.rustFallback ? ["python3", osdWindow.kbdWatcher, "/sys/class/leds/" + osdWindow.kbdDevice] : [osdWindow.rustBin, "kbd-backlight-watch", "/sys/class/leds/" + osdWindow.kbdDevice];\n',
            "Osd.kbdWatchCmd",
        )
        text = replace_once(
            text,
            '    Process {\n        id: kbdWatchProc\n',
            '    Process {\n        id: kbdWatchProc\n'
            '        onExited: (code) => {\n'
            '            if (!osdWindow.rustFallback && code !== 0 && osdWindow.kbdDevice !== "") {\n'
            '                osdWindow.rustFallback = true;\n'
            '                kbdWatchProc.command = ["python3", osdWindow.kbdWatcher, "/sys/class/leds/" + osdWindow.kbdDevice];\n'
            '                kbdWatchProc.running = true;\n'
            '            }\n'
            '        }\n',
            "Osd.kbdWatchFallback",
        )

    if "osdWindow.cardShown || card.opacity > 0.01" not in text:
        text = replace_once(
            text,
            "    visible: Monitors.surfacesUp\n",
            "    visible: Monitors.surfacesUp && (osdWindow.cardShown || card.opacity > 0.01)\n",
            "Osd.idleUnmap",
        )
    return text


def patch_toast_events_camera(text: str) -> str:
    if "watch-camera" not in text:
        text = replace_once(
            text,
            '    property bool armed: false\n',
            '    property bool armed: false\n'
            '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
            '    property bool rustFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
            '    property bool camRewatching: false\n',
            "ToastEvents.rustProps",
        )
        text = replace_once(
            text,
            '    function camRewatch() {\n'
            '        camWatch.running = false;\n'
            '        camWatch.running = true;\n'
            '        camSettle.restart();\n'
            '    }\n',
            '    function camRewatch() {\n'
            '        root.camRewatching = true;\n'
            '        camWatch.running = false;\n'
            '        camWatch.running = true;\n'
            '        camSettle.restart();\n'
            '    }\n',
            "ToastEvents.camRewatchFlag",
        )
        text = replace_once(
            text,
            '        command: ["sh", "-c", "exec inotifywait -mq -e open,close --format %e /dev/video*"]\n',
            '        command: root.rustFallback ? ["sh", "-c", "exec inotifywait -mq -e open,close --format %e /dev/video*"] : [root.rustBin, "watch-camera"]\n'
            '        onStarted: root.camRewatching = false\n'
            '        onExited: (code) => {\n'
            '            if (root.camRewatching) {\n'
            '                root.camRewatching = false;\n'
            '                return ;\n'
            '            }\n'
            '            if (!root.rustFallback && code !== 0 && !camWatch.running) {\n'
            '                root.rustFallback = true;\n'
            '                camWatch.running = true;\n'
            '            }\n'
            '        }\n',
            "ToastEvents.camWatchCmd",
        )

    if "usb-watch" not in text:
        text = replace_once(
            text,
            '    property bool camRewatching: false\n',
            '    property bool camRewatching: false\n'
            '    property bool usbRustFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n',
            "ToastEvents.usbRustProp",
        )
        text = replace_once(
            text,
            '    Process {\n'
            '        command: ["stdbuf", "-oL", "udevadm", "monitor", "--udev", "--subsystem-match=usb/usb_device"]\n'
            '        running: true\n',
            '    Process {\n'
            '        id: usbWatch\n\n'
            '        command: root.usbRustFallback ? ["stdbuf", "-oL", "udevadm", "monitor", "--udev", "--subsystem-match=usb/usb_device"] : [root.rustBin, "usb-watch"]\n'
            '        running: true\n'
            '        onExited: (code) => {\n'
            '            if (!root.usbRustFallback && code !== 0 && !usbWatch.running) {\n'
            '                root.usbRustFallback = true;\n'
            '                usbWatch.running = true;\n'
            '            }\n'
            '        }\n',
            "ToastEvents.usbWatchCmd",
        )

    return text


def patch_storage(text: str) -> str:
    if "/.local/bin/lucid-rs" in text:
        return text

    text = replace_once(
        text,
        '    readonly property string helper: Qt.resolvedUrl("lucidprefs/storagetool.py").toString().replace("file://", "")\n',
        '    readonly property string helper: Qt.resolvedUrl("lucidprefs/storagetool.py").toString().replace("file://", "")\n'
        '    readonly property string rustBin: root.home + "/.local/bin/lucid-rs"\n'
        '    property bool rustFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
        '    property bool rustVolOk: false\n',
        "Storage.rustProps",
    )
    text = replace_once(
        text,
        '        scanProc.command = ["nice", "-n", "10", "python3", root.helper, "scan", mount, root.cachePath(mount)];\n',
        '        scanProc.command = root.rustFallback ? ["nice", "-n", "10", "python3", root.helper, "scan", mount, root.cachePath(mount)] : ["nice", "-n", "10", root.rustBin, "storage", "scan", mount, root.cachePath(mount)];\n',
        "Storage.scanCmd",
    )
    text = replace_once(
        text,
        '        detailProc.command = ["nice", "-n", "10", "python3", root.helper, "scan", path, root.cacheDir + "/detail.json", String(Math.max(1, Math.round(node.s)))];\n',
        '        detailProc.retryNode = node;\n'
        '        detailProc.retryPath = path;\n'
        '        detailProc.command = root.rustFallback ? ["nice", "-n", "10", "python3", root.helper, "scan", path, root.cacheDir + "/detail.json", String(Math.max(1, Math.round(node.s)))] : ["nice", "-n", "10", root.rustBin, "storage", "scan", path, root.cacheDir + "/detail.json", String(Math.max(1, Math.round(node.s)))];\n',
        "Storage.detailCmd",
    )
    text = replace_once(
        text,
        '        command: ["python3", root.helper, "volumes"]\n',
        '        command: root.rustFallback ? ["python3", root.helper, "volumes"] : [root.rustBin, "storage", "volumes"]\n'
        '        onExited: (code) => {\n'
        '            if (!root.rustFallback && !root.rustVolOk && code !== 0 && !volProc.running) {\n'
        '                root.rustFallback = true;\n'
        '                volProc.running = true;\n'
        '            }\n'
        '        }\n',
        "Storage.volCmd",
    )
    text = replace_once(
        text,
        '                    root.volumesReady = true;\n',
        '                    root.rustVolOk = true;\n'
        '                    root.volumesReady = true;\n',
        "Storage.volOkTrack",
    )
    text = replace_once(
        text,
        '            if (root._scanDone)\n'
        '                root.reload(m);\n'
        '            else if (!root._scanCancelled)\n'
        '                root.scanError = I18n.tr("The scan stopped before it finished.");\n',
        '            if (root._scanDone) {\n'
        '                root.reload(m);\n'
        '            } else if (!root._scanCancelled) {\n'
        '                if (!root.rustFallback && code !== 0 && m !== "") {\n'
        '                    root.rustFallback = true;\n'
        '                    root.scan(m);\n'
        '                    return ;\n'
        '                }\n'
        '                root.scanError = I18n.tr("The scan stopped before it finished.");\n'
        '            }\n',
        "Storage.scanFallback",
    )
    text = replace_once(
        text,
        '    Process {\n'
        '        id: detailProc\n'
        '\n'
        '        property bool done: false\n'
        '\n'
        '        onStarted: detailProc.done = false\n'
        '        onExited: {\n'
        '            if (detailProc.done) {\n'
        '                detailRead.running = true;\n'
        '            } else {\n'
        '                root.detailPath = "";\n'
        '                root._detailNode = null;\n'
        '            }\n'
        '        }\n',
        '    Process {\n'
        '        id: detailProc\n'
        '\n'
        '        property bool done: false\n'
        '        property var retryNode: null\n'
        '        property string retryPath: ""\n'
        '\n'
        '        onStarted: detailProc.done = false\n'
        '        onExited: (code) => {\n'
        '            if (detailProc.done) {\n'
        '                detailRead.running = true;\n'
        '            } else if (!root.rustFallback && code !== 0 && detailProc.retryPath !== "") {\n'
        '                root.rustFallback = true;\n'
        '                var rn = detailProc.retryNode;\n'
        '                var rp = detailProc.retryPath;\n'
        '                root.detailPath = "";\n'
        '                root._detailNode = null;\n'
        '                root.detail(rn, rp);\n'
        '            } else {\n'
        '                root.detailPath = "";\n'
        '                root._detailNode = null;\n'
        '            }\n'
        '        }\n',
        "Storage.detailFallback",
    )
    return text


def patch_theme_page(text: str) -> str:
    if "/.local/bin/lucid-rs" not in text:
        text = replace_once(
            text,
            '        readonly property string script: Qt.resolvedUrl("../luciddocks/wallpaper-thumbs.sh").toString().replace("file://", "")\n',
            '        readonly property string script: Qt.resolvedUrl("../luciddocks/wallpaper-thumbs.sh").toString().replace("file://", "")\n'
            '        readonly property string rustBin: page.home + "/.local/bin/lucid-rs"\n'
            '        property bool rustFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n',
            "ThemePage.wallpaperRustProps",
        )
        text = replace_once(
            text,
            '            wallpaperScan.command = [wallpaperScan.script, page.wallpaperDir].concat(Prefs.liveWallpapers ? ["live"] : []);\n',
            '            wallpaperScan.command = (wallpaperScan.rustFallback ? [wallpaperScan.script, page.wallpaperDir] : [wallpaperScan.rustBin, "wallpaper-thumbs", page.wallpaperDir]).concat(Prefs.liveWallpapers ? ["live"] : []);\n',
            "ThemePage.wallpaperRustCmd",
        )
        text = replace_once(
            text,
            '        onExited: (code) => {\n'
            '            if (!wallpaperScan.rustFallback && code !== 0) {\n'
            '                wallpaperScan.rustFallback = true;\n'
            '                wallpaperScan.again = false;\n'
            '                wallpaperScan.restart();\n'
            '                return;\n'
            '            }\n'
            '            if (!wallpaperScan.again)\n'
            '                return;\n'
            '\n'
            '            wallpaperScan.again = false;\n'
            '            wallpaperScan.restart();\n'
            '        }\n',
            '        onExited: (code) => {\n'
            '            if (!wallpaperScan.rustFallback && code !== 0) {\n'
            '                wallpaperScan.rustFallback = true;\n'
            '                wallpaperScan.again = false;\n'
            '                wallpaperScan.restart();\n'
            '                return;\n'
            '            }\n'
            '            if (!wallpaperScan.again)\n'
            '                return;\n'
            '\n'
            '            wallpaperScan.again = false;\n'
            '            wallpaperScan.restart();\n'
            '        }\n',
            "ThemePage.wallpaperRustFallback",
        )

    if '"pickfile"' not in text:
        text = replace_once(
            text,
            '    readonly property string home: Quickshell.env("HOME")\n',
            '    readonly property string home: Quickshell.env("HOME")\n'
            '    readonly property string pickRustBin: page.home + "/.local/bin/lucid-rs"\n'
            '    property bool rustPickFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n',
            "ThemePage.pickRustProps",
        )
        text = replace_once(
            text,
            '                            wallpaperPicker.command = ["python3", Qt.resolvedUrl("pickfile.py").toString().replace("file://", ""), "--multiple", "--title", "Add wallpaper", "--filter", "Images=image/jpeg,image/png,image/webp"];\n',
            '                            wallpaperPicker.command = page.rustPickFallback ? ["python3", Qt.resolvedUrl("pickfile.py").toString().replace("file://", ""), "--multiple", "--title", "Add wallpaper", "--filter", "Images=image/jpeg,image/png,image/webp"] : [page.pickRustBin, "pickfile", "--multiple", "--title", "Add wallpaper", "--filter", "Images=image/jpeg,image/png,image/webp"];\n',
            "ThemePage.pickImageCmd",
        )
        text = replace_once(
            text,
            '                        wallpaperPicker.command = ["python3", Qt.resolvedUrl("pickfile.py").toString().replace("file://", ""), "--multiple", "--title", "Add wallpaper", "--filter", "Videos=video/mp4,video/webm,video/x-matroska,video/quicktime,video/x-m4v"];\n',
            '                        wallpaperPicker.command = page.rustPickFallback ? ["python3", Qt.resolvedUrl("pickfile.py").toString().replace("file://", ""), "--multiple", "--title", "Add wallpaper", "--filter", "Videos=video/mp4,video/webm,video/x-matroska,video/quicktime,video/x-m4v"] : [page.pickRustBin, "pickfile", "--multiple", "--title", "Add wallpaper", "--filter", "Videos=video/mp4,video/webm,video/x-matroska,video/quicktime,video/x-m4v"];\n',
            "ThemePage.pickVideoCmd",
        )

    return text


def patch_games_widget(text: str) -> str:
    if "/.local/bin/lucid-rs" in text:
        return text

    text = replace_once(
        text,
        '    property string launchingId: ""\n',
        '    property string launchingId: ""\n'
        '    readonly property string helper: Qt.resolvedUrl("steam-library.py").toString().replace("file://", "")\n'
        '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
        '    property bool rustFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
        '    property bool rustScanOk: false\n',
        "GamesWidget.rustProps",
    )
    text = replace_once(
        text,
        '    Process {\n'
        '        id: scan\n'
        '\n'
        '        command: ["python3", Qt.resolvedUrl("steam-library.py").toString().replace("file://", "")]\n'
        '\n'
        '        stdout: StdioCollector {\n'
        '            onStreamFinished: {\n'
        '                // an unchanged library keeps its delegates, so covers do not reload\n'
        '                if (this.text !== w.lastRaw) {\n'
        '                    try {\n'
        '                        var d = JSON.parse(this.text);\n'
        '                        w.found = d.found === true;\n'
        '                        w.launch = d.launch || [];\n'
        '                        w.games = d.games || [];\n'
        '                        w.lastRaw = this.text;\n'
        '                    } catch (e) {\n'
        '                        w.games = [];\n'
        '                    }\n'
        '                }\n'
        '                w.scanned = true;\n'
        '            }\n'
        '        }\n'
        '\n'
        '    }\n',
        '    Process {\n'
        '        id: scan\n'
        '\n'
        '        command: w.rustFallback ? ["python3", w.helper] : [w.rustBin, "steam-library"]\n'
        '        onStarted: w.rustScanOk = false\n'
        '        onExited: (code) => {\n'
        '            if (!w.rustFallback && !w.rustScanOk && code !== 0 && !scan.running) {\n'
        '                w.rustFallback = true;\n'
        '                scan.running = true;\n'
        '            }\n'
        '        }\n'
        '\n'
        '        stdout: StdioCollector {\n'
        '            onStreamFinished: {\n'
        '                // an unchanged library keeps its delegates, so covers do not reload\n'
        '                if (this.text === w.lastRaw) {\n'
        '                    if (w.lastRaw !== "")\n'
        '                        w.rustScanOk = true;\n'
        '                } else {\n'
        '                    try {\n'
        '                        var d = JSON.parse(this.text);\n'
        '                        w.rustScanOk = true;\n'
        '                        w.found = d.found === true;\n'
        '                        w.launch = d.launch || [];\n'
        '                        w.games = d.games || [];\n'
        '                        w.lastRaw = this.text;\n'
        '                    } catch (e) {\n'
        '                        if (!w.rustFallback)\n'
        '                            return ;\n'
        '\n'
        '                        w.games = [];\n'
        '                    }\n'
        '                }\n'
        '                w.scanned = true;\n'
        '            }\n'
        '        }\n'
        '\n'
        '    }\n',
        "GamesWidget.scanProc",
    )
    return text


def patch_startup(text: str) -> str:
    if "/.local/bin/lucid-rs" not in text:
        text = replace_once(
            text,
            '    readonly property string helper: Qt.resolvedUrl("lucidprefs/startuptool.py").toString().replace("file://", "")\n',
            '    readonly property string helper: Qt.resolvedUrl("lucidprefs/startuptool.py").toString().replace("file://", "")\n'
            '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
            '    property bool rustFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
            '    property bool rustListOk: false\n',
            "Startup.rustProps",
        )
        text = replace_once(
            text,
            '    Process {\n'
            '        id: listProc\n'
            '\n'
            '        command: ["python3", root.helper, "list"]\n'
            '\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                let d = {};\n'
            '                try {\n'
            '                    d = JSON.parse(this.text.trim() || "{}");\n'
            '                } catch (e) {\n'
            '                    d = {};\n'
            '                }\n'
            '                root.xdgEntries = Array.isArray(d.entries) ? d.entries : [];\n'
            '                root.xdgTarget = d.target || "";\n'
            '                root.xdgProbed = true;\n'
            '            }\n'
            '        }\n'
            '\n'
            '    }\n',
            '    Process {\n'
            '        id: listProc\n'
            '\n'
            '        command: root.rustFallback ? ["python3", root.helper, "list"] : [root.rustBin, "startuptool-list"]\n'
            '        onStarted: root.rustListOk = false\n'
            '        onExited: (code) => {\n'
            '            if (!root.rustFallback && !root.rustListOk && code !== 0 && !listProc.running) {\n'
            '                root.rustFallback = true;\n'
            '                listProc.running = true;\n'
            '            }\n'
            '        }\n'
            '\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                if (!root.rustFallback && this.text.trim() === "")\n'
            '                    return ;\n'
            '\n'
            '                let d = {};\n'
            '                try {\n'
            '                    d = JSON.parse(this.text.trim() || "{}");\n'
            '                    root.rustListOk = true;\n'
            '                } catch (e) {\n'
            '                    if (!root.rustFallback)\n'
            '                        return ;\n'
            '\n'
            '                    d = {};\n'
            '                }\n'
            '                root.xdgEntries = Array.isArray(d.entries) ? d.entries : [];\n'
            '                root.xdgTarget = d.target || "";\n'
            '                root.xdgProbed = true;\n'
            '            }\n'
            '        }\n'
            '\n'
            '    }\n',
            "Startup.listProc",
        )

    if '"startuptool", "config"' not in text:
        text = replace_once(
            text,
            '    property bool rustListOk: false\n',
            '    property bool rustListOk: false\n'
            '    property bool rustConfigOk: false\n'
            '    property bool rustTakeOk: false\n'
            '    property string pendingSetId: ""\n'
            '    property bool pendingSetOn: false\n'
            '    property string pendingTakeJson: ""\n',
            "Startup.fullRustProps",
        )
        text = replace_once(
            text,
            '        takeProc.command = ["python3", root.helper, "take", JSON.stringify(lines.map((l) => {\n'
            '            return {\n'
            '                "file": l.file,\n'
            '                "line": l.line,\n'
            '                "text": l.text,\n'
            '                "moved": moved\n'
            '            };\n'
            '        }))];\n',
            '        root.pendingTakeJson = JSON.stringify(lines.map((l) => {\n'
            '            return {\n'
            '                "file": l.file,\n'
            '                "line": l.line,\n'
            '                "text": l.text,\n'
            '                "moved": moved\n'
            '            };\n'
            '        }));\n'
            '        takeProc.command = root.rustFallback ? ["python3", root.helper, "take", root.pendingTakeJson] : [root.rustBin, "startuptool", "take", root.pendingTakeJson];\n',
            "Startup.takeCmd",
        )
        text = replace_once(
            text,
            '    function setXdg(id, on) {\n'
            '        root.xdgBusy = true;\n'
            '        setProc.command = ["python3", root.helper, "set", id, on ? "on" : "off"];\n'
            '        setProc.running = true;\n'
            '    }\n',
            '    function setXdg(id, on) {\n'
            '        root.xdgBusy = true;\n'
            '        root.pendingSetId = id;\n'
            '        root.pendingSetOn = on;\n'
            '        setProc.command = root.rustFallback ? ["python3", root.helper, "set", id, on ? "on" : "off"] : [root.rustBin, "startuptool", "set", id, on ? "on" : "off"];\n'
            '        setProc.running = true;\n'
            '    }\n',
            "Startup.setXdgCmd",
        )
        text = replace_once(
            text,
            '    Process {\n'
            '        id: configProc\n'
            '\n'
            '        command: ["python3", root.helper, "config"]\n'
            '\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                let d = {};\n'
            '                try {\n'
            '                    d = JSON.parse(this.text.trim() || "{}");\n'
            '                } catch (e) {\n'
            '                    d = {};\n'
            '                }\n',
            '    Process {\n'
            '        id: configProc\n'
            '\n'
            '        command: root.rustFallback ? ["python3", root.helper, "config"] : [root.rustBin, "startuptool", "config"]\n'
            '        onStarted: root.rustConfigOk = false\n'
            '        onExited: (code) => {\n'
            '            if (!root.rustFallback && !root.rustConfigOk && code !== 0 && !configProc.running) {\n'
            '                root.rustFallback = true;\n'
            '                configProc.running = true;\n'
            '            }\n'
            '        }\n'
            '\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                if (!root.rustFallback && this.text.trim() === "")\n'
            '                    return ;\n'
            '\n'
            '                let d = {};\n'
            '                try {\n'
            '                    d = JSON.parse(this.text.trim() || "{}");\n'
            '                    root.rustConfigOk = true;\n'
            '                } catch (e) {\n'
            '                    if (!root.rustFallback)\n'
            '                        return ;\n'
            '\n'
            '                    d = {};\n'
            '                }\n',
            "Startup.configProc",
        )
        text = replace_once(
            text,
            '    Process {\n'
            '        id: takeProc\n'
            '\n'
            '        property bool moved: true\n'
            '        property var lines: []\n'
            '\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                let d = {};\n'
            '                try {\n'
            '                    d = JSON.parse(this.text.trim() || "{}");\n'
            '                } catch (e) {\n'
            '                    d = {};\n'
            '                }\n',
            '    Process {\n'
            '        id: takeProc\n'
            '\n'
            '        property bool moved: true\n'
            '        property var lines: []\n'
            '\n'
            '        onStarted: root.rustTakeOk = false\n'
            '        onExited: (code) => {\n'
            '            if (!root.rustFallback && !root.rustTakeOk && code !== 0 && !takeProc.running) {\n'
            '                root.rustFallback = true;\n'
            '                takeProc.command = ["python3", root.helper, "take", root.pendingTakeJson];\n'
            '                takeProc.running = true;\n'
            '            }\n'
            '        }\n'
            '\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                if (!root.rustFallback && this.text.trim() === "")\n'
            '                    return ;\n'
            '\n'
            '                let d = {};\n'
            '                try {\n'
            '                    d = JSON.parse(this.text.trim() || "{}");\n'
            '                    root.rustTakeOk = true;\n'
            '                } catch (e) {\n'
            '                    if (!root.rustFallback)\n'
            '                        return ;\n'
            '\n'
            '                    d = {};\n'
            '                }\n',
            "Startup.takeProc",
        )
        text = replace_once(
            text,
            '    Process {\n'
            '        id: setProc\n'
            '\n'
            '        onExited: {\n'
            '            root.xdgBusy = false;\n'
            '            root.refresh();\n'
            '        }\n'
            '    }\n',
            '    Process {\n'
            '        id: setProc\n'
            '\n'
            '        onExited: (code) => {\n'
            '            if (!root.rustFallback && code !== 0) {\n'
            '                root.rustFallback = true;\n'
            '                setProc.command = ["python3", root.helper, "set", root.pendingSetId, root.pendingSetOn ? "on" : "off"];\n'
            '                setProc.running = true;\n'
            '                return ;\n'
            '            }\n'
            '            root.xdgBusy = false;\n'
            '            root.refresh();\n'
            '        }\n'
            '    }\n',
            "Startup.setProc",
        )

    return text


def patch_templates(text: str) -> str:
    if "/.local/bin/lucid-rs" not in text:
        text = replace_once(
            text,
            '    readonly property string helper: root.home + "/.config/lucid/templates.py"\n',
            '    readonly property string helper: root.home + "/.config/lucid/templates.py"\n'
            '    readonly property string rustBin: root.home + "/.local/bin/lucid-rs"\n'
            '    property bool rustFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n',
            "Templates.rustProps",
        )
        text = replace_once(
            text,
            '    function refresh() {\n'
            '        root.run(["python3", root.helper, "list"], (r) => {\n'
            '            if (!r)\n'
            '                return ;\n'
            '\n'
            '            root.configured = r.templates || [];\n'
            '            root.catalog = r.catalog || [];\n'
            '            root.loaded = true;\n'
            '        });\n'
            '    }\n',
            '    function refresh() {\n'
            '        const cmd = root.rustFallback ? ["python3", root.helper, "list"] : [root.rustBin, "templates-list"];\n'
            '        root.run(cmd, (r) => {\n'
            '            if (!r) {\n'
            '                if (!root.rustFallback) {\n'
            '                    root.rustFallback = true;\n'
            '                    root.refresh();\n'
            '                }\n'
            '                return ;\n'
            '            }\n'
            '\n'
            '            root.configured = r.templates || [];\n'
            '            root.catalog = r.catalog || [];\n'
            '            root.loaded = true;\n'
            '        });\n'
            '    }\n',
            "Templates.refresh",
        )

    if '"templates", "set"' not in text:
        text = replace_once(
            text,
            '    function setEnabled(name, on) {\n'
            '        root.busy = name;\n'
            '        root.run(["python3", root.helper, "set", name, on ? "on" : "off"], (r) => {\n',
            '    function runCmd(rustArgs, pyArgs, then) {\n'
            '        var rCmd = [root.rustBin, "templates"].concat(rustArgs);\n'
            '        var pCmd = ["python3", root.helper].concat(pyArgs);\n'
            '        if (root.rustFallback) {\n'
            '            root.run(pCmd, then);\n'
            '            return ;\n'
            '        }\n'
            '        root.run(rCmd, (r) => {\n'
            '            if (!r) {\n'
            '                root.rustFallback = true;\n'
            '                root.run(pCmd, then);\n'
            '                return ;\n'
            '            }\n'
            '            if (then)\n'
            '                then(r);\n'
            '        });\n'
            '    }\n'
            '\n'
            '    function setEnabled(name, on) {\n'
            '        root.busy = name;\n'
            '        root.runCmd(["set", name, on ? "on" : "off"], ["set", name, on ? "on" : "off"], (r) => {\n',
            "Templates.setEnabled",
        )
        text = replace_once(
            text,
            '    function add(name, input, output, hook, then) {\n'
            '        var cmd = ["python3", root.helper, "add", name, input, output];\n'
            '        if (hook.trim() !== "")\n'
            '            cmd.push("--hook", hook.trim());\n'
            '\n'
            '        root.busy = name;\n'
            '        root.run(cmd, (r) => {\n',
            '    function add(name, input, output, hook, then) {\n'
            '        var sub = ["add", name, input, output];\n'
            '        if (hook.trim() !== "")\n'
            '            sub.push("--hook", hook.trim());\n'
            '\n'
            '        root.busy = name;\n'
            '        root.runCmd(sub, sub, (r) => {\n',
            "Templates.add",
        )
        text = replace_once(
            text,
            '    function remove(name) {\n'
            '        root.busy = name;\n'
            '        root.run(["python3", root.helper, "remove", name], (r) => {\n',
            '    function remove(name) {\n'
            '        root.busy = name;\n'
            '        root.runCmd(["remove", name], ["remove", name], (r) => {\n',
            "Templates.remove",
        )
        text = replace_once(
            text,
            '    function tryTemplate(input, then) {\n'
            '        root.run(["python3", root.helper, "try", input], (r) => {\n',
            '    function tryTemplate(input, then) {\n'
            '        root.runCmd(["try", input], ["try", input], (r) => {\n',
            "Templates.tryTemplate",
        )

    return text


def patch_users(text: str) -> str:
    if "/.local/bin/lucid-rs" not in text:
        text = replace_once(
            text,
            '    readonly property string helper: Qt.resolvedUrl("lucidprefs/usertool.py").toString().replace("file://", "")\n',
            '    readonly property string helper: Qt.resolvedUrl("lucidprefs/usertool.py").toString().replace("file://", "")\n'
            '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
            '    property bool rustFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
            '    property bool rustProbeOk: false\n',
            "Users.rustProps",
        )
        text = replace_once(
            text,
            '    Process {\n'
            '        id: probeProc\n'
            '\n'
            '        running: true\n'
            '        command: ["python3", root.helper, "probe"]\n'
            '\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                var d = ({\n'
            '                });\n'
            '                try {\n'
            '                    d = JSON.parse(this.text.trim() || "{}");\n'
            '                } catch (e) {\n'
            '                    root.lastError = I18n.tr("could not read this machine\'s accounts");\n'
            '                    root.probed = true;\n'
            '                    return ;\n'
            '                }\n',
            '    Process {\n'
            '        id: probeProc\n'
            '\n'
            '        running: true\n'
            '        command: root.rustFallback ? ["python3", root.helper, "probe"] : [root.rustBin, "usertool-probe"]\n'
            '        onStarted: root.rustProbeOk = false\n'
            '        onExited: (code) => {\n'
            '            if (!root.rustFallback && !root.rustProbeOk && code !== 0 && !probeProc.running) {\n'
            '                root.rustFallback = true;\n'
            '                probeProc.running = true;\n'
            '            }\n'
            '        }\n'
            '\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                if (!root.rustFallback && this.text.trim() === "")\n'
            '                    return ;\n'
            '\n'
            '                var d = ({\n'
            '                });\n'
            '                try {\n'
            '                    d = JSON.parse(this.text.trim() || "{}");\n'
            '                    root.rustProbeOk = true;\n'
            '                } catch (e) {\n'
            '                    if (!root.rustFallback)\n'
            '                        return ;\n'
            '\n'
            '                    root.lastError = I18n.tr("could not read this machine\'s accounts");\n'
            '                    root.probed = true;\n'
            '                    return ;\n'
            '                }\n',
            "Users.probeProc",
        )

    if '"usertool", "faces"' not in text:
        text = replace_once(
            text,
            '    property bool rustProbeOk: false\n',
            '    property bool rustProbeOk: false\n'
            '    property bool rustFacesOk: false\n'
            '    property bool rustApplyOk: false\n',
            "Users.fullRustProps",
        )
        text = replace_once(
            text,
            '        histProc.command = ["python3", root.helper, "history"];\n',
            '        histProc.command = root.rustFallback ? ["python3", root.helper, "history"] : [root.rustBin, "usertool", "history"];\n',
            "Users.loadHistory",
        )
        text = replace_once(
            text,
            '        histProc.command = ["python3", root.helper, "history-clear"];\n',
            '        histProc.command = root.rustFallback ? ["python3", root.helper, "history-clear"] : [root.rustBin, "usertool", "history-clear"];\n',
            "Users.clearHistory",
        )
        text = replace_once(
            text,
            '        applyProc.pending = JSON.stringify(cmd);\n'
            '        applyProc.label = label || "";\n'
            '        applyProc.touchedAvatar = cmd.avatar !== undefined;\n'
            '        applyProc.command = ["python3", root.helper, mode];\n',
            '        applyProc.pending = JSON.stringify(cmd);\n'
            '        applyProc.lastPending = applyProc.pending;\n'
            '        applyProc.lastMode = mode;\n'
            '        applyProc.label = label || "";\n'
            '        applyProc.touchedAvatar = cmd.avatar !== undefined;\n'
            '        applyProc.command = root.rustFallback ? ["python3", root.helper, mode] : [root.rustBin, "usertool", mode];\n',
            "Users.send",
        )
        text = replace_once(
            text,
            '    Process {\n'
            '        id: facesProc\n'
            '\n'
            '        command: ["python3", root.helper, "faces"]\n'
            '\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                try {\n'
            '                    root.faces = JSON.parse(this.text.trim() || "{}").faces || [];\n'
            '                } catch (e) {\n'
            '                    root.faces = [];\n'
            '                }\n'
            '                root.facesLoaded = true;\n'
            '            }\n'
            '        }\n',
            '    Process {\n'
            '        id: facesProc\n'
            '\n'
            '        command: root.rustFallback ? ["python3", root.helper, "faces"] : [root.rustBin, "usertool", "faces"]\n'
            '        onStarted: root.rustFacesOk = false\n'
            '        onExited: (code) => {\n'
            '            if (!root.rustFallback && !root.rustFacesOk && code !== 0 && !facesProc.running) {\n'
            '                root.rustFallback = true;\n'
            '                facesProc.running = true;\n'
            '            }\n'
            '        }\n'
            '\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                if (!root.rustFallback && this.text.trim() === "")\n'
            '                    return ;\n'
            '\n'
            '                try {\n'
            '                    root.faces = JSON.parse(this.text.trim() || "{}").faces || [];\n'
            '                    root.rustFacesOk = true;\n'
            '                } catch (e) {\n'
            '                    if (!root.rustFallback)\n'
            '                        return ;\n'
            '\n'
            '                    root.faces = [];\n'
            '                }\n'
            '                root.facesLoaded = true;\n'
            '            }\n'
            '        }\n',
            "Users.facesProc",
        )
        text = replace_once(
            text,
            '    Process {\n'
            '        id: applyProc\n'
            '\n'
            '        property string pending: ""\n'
            '        property string label: ""\n'
            '        property bool touchedAvatar: false\n'
            '\n'
            '        stdinEnabled: true\n'
            '        onStarted: {\n'
            '            write(applyProc.pending);\n'
            '            applyProc.pending = "";\n'
            '            stdinCloser.start();\n'
            '        }\n'
            '        onExited: {\n'
            '            root.busy = false;\n'
            '            stdinEnabled = true;\n'
            '            if (applyProc.touchedAvatar)\n'
            '                root.avatarRev = root.avatarRev + 1;\n'
            '\n'
            '            // the daemon has finished writing by the time it answers; re-read\n'
            '            root.probe();\n'
            '        }\n'
            '\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                var r = ({\n'
            '                });\n'
            '                try {\n'
            '                    r = JSON.parse(this.text.trim() || "{}");\n'
            '                } catch (e) {\n'
            '                    root.lastError = I18n.tr("that change could not be made");\n'
            '                    root.lastErrorKind = "error";\n'
            '                    root.failed(root.lastError, "error");\n'
            '                    return ;\n'
            '                }\n',
            '    Process {\n'
            '        id: applyProc\n'
            '\n'
            '        property string pending: ""\n'
            '        property string lastPending: ""\n'
            '        property string lastMode: ""\n'
            '        property string label: ""\n'
            '        property bool touchedAvatar: false\n'
            '\n'
            '        stdinEnabled: true\n'
            '        onStarted: {\n'
            '            root.rustApplyOk = false;\n'
            '            write(applyProc.pending);\n'
            '            applyProc.pending = "";\n'
            '            stdinCloser.start();\n'
            '        }\n'
            '        onExited: (code) => {\n'
            '            stdinEnabled = true;\n'
            '            if (!root.rustFallback && !root.rustApplyOk && code !== 0 && !applyProc.running) {\n'
            '                root.rustFallback = true;\n'
            '                applyProc.pending = applyProc.lastPending;\n'
            '                applyProc.command = ["python3", root.helper, applyProc.lastMode];\n'
            '                applyProc.running = true;\n'
            '                return ;\n'
            '            }\n'
            '            root.busy = false;\n'
            '            if (applyProc.touchedAvatar)\n'
            '                root.avatarRev = root.avatarRev + 1;\n'
            '\n'
            '            // the daemon has finished writing by the time it answers; re-read\n'
            '            root.probe();\n'
            '        }\n'
            '\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                if (!root.rustFallback && this.text.trim() === "")\n'
            '                    return ;\n'
            '\n'
            '                var r = ({\n'
            '                });\n'
            '                try {\n'
            '                    r = JSON.parse(this.text.trim() || "{}");\n'
            '                    root.rustApplyOk = true;\n'
            '                } catch (e) {\n'
            '                    if (!root.rustFallback)\n'
            '                        return ;\n'
            '\n'
            '                    root.lastError = I18n.tr("that change could not be made");\n'
            '                    root.lastErrorKind = "error";\n'
            '                    root.failed(root.lastError, "error");\n'
            '                    return ;\n'
            '                }\n',
            "Users.applyProc",
        )

    return text


def patch_lockscreen(text: str) -> str:
    if "/.local/bin/lucid-rs" in text:
        return text

    text = replace_once(
        text,
        '    property bool locked: false\n',
        '    property bool locked: false\n'
        '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
        '    property bool rustLogindFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n',
        "Lockscreen.rustProps",
    )
    old_watch = r'''    Process {
        id: logindWatch

        running: true
        command: ["sh", "-c", "id=$(busctl --system get-property org.freedesktop.login1 /org/freedesktop/login1/session/auto org.freedesktop.login1.Session Id 2>/dev/null | sed 's/^s \"//;s/\"$//'); " + "[ -n \"$id\" ] || exit 3; " + "p=$(busctl --system call org.freedesktop.login1 /org/freedesktop/login1 org.freedesktop.login1.Manager GetSession s \"$id\" 2>/dev/null | sed 's/^o \"//;s/\"$//'); " + "[ -n \"$p\" ] || exit 3; " + "exec gdbus monitor --system --dest org.freedesktop.login1 --object-path \"$p\""]
        onExited: (code) => {
            if (code !== 3)
                logindRetry.restart();

        }'''
    new_watch = r'''    Process {
        id: logindWatch

        property double startedAt: 0

        running: true
        command: root.rustLogindFallback ? ["sh", "-c", "id=$(busctl --system get-property org.freedesktop.login1 /org/freedesktop/login1/session/auto org.freedesktop.login1.Session Id 2>/dev/null | sed 's/^s \"//;s/\"$//'); " + "[ -n \"$id\" ] || exit 3; " + "p=$(busctl --system call org.freedesktop.login1 /org/freedesktop/login1 org.freedesktop.login1.Manager GetSession s \"$id\" 2>/dev/null | sed 's/^o \"//;s/\"$//'); " + "[ -n \"$p\" ] || exit 3; " + "exec gdbus monitor --system --dest org.freedesktop.login1 --object-path \"$p\""] : [root.rustBin, "logind-watch"]
        onStarted: logindWatch.startedAt = Date.now()
        onExited: (code) => {
            if (code === 3)
                return ;

            if (!root.rustLogindFallback && code !== 0 && (Date.now() - logindWatch.startedAt) < 2000 && !logindWatch.running) {
                root.rustLogindFallback = true;
                logindWatch.running = true;
                return ;
            }
            logindRetry.restart();
        }'''
    text = replace_once(text, old_watch, new_watch, "Lockscreen.logindWatch")
    return text


def patch_icon_theme(text: str) -> str:
    if "/.local/bin/lucid-rs" in text:
        return text

    text = replace_once(
        text,
        '    readonly property string script: Qt.resolvedUrl("./resolve-icons.sh").toString().replace("file://", "")\n',
        '    readonly property string script: Qt.resolvedUrl("./resolve-icons.sh").toString().replace("file://", "")\n'
        '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
        '    property bool rustWatchFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
        '    property bool rustResolveFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n',
        "IconTheme.rustProps",
    )
    text = replace_once(
        text,
        '        iconTheme.resolver.command = ["sh", iconTheme.script, iconTheme.themeName].concat(names);\n',
        '        iconTheme.resolver.command = iconTheme.rustResolveFallback ? ["sh", iconTheme.script, iconTheme.themeName].concat(names) : [iconTheme.rustBin, "resolve-icons", iconTheme.themeName].concat(names);\n',
        "IconTheme.resolverCmd",
    )
    text = replace_once(
        text,
        '    property Process watcher: Process {\n'
        '        running: true\n'
        '        command: ["sh", "-c", "gsettings get org.gnome.desktop.interface icon-theme; gsettings monitor org.gnome.desktop.interface icon-theme"]\n',
        '    property Process watcher: Process {\n'
        '        running: true\n'
        '        command: iconTheme.rustWatchFallback ? ["sh", "-c", "gsettings get org.gnome.desktop.interface icon-theme; gsettings monitor org.gnome.desktop.interface icon-theme"] : [iconTheme.rustBin, "icon-theme-watch"]\n'
        '        onExited: (code) => {\n'
        '            if (!iconTheme.rustWatchFallback && code !== 0 && !iconTheme.watcher.running) {\n'
        '                iconTheme.rustWatchFallback = true;\n'
        '                iconTheme.watcher.running = true;\n'
        '            }\n'
        '        }\n',
        "IconTheme.watcherCmd",
    )
    text = replace_once(
        text,
        '    property Process resolver: Process {\n'
        '        stdout: StdioCollector {\n',
        '    property Process resolver: Process {\n'
        '        onExited: (code) => {\n'
        '            if (!iconTheme.rustResolveFallback && code !== 0 && !iconTheme.resolver.running && iconTheme.pendingNames.length > 0 && iconTheme.themeName !== "") {\n'
        '                iconTheme.rustResolveFallback = true;\n'
        '                iconTheme.resolver.command = ["sh", iconTheme.script, iconTheme.themeName].concat(iconTheme.pendingNames);\n'
        '                iconTheme.resolver.running = true;\n'
        '            }\n'
        '        }\n\n'
        '        stdout: StdioCollector {\n',
        "IconTheme.resolverFallback",
    )
    return text


def patch_env(text: str) -> str:
    if "/.local/bin/lucid-rs" not in text:
        text = replace_once(
            text,
            '    readonly property string shadowHelper: Qt.resolvedUrl("lucidprefs/cursorshadow.py").toString().replace("file://", "")\n',
            '    readonly property string shadowHelper: Qt.resolvedUrl("lucidprefs/cursorshadow.py").toString().replace("file://", "")\n'
            '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
            '    property bool rustProbeFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
            '    property bool rustShadowFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
            '    property bool rustIconsFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
            '    property bool rustProbeOk: false\n'
            '    property bool rustShadowOk: false\n'
            '    property bool rustIconsOk: false\n',
            "Env.rustProps",
        )
        text = replace_once(
            text,
            '    Process {\n'
            '        id: probeProc\n\n'
            '        running: true\n'
            '        command: ["python3", root.helper, "probe"]\n\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                var d = {\n'
            '                };\n'
            '                try {\n'
            '                    d = JSON.parse(this.text.trim() || "{}");\n'
            '                } catch (e) {\n'
            '                    root.lastError = I18n.tr("could not read the machine\'s appearance settings");\n'
            '                    root.probed = true;\n'
            '                    return ;\n'
            '                }\n',
            '    Process {\n'
            '        id: probeProc\n\n'
            '        running: true\n'
            '        command: root.rustProbeFallback ? ["python3", root.helper, "probe"] : [root.rustBin, "envtool-probe"]\n'
            '        onStarted: root.rustProbeOk = false\n'
            '        onExited: (code) => {\n'
            '            if (!root.rustProbeFallback && !root.rustProbeOk && code !== 0 && !probeProc.running) {\n'
            '                root.rustProbeFallback = true;\n'
            '                probeProc.running = true;\n'
            '            }\n'
            '        }\n\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                if (!root.rustProbeFallback && this.text.trim() === "")\n'
            '                    return ;\n\n'
            '                var d = {\n'
            '                };\n'
            '                try {\n'
            '                    d = JSON.parse(this.text.trim() || "{}");\n'
            '                    root.rustProbeOk = true;\n'
            '                } catch (e) {\n'
            '                    if (!root.rustProbeFallback)\n'
            '                        return ;\n\n'
            '                    root.lastError = I18n.tr("could not read the machine\'s appearance settings");\n'
            '                    root.probed = true;\n'
            '                    return ;\n'
            '                }\n',
            "Env.probeProc",
        )
        text = replace_once(
            text,
            '    Process {\n'
            '        id: shadowProc\n\n'
            '        running: true\n'
            '        command: ["python3", root.shadowHelper, "probe"]\n\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                try {\n'
            '                    root.shadowThemes = JSON.parse(this.text.trim() || "{}").themes || ({\n'
            '                    });\n'
            '                } catch (e) {\n'
            '                    root.shadowThemes = ({\n'
            '                    });\n'
            '                }\n',
            '    Process {\n'
            '        id: shadowProc\n\n'
            '        running: true\n'
            '        command: root.rustShadowFallback ? ["python3", root.shadowHelper, "probe"] : [root.rustBin, "cursorshadow-probe"]\n'
            '        onStarted: root.rustShadowOk = false\n'
            '        onExited: (code) => {\n'
            '            if (!root.rustShadowFallback && !root.rustShadowOk && code !== 0 && !shadowProc.running) {\n'
            '                root.rustShadowFallback = true;\n'
            '                shadowProc.running = true;\n'
            '            }\n'
            '        }\n\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                if (!root.rustShadowFallback && this.text.trim() === "")\n'
            '                    return ;\n\n'
            '                try {\n'
            '                    root.shadowThemes = JSON.parse(this.text.trim() || "{}").themes || ({\n'
            '                    });\n'
            '                    root.rustShadowOk = true;\n'
            '                } catch (e) {\n'
            '                    if (!root.rustShadowFallback)\n'
            '                        return ;\n\n'
            '                    root.shadowThemes = ({\n'
            '                    });\n'
            '                }\n',
            "Env.shadowProc",
        )
        text = replace_once(
            text,
            '    Process {\n'
            '        id: previewProc\n\n'
            '        command: ["python3", root.helper, "icons"]\n\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                try {\n'
            '                    root.iconPreviews = JSON.parse(this.text.trim() || "{}");\n'
            '                    root.previewsLoaded = true;\n'
            '                } catch (e) {\n'
            '                    root.iconPreviews = ({\n'
            '                    });\n'
            '                }\n'
            '            }\n'
            '        }\n',
            '    Process {\n'
            '        id: previewProc\n\n'
            '        command: root.rustIconsFallback ? ["python3", root.helper, "icons"] : [root.rustBin, "envtool-icons"]\n'
            '        onStarted: root.rustIconsOk = false\n'
            '        onExited: (code) => {\n'
            '            if (!root.rustIconsFallback && !root.rustIconsOk && code !== 0 && !previewProc.running) {\n'
            '                root.rustIconsFallback = true;\n'
            '                previewProc.running = true;\n'
            '            }\n'
            '        }\n\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                if (!root.rustIconsFallback && this.text.trim() === "")\n'
            '                    return ;\n\n'
            '                try {\n'
            '                    root.iconPreviews = JSON.parse(this.text.trim() || "{}");\n'
            '                    root.previewsLoaded = true;\n'
            '                    root.rustIconsOk = true;\n'
            '                } catch (e) {\n'
            '                    if (!root.rustIconsFallback)\n'
            '                        return ;\n\n'
            '                    root.iconPreviews = ({\n'
            '                    });\n'
            '                }\n'
            '            }\n'
            '        }\n',
            "Env.previewProc",
        )

    if '"envtool-apply"' not in text:
        text = replace_once(
            text,
            '    property bool rustIconsOk: false\n',
            '    property bool rustIconsOk: false\n'
            '    property bool rustApplyFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
            '    property bool rustApplyOk: false\n'
            '    property string pendingApplyPayload: ""\n',
            "Env.applyRustProps",
        )
        text = replace_once(
            text,
            '        applyProc.running = false;\n'
            '        applyProc.command = ["python3", root.helper, "apply", want];\n'
            '        applyProc.running = true;\n',
            '        root.pendingApplyPayload = want;\n'
            '        applyProc.running = false;\n'
            '        applyProc.command = root.rustApplyFallback ? ["python3", root.helper, "apply", want] : [root.rustBin, "envtool-apply", want];\n'
            '        applyProc.running = true;\n',
            "Env.applyCmd",
        )
        text = replace_once(
            text,
            '    Process {\n'
            '        id: applyProc\n'
            '\n'
            '        onExited: {\n'
            '            root.busy = false;\n'
            '            // Hyprland swaps the theme but keeps the old image on screen until\n'
            '            // the shape changes; the shell\'s own windows can ask for it again\n'
            '            Pointer.poke();\n'
            '            // the pickers list what is installed; a theme may have arrived since\n'
            '            root.rescan();\n'
            '        }\n'
            '\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                try {\n'
            '                    var r = JSON.parse(this.text.trim() || "{}");\n'
            '                    root.lastTouched = r.touched || [];\n'
            '                    root.lastError = r.ok === false ? (r.error || I18n.tr("could not apply")) : "";\n'
            '                } catch (e) {\n'
            '                    root.lastError = I18n.tr("could not apply");\n'
            '                }\n'
            '            }\n'
            '        }\n',
            '    Process {\n'
            '        id: applyProc\n'
            '\n'
            '        onStarted: root.rustApplyOk = false\n'
            '        onExited: (code) => {\n'
            '            if (!root.rustApplyFallback && !root.rustApplyOk && code !== 0 && !applyProc.running) {\n'
            '                root.rustApplyFallback = true;\n'
            '                applyProc.command = ["python3", root.helper, "apply", root.pendingApplyPayload];\n'
            '                applyProc.running = true;\n'
            '                return ;\n'
            '            }\n'
            '            root.busy = false;\n'
            '            // Hyprland swaps the theme but keeps the old image on screen until\n'
            '            // the shape changes; the shell\'s own windows can ask for it again\n'
            '            Pointer.poke();\n'
            '            // the pickers list what is installed; a theme may have arrived since\n'
            '            root.rescan();\n'
            '        }\n'
            '\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                if (!root.rustApplyFallback && this.text.trim() === "")\n'
            '                    return ;\n'
            '\n'
            '                try {\n'
            '                    var r = JSON.parse(this.text.trim() || "{}");\n'
            '                    root.rustApplyOk = true;\n'
            '                    root.lastTouched = r.touched || [];\n'
            '                    root.lastError = r.ok === false ? (r.error || I18n.tr("could not apply")) : "";\n'
            '                } catch (e) {\n'
            '                    if (!root.rustApplyFallback)\n'
            '                        return ;\n'
            '\n'
            '                    root.lastError = I18n.tr("could not apply");\n'
            '                }\n'
            '            }\n'
            '        }\n',
            "Env.applyProc",
        )

    return text


def patch_desktop_icons(text: str) -> str:
    if '"desktop-luma"' in text:
        return text

    text = replace_once(
        text,
        '    readonly property string home: Quickshell.env("HOME")\n',
        '    readonly property string home: Quickshell.env("HOME")\n'
        '    readonly property string rustBin: root.home + "/.local/bin/lucid-rs"\n'
        '    property bool rustLumaFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
        '    property bool rustLumaOk: false\n',
        "DesktopIcons.rustProps",
    )
    text = replace_once(
        text,
        '        lumaProc.command = ["python3", root.script, "luma", path, String(root.screenW), String(root.screenH)];\n',
        '        lumaProc.command = root.rustLumaFallback ? ["python3", root.script, "luma", path, String(root.screenW), String(root.screenH)] : [root.rustBin, "desktop-luma", path, String(root.screenW), String(root.screenH)];\n',
        "DesktopIcons.lumaCmd",
    )
    text = replace_once(
        text,
        '    Process {\n'
        '        id: lumaProc\n'
        '\n'
        '        stdout: StdioCollector {\n'
        '            onStreamFinished: {\n'
        '                try {\n'
        '                    root.luma = JSON.parse(text);\n'
        '                } catch (e) {\n'
        '                }\n'
        '            }\n'
        '        }\n'
        '    }\n',
        '    Process {\n'
        '        id: lumaProc\n'
        '\n'
        '        onStarted: root.rustLumaOk = false\n'
        '        onExited: (code) => {\n'
        '            if (!root.rustLumaFallback && !root.rustLumaOk && code !== 0 && !lumaProc.running) {\n'
        '                root.rustLumaFallback = true;\n'
        '                if (root.lumaFor !== "")\n'
        '                    root.measureWallpaper(root.lumaFor);\n'
        '\n'
        '            }\n'
        '        }\n'
        '\n'
        '        stdout: StdioCollector {\n'
        '            onStreamFinished: {\n'
        '                if (!root.rustLumaFallback && text.trim() === "")\n'
        '                    return ;\n'
        '\n'
        '                try {\n'
        '                    root.luma = JSON.parse(text);\n'
        '                    root.rustLumaOk = true;\n'
        '                } catch (e) {\n'
        '                }\n'
        '            }\n'
        '        }\n'
        '    }\n',
        "DesktopIcons.lumaProc",
    )
    return text


def patch_agenda(text: str) -> str:
    if '"calfeeds"' in text:
        return text

    text = replace_once(
        text,
        '    property bool feedsBusy: false\n',
        '    property bool feedsBusy: false\n'
        '    readonly property string feedHelper: Qt.resolvedUrl("lucidprefs/calfeeds.py").toString().replace("file://", "")\n'
        '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
        '    property bool rustFeedFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n',
        "Agenda.rustProps",
    )
    text = replace_once(
        text,
        '        feedProc.command = ["python3", Qt.resolvedUrl("lucidprefs/calfeeds.py").toString().replace("file://", ""), "-", feedCache.path];\n',
        '        feedProc.command = root.rustFeedFallback ? ["python3", root.feedHelper, "-", feedCache.path] : [root.rustBin, "calfeeds", "-", feedCache.path];\n',
        "Agenda.feedCmd",
    )
    text = replace_once(
        text,
        '    Process {\n'
        '        id: feedProc\n'
        '\n'
        '        onExited: {\n'
        '            root.feedsBusy = false;\n'
        '            feedCache.reload();\n'
        '        }\n'
        '    }\n',
        '    Process {\n'
        '        id: feedProc\n'
        '\n'
        '        onExited: (code) => {\n'
        '            if (!root.rustFeedFallback && code !== 0) {\n'
        '                root.rustFeedFallback = true;\n'
        '                root.feedsBusy = false;\n'
        '                root.refreshFeeds();\n'
        '                return ;\n'
        '            }\n'
        '            root.feedsBusy = false;\n'
        '            feedCache.reload();\n'
        '        }\n'
        '    }\n',
        "Agenda.feedProc",
    )
    return text


def patch_github_widget(text: str) -> str:
    if '"github-contributions"' in text:
        return text

    text = replace_once(
        text,
        '    property var answer: null\n',
        '    property var answer: null\n'
        '    readonly property string helper: Qt.resolvedUrl("github-contributions.py").toString().replace("file://", "")\n'
        '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
        '    property bool rustFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
        '    property bool rustOk: false\n',
        "GithubWidget.rustProps",
    )
    text = replace_once(
        text,
        '        fetcher.command = ["python3", Qt.resolvedUrl("github-contributions.py").toString().replace("file://", ""), w.user];\n',
        '        fetcher.command = w.rustFallback ? ["python3", w.helper, w.user] : [w.rustBin, "github-contributions", w.user];\n',
        "GithubWidget.fetcherCmd",
    )
    text = replace_once(
        text,
        '    Process {\n'
        '        id: fetcher\n'
        '\n'
        '        stdout: StdioCollector {\n'
        '            onStreamFinished: {\n'
        '                try {\n'
        '                    w.answer = JSON.parse(this.text);\n'
        '                } catch (e) {\n'
        '                    w.answer = {\n'
        '                        "ok": false,\n'
        '                        "user": w.user,\n'
        '                        "error": "parse"\n'
        '                    };\n'
        '                }\n',
        '    Process {\n'
        '        id: fetcher\n'
        '\n'
        '        onStarted: w.rustOk = false\n'
        '        onExited: (code) => {\n'
        '            if (!w.rustFallback && !w.rustOk && code !== 0 && !fetcher.running) {\n'
        '                w.rustFallback = true;\n'
        '                fetcher.command = ["python3", w.helper, w.user];\n'
        '                fetcher.running = true;\n'
        '            }\n'
        '        }\n'
        '\n'
        '        stdout: StdioCollector {\n'
        '            onStreamFinished: {\n'
        '                if (!w.rustFallback && this.text.trim() === "")\n'
        '                    return ;\n'
        '\n'
        '                try {\n'
        '                    w.answer = JSON.parse(this.text);\n'
        '                    w.rustOk = true;\n'
        '                } catch (e) {\n'
        '                    if (!w.rustFallback)\n'
        '                        return ;\n'
        '\n'
        '                    w.answer = {\n'
        '                        "ok": false,\n'
        '                        "user": w.user,\n'
        '                        "error": "parse"\n'
        '                    };\n'
        '                }\n',
        "GithubWidget.fetcher",
    )
    return text


def patch_palettes_page(text: str) -> str:
    if '"add-theme"' in text:
        return text

    text = replace_once(
        text,
        '    readonly property string home: Quickshell.env("HOME")\n',
        '    readonly property string home: Quickshell.env("HOME")\n'
        '    readonly property string rustBin: page.home + "/.local/bin/lucid-rs"\n'
        '    readonly property string pickPy: Qt.resolvedUrl("pickfile.py").toString().replace("file://", "")\n'
        '    property bool rustFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n',
        "PalettesPage.rustProps",
    )
    text = replace_once(
        text,
        '        themeImport.command = ["python3", page.home + "/.config/lucid/add-theme.py", source.trim()];\n',
        '        themeImport.command = page.rustFallback ? ["python3", page.home + "/.config/lucid/add-theme.py", source.trim()] : [page.rustBin, "add-theme", source.trim()];\n',
        "PalettesPage.themeImport",
    )
    text = replace_once(
        text,
        '        galleryImport.command = ["python3", page.home + "/.config/lucid/add-theme.py", scheme.file, "--name", scheme.name, "--source", "tinted:" + scheme.id];\n',
        '        galleryImport.command = page.rustFallback ? ["python3", page.home + "/.config/lucid/add-theme.py", scheme.file, "--name", scheme.name, "--source", "tinted:" + scheme.id] : [page.rustBin, "add-theme", scheme.file, "--name", scheme.name, "--source", "tinted:" + scheme.id];\n',
        "PalettesPage.galleryImport",
    )
    text = replace_once(
        text,
        '        galleryUpdate.command = ["python3", page.home + "/.config/lucid/scheme-gallery.py", "update"];\n',
        '        galleryUpdate.command = page.rustFallback ? ["python3", page.home + "/.config/lucid/scheme-gallery.py", "update"] : [page.rustBin, "scheme-gallery", "update"];\n',
        "PalettesPage.galleryUpdate",
    )
    text = replace_once(
        text,
        '                exporter.command = ["python3", page.home + "/.config/lucid/palette-edit.py", "export", paletteEditor.palettePath, page.exportFormat, dest, page.exportName, Prefs.colorMode];\n',
        '                exporter.command = page.rustFallback ? ["python3", page.home + "/.config/lucid/palette-edit.py", "export", paletteEditor.palettePath, page.exportFormat, dest, page.exportName, Prefs.colorMode] : [page.rustBin, "palette-edit", "export", paletteEditor.palettePath, page.exportFormat, dest, page.exportName, Prefs.colorMode];\n',
        "PalettesPage.exporter",
    )
    text = replace_once(
        text,
        '                            filePicker.command = ["python3", Qt.resolvedUrl("pickfile.py").toString().replace("file://", ""), "--title", "Choose a colour scheme"];\n',
        '                            filePicker.command = page.rustFallback ? ["python3", page.pickPy, "--title", "Choose a colour scheme"] : [page.rustBin, "pickfile", "--title", "Choose a colour scheme"];\n',
        "PalettesPage.filePicker",
    )
    text = replace_once(
        text,
        '                            exportPicker.command = ["python3", Qt.resolvedUrl("pickfile.py").toString().replace("file://", ""), "--save", "--title", "Export the palette", "--file", page.home + "/" + file + (page.exportFormat === "lucid" ? ".json" : ".yaml")];\n',
        '                            exportPicker.command = page.rustFallback ? ["python3", page.pickPy, "--save", "--title", "Export the palette", "--file", page.home + "/" + file + (page.exportFormat === "lucid" ? ".json" : ".yaml")] : [page.rustBin, "pickfile", "--save", "--title", "Export the palette", "--file", page.home + "/" + file + (page.exportFormat === "lucid" ? ".json" : ".yaml")];\n',
        "PalettesPage.exportPicker",
    )
    return text


def patch_palette_editor(text: str) -> str:
    if '"palette-edit"' in text:
        return text

    text = replace_once(
        text,
        '    readonly property string home: Quickshell.env("HOME")\n',
        '    readonly property string home: Quickshell.env("HOME")\n'
        '    readonly property string rustBin: editor.home + "/.local/bin/lucid-rs"\n'
        '    property bool rustFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n',
        "PaletteEditor.rustProps",
    )
    text = replace_once(
        text,
        '        builder.command = ["python3", editor.home + "/.config/lucid/palette-edit.py", "build", d.surface, d.on_surface, d.primary, d.secondary, d.tertiary, d.error, Prefs.colorMode];\n',
        '        builder.command = editor.rustFallback ? ["python3", editor.home + "/.config/lucid/palette-edit.py", "build", d.surface, d.on_surface, d.primary, d.secondary, d.tertiary, d.error, Prefs.colorMode] : [editor.rustBin, "palette-edit", "build", d.surface, d.on_surface, d.primary, d.secondary, d.tertiary, d.error, Prefs.colorMode];\n',
        "PaletteEditor.build",
    )
    text = replace_once(
        text,
        '        saver.command = ["python3", editor.home + "/.config/lucid/palette-edit.py", "save", name.trim(), JSON.stringify(editor.draft), Prefs.colorMode];\n',
        '        saver.command = editor.rustFallback ? ["python3", editor.home + "/.config/lucid/palette-edit.py", "save", name.trim(), JSON.stringify(editor.draft), Prefs.colorMode] : [editor.rustBin, "palette-edit", "save", name.trim(), JSON.stringify(editor.draft), Prefs.colorMode];\n',
        "PaletteEditor.save",
    )
    return text


def patch_kdeconnect(text: str) -> str:
    if '"kdeconnect-bridge"' in text:
        return text

    text = replace_once(
        text,
        '    property bool installed: false\n',
        '    property bool installed: false\n'
        '    readonly property string helper: Qt.resolvedUrl("lucidprefs/kdeconnect-bridge.py").toString().replace("file://", "")\n'
        '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
        '    property bool rustFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
        '    property bool rustBridgeAnswered: false\n',
        "KdeConnect.rustProps",
    )
    text = replace_once(
        text,
        '    Process {\n'
        '        id: bridge\n'
        '\n'
        '        stdinEnabled: true\n'
        '        command: ["python3", Qt.resolvedUrl("lucidprefs/kdeconnect-bridge.py").toString().replace("file://", "")]\n'
        '        onExited: (code) => {\n'
        '            root.running = false;\n'
        '            if (root.active && code !== 0)\n'
        '                root.lastError = I18n.tr("the KDE Connect bridge stopped (code %1)", code);\n'
        '\n'
        '        }\n',
        '    Process {\n'
        '        id: bridge\n'
        '\n'
        '        stdinEnabled: true\n'
        '        command: root.rustFallback ? ["python3", root.helper] : [root.rustBin, "kdeconnect-bridge"]\n'
        '        onStarted: root.rustBridgeAnswered = false\n'
        '        onExited: (code) => {\n'
        '            root.running = false;\n'
        '            if (!root.rustFallback && !root.rustBridgeAnswered && code !== 0 && root.active && !bridge.running) {\n'
        '                root.rustFallback = true;\n'
        '                bridge.running = true;\n'
        '                return ;\n'
        '            }\n'
        '            if (root.active && code !== 0)\n'
        '                root.lastError = I18n.tr("the KDE Connect bridge stopped (code %1)", code);\n'
        '\n'
        '        }\n',
        "KdeConnect.bridge",
    )
    text = replace_once(
        text,
        '                    root.everAnswered = true;\n',
        '                    root.everAnswered = true;\n'
        '                    root.rustBridgeAnswered = true;\n',
        "KdeConnect.rustAnswered",
    )
    return text


def patch_avatar_picker(text: str) -> str:
    if '"pickfile"' in text:
        return text

    text = replace_once(
        text,
        '    property var user: null\n',
        '    property var user: null\n'
        '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
        '    property bool rustPickFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n',
        "AvatarPicker.rustProps",
    )
    text = replace_once(
        text,
        '                        browse.command = ["python3", Qt.resolvedUrl("pickfile.py").toString().replace("file://", ""), "--title", "Choose an account picture", "--filter", "Images=image/jpeg,image/png,image/webp"];\n',
        '                        browse.command = picker.rustPickFallback ? ["python3", Qt.resolvedUrl("pickfile.py").toString().replace("file://", ""), "--title", "Choose an account picture", "--filter", "Images=image/jpeg,image/png,image/webp"] : [picker.rustBin, "pickfile", "--title", "Choose an account picture", "--filter", "Images=image/jpeg,image/png,image/webp"];\n',
        "AvatarPicker.browseCmd",
    )
    return text


def patch_bluetooth_page(text: str) -> str:
    if '"pickfile"' in text:
        return text

    text = replace_once(
        text,
        'import Quickshell.Bluetooth\n',
        'import Quickshell\nimport Quickshell.Bluetooth\n',
        "BluetoothPage.importQuickshell",
    )
    text = replace_once(
        text,
        '    property string filter: ""\n',
        '    property string filter: ""\n'
        '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
        '    property bool rustPickFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n',
        "BluetoothPage.rustProps",
    )
    text = replace_once(
        text,
        '                        folderPicker.command = ["python3", Qt.resolvedUrl("pickfile.py").toString().replace("file://", ""), "--directory", "--title", "Save received files to", "--file", BtReceive.folder];\n',
        '                        folderPicker.command = page.rustPickFallback ? ["python3", Qt.resolvedUrl("pickfile.py").toString().replace("file://", ""), "--directory", "--title", "Save received files to", "--file", BtReceive.folder] : [page.rustBin, "pickfile", "--directory", "--title", "Save received files to", "--file", BtReceive.folder];\n',
        "BluetoothPage.folderPickerCmd",
    )
    return text


def patch_capture_page(text: str) -> str:
    if '"pickfile"' in text:
        return text

    text = replace_once(
        text,
        '    readonly property string home: Quickshell.env("HOME")\n',
        '    readonly property string home: Quickshell.env("HOME")\n'
        '    readonly property string rustBin: page.home + "/.local/bin/lucid-rs"\n'
        '    property bool rustPickFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n',
        "CapturePage.rustProps",
    )
    text = replace_once(
        text,
        '        proc.command = ["python3", Qt.resolvedUrl("pickfile.py").toString().replace("file://", ""), "--directory", "--title", title, "--file", current];\n',
        '        proc.command = page.rustPickFallback ? ["python3", Qt.resolvedUrl("pickfile.py").toString().replace("file://", ""), "--directory", "--title", title, "--file", current] : [page.rustBin, "pickfile", "--directory", "--title", title, "--file", current];\n',
        "CapturePage.pickFolder",
    )
    return text


def patch_template_form(text: str) -> str:
    if '"pickfile"' in text:
        return text

    text = replace_once(
        text,
        '    property string name: ""\n',
        '    property string name: ""\n'
        '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
        '    property bool rustPickFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n',
        "TemplateForm.rustProps",
    )
    text = replace_once(
        text,
        '                picker.command = ["python3", Qt.resolvedUrl("pickfile.py").toString().replace("file://", ""), "--title", "Choose a template"];\n',
        '                picker.command = form.rustPickFallback ? ["python3", Qt.resolvedUrl("pickfile.py").toString().replace("file://", ""), "--title", "Choose a template"] : [form.rustBin, "pickfile", "--title", "Choose a template"];\n',
        "TemplateForm.pickerCmd",
    )
    return text


def patch_lens_window(text: str) -> str:
    if '"pickfile"' in text:
        return text

    text = replace_once(
        text,
        '    property string landOn: ""\n',
        '    property string landOn: ""\n'
        '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
        '    property bool rustPickFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n',
        "LensWindow.pickRustProps",
    )
    text = replace_once(
        text,
        '    Process {\n'
        '        id: picker\n'
        '\n'
        '        command: ["python3", Qt.resolvedUrl("../lucidprefs/pickfile.py").toString().replace("file://", ""), "--title", "Open a picture", "--filter", "Pictures=image/*", "--file", win.folder || win.app.home]\n',
        '    Process {\n'
        '        id: picker\n'
        '\n'
        '        command: win.rustPickFallback ? ["python3", Qt.resolvedUrl("../lucidprefs/pickfile.py").toString().replace("file://", ""), "--title", "Open a picture", "--filter", "Pictures=image/*", "--file", win.folder || win.app.home] : [win.rustBin, "pickfile", "--title", "Open a picture", "--filter", "Pictures=image/*", "--file", win.folder || win.app.home]\n',
        "LensWindow.pickerCmd",
    )
    return text


def patch_matugen_config(text: str) -> str:
    if 'lucid-rs" cosmic-theme' in text:
        return text

    old_hook = "post_hook = 'python3 ~/.config/lucid/cosmic-theme.py ~/.cache/matugen/cosmic-colors.json'\n"
    new_hook = (
        'post_hook = \'if [ "${LUCID_USE_PYTHON:-0}" != 1 ] && [ -x "$HOME/.local/bin/lucid-rs" ]; then '
        '"$HOME/.local/bin/lucid-rs" cosmic-theme "$HOME/.cache/matugen/cosmic-colors.json"; '
        'else python3 "$HOME/.config/lucid/cosmic-theme.py" "$HOME/.cache/matugen/cosmic-colors.json"; fi\'\n'
    )
    return replace_once(text, old_hook, new_hook, "matugen.cosmicHook")


def patch_pointer(text: str) -> str:
    if "/.local/bin/lucid-rs" in text:
        return text

    text = replace_once(
        text,
        '    readonly property string helper: Qt.resolvedUrl("lucidprefs/cursortheme.py").toString().replace("file://", "")\n',
        '    readonly property string helper: Qt.resolvedUrl("lucidprefs/cursortheme.py").toString().replace("file://", "")\n'
        '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
        '    property bool rustProbeFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
        '    property bool rustProbeOk: false\n',
        "Pointer.rustProps",
    )
    text = replace_once(
        text,
        '    Process {\n'
        '        id: probeProc\n\n'
        '        running: true\n'
        '        command: ["python3", root.helper, "probe"]\n\n'
        '        stdout: StdioCollector {\n'
        '            onStreamFinished: {\n'
        '                try {\n'
        '                    const r = JSON.parse(this.text.trim() || "{}");\n'
        '                    root.stamp = r.stamp || null;\n'
        '                    root.design = r.design || 0;\n'
        '                    root.live = r.live === true;\n'
        '                    root.shown = root.stamp ? root.stamp.colours : null;\n'
        '                } catch (e) {\n'
        '                    root.stamp = null;\n'
        '                }\n'
        '                root.probed = true;\n'
        '                root.sync();\n'
        '            }\n'
        '        }\n',
        '    Process {\n'
        '        id: probeProc\n\n'
        '        running: true\n'
        '        command: root.rustProbeFallback ? ["python3", root.helper, "probe"] : [root.rustBin, "cursortheme-probe"]\n'
        '        onStarted: root.rustProbeOk = false\n'
        '        onExited: (code) => {\n'
        '            if (!root.rustProbeFallback && !root.rustProbeOk && code !== 0 && !probeProc.running) {\n'
        '                root.rustProbeFallback = true;\n'
        '                probeProc.running = true;\n'
        '            }\n'
        '        }\n\n'
        '        stdout: StdioCollector {\n'
        '            onStreamFinished: {\n'
        '                if (!root.rustProbeFallback && this.text.trim() === "")\n'
        '                    return ;\n\n'
        '                try {\n'
        '                    const r = JSON.parse(this.text.trim() || "{}");\n'
        '                    root.stamp = r.stamp || null;\n'
        '                    root.design = r.design || 0;\n'
        '                    root.live = r.live === true;\n'
        '                    root.shown = root.stamp ? root.stamp.colours : null;\n'
        '                    root.rustProbeOk = true;\n'
        '                } catch (e) {\n'
        '                    if (!root.rustProbeFallback)\n'
        '                        return ;\n\n'
        '                    root.stamp = null;\n'
        '                }\n'
        '                root.probed = true;\n'
        '                root.sync();\n'
        '            }\n'
        '        }\n',
        "Pointer.probeProc",
    )
    return text


def patch_i18n(text: str) -> str:
    if "/.local/bin/lucid-rs" in text:
        return text

    text = replace_once(
        text,
        '    readonly property string userDir: Quickshell.env("HOME") + "/.config/lucid/i18n"\n',
        '    readonly property string userDir: Quickshell.env("HOME") + "/.config/lucid/i18n"\n'
        '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
        '    property bool rustScanFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
        '    property bool rustScanOk: false\n',
        "I18n.rustProps",
    )
    text = replace_once(
        text,
        '    Process {\n'
        '        id: scan\n\n'
        '        running: true\n'
        '        command: ["python3", "-c", "import json,glob,os,sys\\nout={}\\nfor d in sys.argv[1:]:\\n    for f in sorted(glob.glob(os.path.join(d,\'*.json\'))):\\n        try: m=json.load(open(f,encoding=\'utf-8\')).get(\'_meta\',{})\\n        except Exception: continue\\n        c=os.path.basename(f)[:-5]\\n        out[c]={\'code\':c,\'name\':m.get(\'name\',c),\'locale\':m.get(\'locale\',c),\'path\':f,\'user\':d==sys.argv[2]}\\nprint(json.dumps(sorted(out.values(),key=lambda x:x[\'code\'])))", Quickshell.shellPath("i18n"), root.userDir]\n\n'
        '        stdout: StdioCollector {\n'
        '            onStreamFinished: {\n'
        '                try {\n'
        '                    root.catalogues = JSON.parse(this.text);\n'
        '                } catch (e) {\n'
        '                    console.warn("i18n: could not list the catalogues: " + e);\n'
        '                }\n'
        '            }\n'
        '        }\n',
        '    Process {\n'
        '        id: scan\n\n'
        '        running: true\n'
        '        command: root.rustScanFallback ? ["python3", "-c", "import json,glob,os,sys\\nout={}\\nfor d in sys.argv[1:]:\\n    for f in sorted(glob.glob(os.path.join(d,\'*.json\'))):\\n        try: m=json.load(open(f,encoding=\'utf-8\')).get(\'_meta\',{})\\n        except Exception: continue\\n        c=os.path.basename(f)[:-5]\\n        out[c]={\'code\':c,\'name\':m.get(\'name\',c),\'locale\':m.get(\'locale\',c),\'path\':f,\'user\':d==sys.argv[2]}\\nprint(json.dumps(sorted(out.values(),key=lambda x:x[\'code\'])))", Quickshell.shellPath("i18n"), root.userDir] : [root.rustBin, "i18n-list", Quickshell.shellPath("i18n"), root.userDir]\n'
        '        onStarted: root.rustScanOk = false\n'
        '        onExited: (code) => {\n'
        '            if (!root.rustScanFallback && !root.rustScanOk && code !== 0 && !scan.running) {\n'
        '                root.rustScanFallback = true;\n'
        '                scan.running = true;\n'
        '            }\n'
        '        }\n\n'
        '        stdout: StdioCollector {\n'
        '            onStreamFinished: {\n'
        '                if (!root.rustScanFallback && this.text.trim() === "")\n'
        '                    return ;\n\n'
        '                try {\n'
        '                    root.catalogues = JSON.parse(this.text);\n'
        '                    root.rustScanOk = true;\n'
        '                } catch (e) {\n'
        '                    if (!root.rustScanFallback)\n'
        '                        return ;\n\n'
        '                    console.warn("i18n: could not list the catalogues: " + e);\n'
        '                }\n'
        '            }\n'
        '        }\n',
        "I18n.scanProc",
    )
    return text


def patch_keyboard(text: str) -> str:
    if "/.local/bin/lucid-rs" not in text:
        text = replace_once(
            text,
            '    readonly property string keymapHelper: Qt.resolvedUrl("keymap.py").toString().replace("file://", "")\n',
            '    readonly property string keymapHelper: Qt.resolvedUrl("keymap.py").toString().replace("file://", "")\n'
            '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
            '    property var lastKeymapArgs: []\n'
            '    property bool rustKeymapFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
            '    property bool rustKeymapOk: false\n',
            "Keyboard.rustProps",
        )
        text = replace_once(
            text,
            '                kbWindow.keymapArgs = JSON.stringify(args);\n'
            '                keymapProc.command = ["python3", kbWindow.keymapHelper].concat(args);\n'
            '                keymapProc.running = true;\n',
            '                kbWindow.keymapArgs = JSON.stringify(args);\n'
            '                kbWindow.lastKeymapArgs = args;\n'
            '                keymapProc.command = kbWindow.rustKeymapFallback ? ["python3", kbWindow.keymapHelper].concat(args) : [kbWindow.rustBin, "keymap"].concat(args);\n'
            '                keymapProc.running = true;\n',
            "Keyboard.keymapCmd",
        )
        text = replace_once(
            text,
            '    Process {\n'
            '        id: keymapProc\n\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                try {\n'
            '                    kbWindow.layouts = JSON.parse(this.text).layouts || [];\n'
            '                } catch (e) {\n'
            '                    kbWindow.layouts = [];\n'
            '                }\n'
            '            }\n'
            '        }\n',
            '    Process {\n'
            '        id: keymapProc\n\n'
            '        onStarted: kbWindow.rustKeymapOk = false\n'
            '        onExited: (code) => {\n'
            '            if (!kbWindow.rustKeymapFallback && !kbWindow.rustKeymapOk && code !== 0 && !keymapProc.running) {\n'
            '                kbWindow.rustKeymapFallback = true;\n'
            '                keymapProc.command = ["python3", kbWindow.keymapHelper].concat(kbWindow.lastKeymapArgs);\n'
            '                keymapProc.running = true;\n'
            '            }\n'
            '        }\n\n'
            '        stdout: StdioCollector {\n'
            '            onStreamFinished: {\n'
            '                if (!kbWindow.rustKeymapFallback && this.text.trim() === "")\n'
            '                    return ;\n\n'
            '                try {\n'
            '                    kbWindow.layouts = JSON.parse(this.text).layouts || [];\n'
            '                    kbWindow.rustKeymapOk = true;\n'
            '                } catch (e) {\n'
            '                    if (!kbWindow.rustKeymapFallback)\n'
            '                        return ;\n\n'
            '                    kbWindow.layouts = [];\n'
            '                }\n'
            '            }\n'
            '        }\n',
            "Keyboard.keymapProc",
        )

    if "id: faceLoader" not in text:
        text = replace_once(
            text,
            "    function clampX(v) {\n"
            "        return Math.max(0, Math.min(Math.max(0, kbWindow.width - face.width), v));\n"
            "    }\n\n"
            "    function clampY(v) {\n"
            "        return Math.max(0, Math.min(Math.max(0, kbWindow.height - face.height), v));\n"
            "    }\n",
            "    function clampX(v) {\n"
            "        const fw = faceLoader.item ? faceLoader.item.width : 0;\n"
            "        return Math.max(0, Math.min(Math.max(0, kbWindow.width - fw), v));\n"
            "    }\n\n"
            "    function clampY(v) {\n"
            "        const fh = faceLoader.item ? faceLoader.item.height : 0;\n"
            "        return Math.max(0, Math.min(Math.max(0, kbWindow.height - fh), v));\n"
            "    }\n",
            "Keyboard.clampGuards",
        )
        text = replace_once(
            text,
            "    function show() {\n"
            "        if (ToplevelManager.activeToplevel)\n",
            "    function show() {\n"
            "        faceUnloadTimer.stop();\n"
            "        faceLoader.active = true;\n"
            "        if (ToplevelManager.activeToplevel)\n",
            "Keyboard.showLoad",
        )
        text = replace_once(
            text,
            "    onOpenChanged: {\n"
            "        if (kbWindow.open) {\n"
            "            kbWindow.rendered = true;\n"
            "            hideTimer.stop();\n"
            "        } else {\n"
            "            kbWindow.clearMods();\n"
            "            hideTimer.restart();\n"
            "        }\n"
            "    }\n\n"
            "    Timer {\n"
            "        id: hideTimer\n\n"
            "        interval: Theme.durExit + 60\n"
            "        onTriggered: kbWindow.rendered = false\n"
            "    }\n",
            "    onOpenChanged: {\n"
            "        if (kbWindow.open) {\n"
            "            faceUnloadTimer.stop();\n"
            "            faceLoader.active = true;\n"
            "            kbWindow.rendered = true;\n"
            "            hideTimer.stop();\n"
            "        } else {\n"
            "            kbWindow.clearMods();\n"
            "            hideTimer.restart();\n"
            "        }\n"
            "    }\n\n"
            "    Timer {\n"
            "        id: hideTimer\n\n"
            "        interval: Theme.durExit + 60\n"
            "        onTriggered: {\n"
            "            kbWindow.rendered = false;\n"
            "            if (!kbWindow.open)\n"
            "                faceUnloadTimer.restart();\n"
            "        }\n"
            "    }\n\n"
            "    Timer {\n"
            "        id: faceUnloadTimer\n\n"
            "        interval: 1500\n"
            "        onTriggered: {\n"
            "            if (!kbWindow.open && !kbWindow.rendered)\n"
            "                faceLoader.active = false;\n"
            "        }\n"
            "    }\n",
            "Keyboard.unloadTimer",
        )

        face_anchor = "    KeyboardFace {\n        id: face\n"
        mask_anchor = "\n    // only the panel takes clicks."
        idx = text.find(face_anchor)
        end_idx = text.find(mask_anchor, idx)
        if idx < 0 or end_idx <= idx:
            raise PatchError("Keyboard.faceLoader: missing KeyboardFace block")
        face_block = text[idx:end_idx]
        reindented = "\n".join(("            " + ln) if ln else "" for ln in face_block.splitlines())
        loader_wrap = (
            "    Loader {\n"
            "        id: faceLoader\n\n"
            "        active: false\n"
            "        asynchronous: false\n\n"
            "        sourceComponent: Component {\n"
            f"{reindented}\n"
            "        }\n"
            "    }\n"
        )
        text = text[:idx] + loader_wrap + text[end_idx:]

        text = replace_once(
            text,
            "    mask: Region {\n"
            "        x: Math.floor(face.x)\n"
            "        y: Math.floor(face.y)\n"
            "        width: Math.ceil(face.width)\n"
            "        height: Math.ceil(face.height)\n"
            "        radius: Theme.radiusXl\n"
            "    }\n\n"
            "    // the blur cannot fade with the panel, so it is tied to open, not rendered\n"
            "    BackgroundEffect.blurRegion: (Theme.blurAmount > 0 && kbWindow.open) ? panelBlurRegion : null\n\n"
            "    Region {\n"
            "        id: panelBlurRegion\n\n"
            "        x: Math.ceil(face.x - 0.002)\n"
            "        y: Math.ceil(face.y - 0.002)\n"
            "        width: Math.max(0, Math.floor(face.x + face.width + 0.002) - Math.ceil(face.x - 0.002))\n"
            "        height: Math.max(0, Math.floor(face.y + face.height + 0.002) - Math.ceil(face.y - 0.002))\n"
            "        radius: Theme.radiusXl\n"
            "    }\n",
            "    mask: Region {\n"
            "        readonly property var _f: faceLoader.item\n\n"
            "        x: _f ? Math.floor(_f.x) : 0\n"
            "        y: _f ? Math.floor(_f.y) : 0\n"
            "        width: _f ? Math.ceil(_f.width) : 0\n"
            "        height: _f ? Math.ceil(_f.height) : 0\n"
            "        radius: Theme.radiusXl\n"
            "    }\n\n"
            "    // the blur cannot fade with the panel, so it is tied to open, not rendered\n"
            "    BackgroundEffect.blurRegion: (Theme.blurAmount > 0 && kbWindow.open && !!faceLoader.item) ? panelBlurRegion : null\n\n"
            "    Region {\n"
            "        id: panelBlurRegion\n\n"
            "        readonly property var _f: faceLoader.item\n"
            "        readonly property real fx: _f ? _f.x : 0\n"
            "        readonly property real fy: _f ? _f.y : 0\n"
            "        readonly property real fw: _f ? _f.width : 0\n"
            "        readonly property real fh: _f ? _f.height : 0\n\n"
            "        x: _f ? Math.ceil(fx - 0.002) : 0\n"
            "        y: _f ? Math.ceil(fy - 0.002) : 0\n"
            "        width: _f ? Math.max(0, Math.floor(fx + fw + 0.002) - Math.ceil(fx - 0.002)) : 0\n"
            "        height: _f ? Math.max(0, Math.floor(fy + fh + 0.002) - Math.ceil(fy - 0.002)) : 0\n"
            "        radius: Theme.radiusXl\n"
            "    }\n",
            "Keyboard.regionGuards",
        )
    if "kbWindow.width - face.width" in text:
        text = replace_once(
            text,
            "    readonly property real panelX: kbWindow.clampX(kbWindow.liveX >= 0 ? kbWindow.liveX : (st.panelX >= 0 ? st.panelX : (kbWindow.width - face.width) / 2))\n"
            "    readonly property real panelY: kbWindow.clampY(kbWindow.liveY >= 0 ? kbWindow.liveY : (st.panelY >= 0 ? st.panelY : kbWindow.height - face.height - 116))\n",
            "    readonly property real panelX: kbWindow.clampX(kbWindow.liveX >= 0 ? kbWindow.liveX : (st.panelX >= 0 ? st.panelX : (kbWindow.width - (faceLoader.item ? faceLoader.item.width : 0)) / 2))\n"
            "    readonly property real panelY: kbWindow.clampY(kbWindow.liveY >= 0 ? kbWindow.liveY : (st.panelY >= 0 ? st.panelY : kbWindow.height - (faceLoader.item ? faceLoader.item.height : 0) - 116))\n",
            "Keyboard.panelPosGuards",
        )
    return text


def patch_shot_engine(text: str) -> str:
    old_cut = '    readonly property string cutScript: "src=\\"$1\\"; dir=\\"$2\\"; base=\\"$3\\"; geom=\\"$4\\"; r=\\"$5\\"; mx=\\"$6\\"; my=\\"$7\\"; " + engine.imSetup + engine.pickName + "if [ \\"$r\\" -gt 0 ]; then $IM \\"$src\\" -crop \\"$geom\\" +repage " + engine.roundCut + engine.level + "\\"$f\\" || exit 1; " + "else $IM \\"$src\\" -crop \\"$geom\\" +repage" + engine.level + "\\"$f\\" || exit 1; fi; " + "wl-copy --type image/png < \\"$f\\" >/dev/null 2>&1; echo \\"$f\\""\n'
    new_cut = '    readonly property string cutScript: "src=\\"$1\\"; dir=\\"$2\\"; base=\\"$3\\"; geom=\\"$4\\"; r=\\"$5\\"; mx=\\"$6\\"; my=\\"$7\\"; rs=\\"$HOME/.local/bin/lucid-rs\\"; " + "if [ \\"${LUCID_USE_PYTHON:-0}\\" != \\"1\\" ] && [ -x \\"$rs\\" ]; then \\"$rs\\" shot-cut \\"$src\\" \\"$dir\\" \\"$base\\" \\"$geom\\" \\"$r\\" 2>/dev/null && exit 0; fi; " + engine.imSetup + engine.pickName + "if [ \\"$r\\" -gt 0 ]; then $IM \\"$src\\" -crop \\"$geom\\" +repage " + engine.roundCut + engine.level + "\\"$f\\" || exit 1; " + "else $IM \\"$src\\" -crop \\"$geom\\" +repage" + engine.level + "\\"$f\\" || exit 1; fi; " + "wl-copy --type image/png < \\"$f\\" >/dev/null 2>&1; echo \\"$f\\""\n'

    old_adopt = '    readonly property string adoptScript: "src=\\"$1\\"; dir=\\"$2\\"; base=\\"$3\\"; " + engine.imSetup + engine.pickName + "$IM \\"$src\\"" + engine.level + "\\"$f\\" || exit 1; rm -f \\"$src\\"; " + "wl-copy --type image/png < \\"$f\\" >/dev/null 2>&1; echo \\"$f\\""\n'
    new_adopt = '    readonly property string adoptScript: "src=\\"$1\\"; dir=\\"$2\\"; base=\\"$3\\"; rs=\\"$HOME/.local/bin/lucid-rs\\"; " + "if [ \\"${LUCID_USE_PYTHON:-0}\\" != \\"1\\" ] && [ -x \\"$rs\\" ]; then \\"$rs\\" shot-adopt \\"$src\\" \\"$dir\\" \\"$base\\" 2>/dev/null && exit 0; fi; " + engine.imSetup + engine.pickName + "$IM \\"$src\\"" + engine.level + "\\"$f\\" || exit 1; rm -f \\"$src\\"; " + "wl-copy --type image/png < \\"$f\\" >/dev/null 2>&1; echo \\"$f\\""\n'

    old_live = '    readonly property string liveScript: "out=\\"$1\\"; dir=\\"$2\\"; base=\\"$3\\"; geom=\\"$4\\"; r=\\"$5\\"; addr=\\"$6\\"; " + engine.imSetup + engine.pickName + "if [ -n \\"$addr\\" ]; then g=$(hyprctl -j clients 2>/dev/null | jq -r --arg a \\"$addr\\" \'.[] | select(.address == $a) | \\"\\\\(.at[0]),\\\\(.at[1]) \\\\(.size[0])x\\\\(.size[1])\\"\' | head -1); [ -n \\"$g\\" ] && geom=\\"$g\\"; fi; " + "if [ -n \\"$geom\\" ]; then grim -l 3 -g \\"$geom\\" \\"$f\\" || exit 1; elif [ -n \\"$out\\" ]; then grim -l 3 -o \\"$out\\" \\"$f\\" || exit 1; else grim -l 3 \\"$f\\" || exit 1; fi; " + "set -- $($ID -format \'%w %h\' \\"$f\\"); w=$1; h=$2; " + "if [ \\"$r\\" -gt 0 ] && [ -n \\"$w\\" ]; then mx=$((w - 1)); my=$((h - 1)); $IM \\"$f\\" " + engine.roundCut + engine.level + "\\"$f\\"; fi; " + "wl-copy --type image/png < \\"$f\\" >/dev/null 2>&1; printf \'%s\\\\t%s\\\\t%s\\\\n\' \\"$f\\" \\"$w\\" \\"$h\\""\n'
    new_live = '    readonly property string liveScript: "out=\\"$1\\"; dir=\\"$2\\"; base=\\"$3\\"; geom=\\"$4\\"; r=\\"$5\\"; addr=\\"$6\\"; rs=\\"$HOME/.local/bin/lucid-rs\\"; " + "if [ \\"${LUCID_USE_PYTHON:-0}\\" != \\"1\\" ] && [ -x \\"$rs\\" ]; then \\"$rs\\" shot-live \\"$out\\" \\"$dir\\" \\"$base\\" \\"$geom\\" \\"$r\\" \\"$addr\\" 2>/dev/null && exit 0; fi; " + engine.imSetup + engine.pickName + "if [ -n \\"$addr\\" ]; then g=$(hyprctl -j clients 2>/dev/null | jq -r --arg a \\"$addr\\" \'.[] | select(.address == $a) | \\"\\\\(.at[0]),\\\\(.at[1]) \\\\(.size[0])x\\\\(.size[1])\\"\' | head -1); [ -n \\"$g\\" ] && geom=\\"$g\\"; fi; " + "if [ -n \\"$geom\\" ]; then grim -l 3 -g \\"$geom\\" \\"$f\\" || exit 1; elif [ -n \\"$out\\" ]; then grim -l 3 -o \\"$out\\" \\"$f\\" || exit 1; else grim -l 3 \\"$f\\" || exit 1; fi; " + "set -- $($ID -format \'%w %h\' \\"$f\\"); w=$1; h=$2; " + "if [ \\"$r\\" -gt 0 ] && [ -n \\"$w\\" ]; then mx=$((w - 1)); my=$((h - 1)); $IM \\"$f\\" " + engine.roundCut + engine.level + "\\"$f\\"; fi; " + "wl-copy --type image/png < \\"$f\\" >/dev/null 2>&1; printf \'%s\\\\t%s\\\\t%s\\\\n\' \\"$f\\" \\"$w\\" \\"$h\\""\n'

    old_read_prefix = '    readonly property string readScript: "dir=\\"$1\\"; src=\\"$2\\"; geom=\\"$3\\"; out=\\"$4\\"; reader=\\"$5\\"; lang=\\"$6\\"; " + "command -v tesseract >/dev/null 2>&1 || { echo notool; exit 0; }; " + engine.imSetup + "mkdir -p \\"$dir\\" && rm -f \\"$dir\\"/a.txt \\"$dir\\"/b.txt; shot=\\"$dir/shot.png\\"; up=\\"$dir/up.png\\"; inv=\\"$dir/inv.png\\"; " + "if [ -n \\"$src\\" ]; then if [ -n \\"$geom\\" ]; then $IM \\"$src\\" -crop \\"$geom\\" +repage \\"$shot\\"; else $IM \\"$src\\" \\"$shot\\"; fi; " + "elif [ -n \\"$geom\\" ]; then grim -g \\"$geom\\" \\"$shot\\"; elif [ -n \\"$out\\" ]; then grim -o \\"$out\\" \\"$shot\\"; else grim \\"$shot\\"; fi || { echo fail; exit 0; }; " + "w=$($ID -format %w \\"$shot\\" 2>/dev/null); grow=\'\'; [ \\"${w:-0}\\" -lt 1200 ] && grow=\'-resize 300%\'; " + "$IM \\"$shot\\" -alpha remove -colorspace gray $grow -sharpen 0x1 -normalize \\"$up\\" && $IM \\"$up\\" -negate \\"$inv\\"; "'
    new_read_prefix = '    readonly property string readScript: "dir=\\"$1\\"; src=\\"$2\\"; geom=\\"$3\\"; out=\\"$4\\"; reader=\\"$5\\"; lang=\\"$6\\"; " + "command -v tesseract >/dev/null 2>&1 || { echo notool; exit 0; }; " + engine.imSetup + "mkdir -p \\"$dir\\" && rm -f \\"$dir\\"/a.txt \\"$dir\\"/b.txt \\"$dir\\"/shot.png \\"$dir\\"/up.png \\"$dir\\"/inv.png; shot=\\"$dir/shot.png\\"; up=\\"$dir/up.png\\"; inv=\\"$dir/inv.png\\"; rs=\\"$HOME/.local/bin/lucid-rs\\"; prep_ok=0; " + "if [ \\"${LUCID_USE_PYTHON:-0}\\" != \\"1\\" ] && [ -x \\"$rs\\" ]; then " + "if [ -n \\"$src\\" ]; then \\"$rs\\" ocr-prep \\"$src\\" \\"$geom\\" \\"$shot\\" \\"$up\\" \\"$inv\\" >/dev/null 2>&1 && prep_ok=1; " + "else if [ -n \\"$geom\\" ]; then grim -g \\"$geom\\" \\"$shot\\"; elif [ -n \\"$out\\" ]; then grim -o \\"$out\\" \\"$shot\\"; else grim \\"$shot\\"; fi || { echo fail; exit 0; }; \\"$rs\\" ocr-prep \\"$shot\\" \\"\\" \\"$shot\\" \\"$up\\" \\"$inv\\" >/dev/null 2>&1 && prep_ok=1; fi; fi; " + "if [ \\"$prep_ok\\" != \\"1\\" ]; then " + "if [ -n \\"$src\\" ]; then if [ -n \\"$geom\\" ]; then $IM \\"$src\\" -crop \\"$geom\\" +repage \\"$shot\\"; else $IM \\"$src\\" \\"$shot\\"; fi; " + "elif [ ! -f \\"$shot\\" ]; then if [ -n \\"$geom\\" ]; then grim -g \\"$geom\\" \\"$shot\\"; elif [ -n \\"$out\\" ]; then grim -o \\"$out\\" \\"$shot\\"; else grim \\"$shot\\"; fi; fi || { echo fail; exit 0; }; " + "w=$($ID -format %w \\"$shot\\" 2>/dev/null); grow=\'\'; [ \\"${w:-0}\\" -lt 1200 ] && grow=\'-resize 300%\'; " + "$IM \\"$shot\\" -alpha remove -colorspace gray $grow -sharpen 0x1 -normalize \\"$up\\" && $IM \\"$up\\" -negate \\"$inv\\"; fi; "'

    if new_cut in text:
        text = replace_once(text, new_cut, old_cut, "ShotEngine.cutScriptNormalize")
    if new_adopt in text:
        text = replace_once(text, new_adopt, old_adopt, "ShotEngine.adoptScriptNormalize")
    if new_live in text:
        text = replace_once(text, new_live, old_live, "ShotEngine.liveScriptNormalize")
    if new_read_prefix not in text:
        text = replace_once(text, old_read_prefix, new_read_prefix, "ShotEngine.readScript")

    if "property bool rustFallback:" not in text:
        text = replace_once(
            text,
            '    readonly property string home: Quickshell.env("HOME")\n'
            '    readonly property string runDir: (Quickshell.env("XDG_RUNTIME_DIR") || "/tmp") + "/lucid-shot"\n',
            '    readonly property string home: Quickshell.env("HOME")\n'
            '    readonly property string rustBin: engine.home + "/.local/bin/lucid-rs"\n'
            '    property bool rustFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
            '    readonly property string runDir: (Quickshell.env("XDG_RUNTIME_DIR") || "/tmp") + "/lucid-shot"\n',
            "ShotEngine.rustProps",
        )
        text = replace_once(
            text,
            "        const save = o.save !== undefined ? o.save : Prefs.shotSaveFile;\n"
            '        engine.run(["sh", "-c", engine.cutScript, "sh", src, save ? engine.shotDir : engine.copyDir, o.base || engine.baseName(), geom, String(r), String(pw - 1), String(ph - 1)], (code, out) => {\n'
            "            const f = out.trim();\n"
            '            if (code !== 0 || f === "") {\n'
            '                engine.failed(id, I18n.tr("The capture could not be saved"));\n'
            "                return ;\n"
            "            }\n"
            "            engine.landed({\n"
            '                "id": id,\n'
            '                "kind": "image",\n'
            '                "file": f,\n'
            '                "w": pw,\n'
            '                "h": ph,\n'
            '                "temp": !save,\n'
            '                "screen": o.screen || "",\n'
            '                "owner": o.owner || ""\n'
            "            });\n"
            "        });\n",
            "        const save = o.save !== undefined ? o.save : Prefs.shotSaveFile;\n"
            "        const dir = save ? engine.shotDir : engine.copyDir;\n"
            "        const base = o.base || engine.baseName();\n"
            '        const fb = ["sh", "-c", engine.cutScript, "sh", src, dir, base, geom, String(r), String(pw - 1), String(ph - 1)];\n'
            '        const cmd = engine.rustFallback ? fb : [engine.rustBin, "shot-cut", src, dir, base, geom, String(r)];\n'
            "        engine.run(cmd, (code, out) => {\n"
            "            const f = out.trim();\n"
            '            if (code !== 0 || f === "") {\n'
            '                engine.failed(id, I18n.tr("The capture could not be saved"));\n'
            "                return ;\n"
            "            }\n"
            "            engine.landed({\n"
            '                "id": id,\n'
            '                "kind": "image",\n'
            '                "file": f,\n'
            '                "w": pw,\n'
            '                "h": ph,\n'
            '                "temp": !save,\n'
            '                "screen": o.screen || "",\n'
            '                "owner": o.owner || ""\n'
            "            });\n"
            "        }, engine.rustFallback ? null : fb);\n",
            "ShotEngine.cropDirect",
        )
        text = replace_once(
            text,
            "        const save = o.save !== undefined ? o.save : Prefs.shotSaveFile;\n"
            '        engine.run(["sh", "-c", engine.adoptScript, "sh", grabbed, save ? (o.dir || engine.shotDir) : engine.copyDir, o.base || engine.baseName()], (code, out) => {\n'
            "            const f = out.trim();\n"
            '            if (code !== 0 || f === "") {\n'
            '                engine.failed(id, I18n.tr("The capture could not be saved"));\n'
            "                return ;\n"
            "            }\n"
            "            engine.landed({\n"
            '                "id": id,\n'
            '                "kind": "image",\n'
            '                "file": f,\n'
            '                "w": w,\n'
            '                "h": h,\n'
            '                "temp": !save,\n'
            '                "screen": o.screen || "",\n'
            '                "edited": true,\n'
            '                "owner": o.owner || ""\n'
            "            });\n"
            "        });\n",
            "        const save = o.save !== undefined ? o.save : Prefs.shotSaveFile;\n"
            "        const dir = save ? (o.dir || engine.shotDir) : engine.copyDir;\n"
            "        const base = o.base || engine.baseName();\n"
            '        const fb = ["sh", "-c", engine.adoptScript, "sh", grabbed, dir, base];\n'
            '        const cmd = engine.rustFallback ? fb : [engine.rustBin, "shot-adopt", grabbed, dir, base];\n'
            "        engine.run(cmd, (code, out) => {\n"
            "            const f = out.trim();\n"
            '            if (code !== 0 || f === "") {\n'
            '                engine.failed(id, I18n.tr("The capture could not be saved"));\n'
            "                return ;\n"
            "            }\n"
            "            engine.landed({\n"
            '                "id": id,\n'
            '                "kind": "image",\n'
            '                "file": f,\n'
            '                "w": w,\n'
            '                "h": h,\n'
            '                "temp": !save,\n'
            '                "screen": o.screen || "",\n'
            '                "edited": true,\n'
            '                "owner": o.owner || ""\n'
            "            });\n"
            "        }, engine.rustFallback ? null : fb);\n",
            "ShotEngine.adoptDirect",
        )
        text = replace_once(
            text,
            "        engine.whenClear(() => {\n"
            '            engine.run(["sh", "-c", engine.liveScript, "sh", out, save ? engine.shotDir : engine.copyDir, engine.baseName(), geom || "", String(o.round > 0 ? Math.round(o.round) : 0), o.address || ""], (code, text) => {\n'
            '                const f = text.trim().split("\\t");\n'
            "                if (code !== 0 || f.length < 3) {\n"
            '                    engine.failed(id, I18n.tr("The screen could not be captured"));\n'
            "                    return ;\n"
            "                }\n"
            "                engine.landed({\n"
            '                    "id": id,\n'
            '                    "kind": "image",\n'
            '                    "file": f[0],\n'
            '                    "w": parseInt(f[1]) || 0,\n'
            '                    "h": parseInt(f[2]) || 0,\n'
            '                    "temp": !save,\n'
            '                    "screen": out,\n'
            '                    "owner": o.owner || ""\n'
            "                });\n"
            "            });\n"
            "        });\n",
            "        engine.whenClear(() => {\n"
            "            const dir = save ? engine.shotDir : engine.copyDir;\n"
            "            const base = engine.baseName();\n"
            "            const r = String(o.round > 0 ? Math.round(o.round) : 0);\n"
            '            const addr = o.address || "";\n'
            '            const fb = ["sh", "-c", engine.liveScript, "sh", out, dir, base, geom || "", r, addr];\n'
            '            const cmd = engine.rustFallback ? fb : [engine.rustBin, "shot-live", out, dir, base, geom || "", r, addr];\n'
            "            engine.run(cmd, (code, text) => {\n"
            '                const f = text.trim().split("\\t");\n'
            "                if (code !== 0 || f.length < 3) {\n"
            '                    engine.failed(id, I18n.tr("The screen could not be captured"));\n'
            "                    return ;\n"
            "                }\n"
            "                engine.landed({\n"
            '                    "id": id,\n'
            '                    "kind": "image",\n'
            '                    "file": f[0],\n'
            '                    "w": parseInt(f[1]) || 0,\n'
            '                    "h": parseInt(f[2]) || 0,\n'
            '                    "temp": !save,\n'
            '                    "screen": out,\n'
            '                    "owner": o.owner || ""\n'
            "                });\n"
            "            }, engine.rustFallback ? null : fb);\n"
            "        });\n",
            "ShotEngine.liveDirect",
        )
        text = replace_once(
            text,
            "    function run(command, done) {\n"
            "        engine._jobs = engine._jobs.concat([{\n"
            '            "command": command,\n'
            '            "done": done\n'
            "        }]);\n",
            "    function run(command, done, fallback) {\n"
            "        engine._jobs = engine._jobs.concat([{\n"
            '            "command": command,\n'
            '            "fallback": fallback || null,\n'
            '            "done": done\n'
            "        }]);\n",
            "ShotEngine.runFallbackArg",
        )
        text = replace_once(
            text,
            "        function settle() {\n"
            "            if (!job.drained || !job.ended)\n"
            "                return ;\n\n"
            "            const j = job.current;\n"
            "            job.current = null;\n"
            "            job.drained = false;\n"
            "            job.ended = false;\n"
            "            if (j && j.done)\n"
            "                j.done(job.code, jobOut.text);\n\n"
            "            Qt.callLater(engine._next);\n"
            "        }\n",
            "        function settle() {\n"
            "            if (!job.drained || !job.ended)\n"
            "                return ;\n\n"
            "            const j = job.current;\n"
            "            if (j && j.fallback && job.code !== 0) {\n"
            "                engine.rustFallback = true;\n"
            "                engine._jobs = [{\n"
            '                    "command": j.fallback,\n'
            '                    "fallback": null,\n'
            '                    "done": j.done\n'
            "                }].concat(engine._jobs);\n"
            "                job.current = null;\n"
            "                job.drained = false;\n"
            "                job.ended = false;\n"
            "                Qt.callLater(engine._next);\n"
            "                return ;\n"
            "            }\n"
            "            job.current = null;\n"
            "            job.drained = false;\n"
            "            job.ended = false;\n"
            "            if (j && j.done)\n"
            "                j.done(job.code, jobOut.text);\n\n"
            "            Qt.callLater(engine._next);\n"
            "        }\n",
            "ShotEngine.jobSettleFallback",
        )
    return text


def ensure_custom_files(qs_dir: Path, check_only: bool, dry_run: bool) -> list[str]:
    changed: list[str] = []
    for rel, mode in CUSTOM_FILES:
        src = SCRIPT_DIR / rel
        if not src.is_file():
            raise PatchError(f"missing custom source file: {src}")
        dst = qs_dir / rel
        src_data = src.read_bytes()
        needs_write = (not dst.is_file()) or (dst.read_bytes() != src_data)
        needs_chmod = dst.is_file() and ((dst.stat().st_mode & 0o777) != mode)
        if not needs_write and not needs_chmod:
            continue
        changed.append(rel)
        if check_only or dry_run:
            continue
        dst.parent.mkdir(parents=True, exist_ok=True)
        fd, tmp_name = tempfile.mkstemp(prefix=".custom-", dir=str(dst.parent))
        tmp_path = Path(tmp_name)
        try:
            with os.fdopen(fd, "wb") as f:
                f.write(src_data)
            os.chmod(tmp_path, mode)
            os.replace(tmp_path, dst)
        except BaseException:
            tmp_path.unlink(missing_ok=True)
            raise
    return changed


def patch_audio(text: str) -> str:
    if "/.local/bin/lucid-rs" in text:
        return text

    text = replace_once(
        text,
        "    property var streamRoutes: ({})\n",
        "    property var streamRoutes: ({})\n"
        '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
        '    property bool rustMonitorFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
        '    property bool rustSnapshotFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
        "    property bool rustSnapshotOk: false\n",
        "Audio.rustProps",
    )
    text = replace_once(
        text,
        "    Process {\n"
        "        id: infoProc\n\n"
        '        command: ["sh", "-c", "for k in cards sinks sources sink-inputs source-outputs; do printf \'\\\\n@%s@\\\\n\' \\"$k\\"; pactl -f json list $k 2>/dev/null; done; printf \'\\\\n@metadata@\\\\n\'; pw-metadata -n default 2>/dev/null"]\n\n'
        "        stdout: StdioCollector {\n"
        "            onStreamFinished: root.absorb(this.text)\n"
        "        }\n\n"
        "    }\n",
        "    Process {\n"
        "        id: infoProc\n\n"
        '        command: root.rustSnapshotFallback ? ["sh", "-c", "for k in cards sinks sources sink-inputs source-outputs; do printf \'\\\\n@%s@\\\\n\' \\"$k\\"; pactl -f json list $k 2>/dev/null; done; printf \'\\\\n@metadata@\\\\n\'; pw-metadata -n default 2>/dev/null"] : [root.rustBin, "audio-snapshot"]\n'
        "        onStarted: root.rustSnapshotOk = false\n"
        "        onExited: (code) => {\n"
        "            if (!root.rustSnapshotFallback && !root.rustSnapshotOk && code !== 0 && !infoProc.running) {\n"
        "                root.rustSnapshotFallback = true;\n"
        "                infoProc.running = true;\n"
        "            }\n"
        "        }\n\n"
        "        stdout: StdioCollector {\n"
        "            onStreamFinished: {\n"
        '                if (!root.rustSnapshotFallback && this.text.indexOf("@cards@") < 0)\n'
        "                    return ;\n\n"
        "                root.rustSnapshotOk = true;\n"
        "                root.absorb(this.text);\n"
        "            }\n"
        "        }\n\n"
        "    }\n",
        "Audio.infoProc",
    )
    text = replace_once(
        text,
        "    Process {\n"
        "        id: monitor\n\n"
        "        running: true\n"
        '        command: ["pactl", "subscribe"]\n'
        "        // pipewire-pulse going down takes the subscription with it; come back\n"
        "        // on a delay so a machine without pactl does not spin\n"
        "        onExited: respawn.restart()\n",
        "    Process {\n"
        "        id: monitor\n\n"
        "        running: true\n"
        '        command: root.rustMonitorFallback ? ["pactl", "subscribe"] : [root.rustBin, "audio-watch"]\n'
        "        // pipewire-pulse going down takes the subscription with it; come back\n"
        "        // on a delay so a machine without pactl does not spin\n"
        "        onExited: (code) => {\n"
        "            if (!root.rustMonitorFallback && (code >= 10 || code < 0))\n"
        "                root.rustMonitorFallback = true;\n\n"
        "            respawn.restart();\n"
        "        }\n",
        "Audio.monitor",
    )
    return text


def patch_session(text: str) -> str:
    if "id: stageLoader" in text:
        return text

    text = replace_once(
        text,
        "    function show() {\n"
        "        ses.onScreen = Monitors.focusedScreen || Monitors.mainScreen;\n",
        "    function show() {\n"
        "        stageUnloadTimer.stop();\n"
        "        stageLoader.active = true;\n"
        "        ses.onScreen = Monitors.focusedScreen || Monitors.mainScreen;\n",
        "Session.showLoad",
    )

    stage_start = "    Item {\n        id: stage\n"
    idx = text.find(stage_start)
    if idx < 0:
        raise PatchError("Session.stage: missing stage block")
    end_idx = text.rfind("\n}\n")
    if end_idx < 0:
        end_idx = text.rfind("\n}")
    if end_idx <= idx:
        raise PatchError("Session.stage: missing closing brace")
    inner_body = text[idx + len(stage_start) : end_idx]
    reindented = "\n".join(("            " + ln) if ln else "" for ln in inner_body.splitlines())
    loader_block = (
        "    Timer {\n"
        "        id: stageUnloadTimer\n\n"
        "        interval: 1500\n"
        "        onTriggered: {\n"
        "            if (!ses.open && ses.reveal <= 0.01)\n"
        "                stageLoader.active = false;\n"
        "        }\n"
        "    }\n\n"
        "    onVisibleChanged: {\n"
        "        if (!visible && !ses.open)\n"
        "            stageUnloadTimer.restart();\n"
        "        else\n"
        "            stageUnloadTimer.stop();\n"
        "    }\n\n"
        "    Loader {\n"
        "        id: stageLoader\n\n"
        "        active: false\n"
        "        asynchronous: false\n"
        "        anchors.fill: parent\n\n"
        "        sourceComponent: Component {\n"
        "            Item {\n"
        "                id: stage\n"
        f"{reindented}\n"
        "        }\n"
        "    }\n"
    )
    return text[:idx] + loader_block + text[end_idx:]


def patch_keybind_sheet(text: str) -> str:
    if "id: sheetLoader" in text:
        return text

    text = replace_once(
        text,
        "    readonly property int columnCount: Math.max(1, Math.min(4, Math.floor((body.width + sheet.gutter) / (sheet.minColumn + sheet.gutter))))\n",
        "    readonly property int columnCount: Math.max(1, Math.min(4, Math.floor(((sheetLoader.item ? sheetLoader.item.body.width : Math.max(Theme.dp(380), Math.min(Theme.dp(1360), sheet.width - Theme.dp(96)) - Theme.dp(60))) + sheet.gutter) / (sheet.minColumn + sheet.gutter))))\n",
        "KeybindSheet.columnCount",
    )
    text = replace_once(
        text,
        "    function show() {\n"
        '        searchInput.text = "";\n'
        '        sheet.query = "";\n'
        "        body.contentY = 0;\n"
        "        sheet.open = true;\n"
        "        focusTimer.restart();\n"
        "    }\n",
        "    function show() {\n"
        "        sheetUnloadTimer.stop();\n"
        "        sheetLoader.active = true;\n"
        "        if (sheetLoader.item) {\n"
        '            sheetLoader.item.searchInput.text = "";\n'
        "            sheetLoader.item.body.contentY = 0;\n"
        "        }\n"
        '        sheet.query = "";\n'
        "        sheet.open = true;\n"
        "        focusTimer.restart();\n"
        "    }\n",
        "KeybindSheet.showLoad",
    )
    text = replace_once(
        text,
        "    visible: sheet.open || card.opacity > 0.01\n",
        "    visible: sheet.open || (!!sheetLoader.item && sheetLoader.item.card.opacity > 0.01)\n"
        "    onVisibleChanged: {\n"
        "        if (!visible && !sheet.open)\n"
        "            sheetUnloadTimer.restart();\n"
        "        else\n"
        "            sheetUnloadTimer.stop();\n"
        "    }\n",
        "KeybindSheet.visible",
    )
    text = replace_once(
        text,
        "    Timer {\n"
        "        id: focusTimer\n\n"
        "        interval: 40\n"
        "        onTriggered: searchInput.forceActiveFocus()\n"
        "    }\n",
        "    Timer {\n"
        "        id: focusTimer\n\n"
        "        interval: 40\n"
        "        onTriggered: {\n"
        "            if (sheetLoader.item)\n"
        "                sheetLoader.item.searchInput.forceActiveFocus();\n"
        "        }\n"
        "    }\n\n"
        "    Timer {\n"
        "        id: sheetUnloadTimer\n\n"
        "        interval: 1500\n"
        "        onTriggered: {\n"
        "            if (!sheet.open && !sheet.visible)\n"
        "                sheetLoader.active = false;\n"
        "        }\n"
        "    }\n",
        "KeybindSheet.timers",
    )

    body_start = "    Rectangle {\n        anchors.fill: parent\n        color: Theme.alpha(Theme.cShadow, 0.5)\n"
    idx = text.find(body_start)
    if idx < 0:
        raise PatchError("KeybindSheet.loader: missing body start")
    end_idx = text.rfind("\n}\n")
    if end_idx < 0:
        end_idx = text.rfind("\n}")
    if end_idx <= idx:
        raise PatchError("KeybindSheet.loader: missing closing brace")
    inner_body = text[idx:end_idx]
    reindented = "\n".join(("            " + ln) if ln else "" for ln in inner_body.splitlines())
    loader_block = (
        "    Loader {\n"
        "        id: sheetLoader\n\n"
        "        active: false\n"
        "        asynchronous: false\n"
        "        anchors.fill: parent\n\n"
        "        sourceComponent: Component {\n"
        "            Item {\n"
        "                anchors.fill: parent\n"
        "                property alias card: card\n"
        "                property alias body: body\n"
        "                property alias searchInput: searchInput\n\n"
        f"{reindented}\n"
        "            }\n"
        "        }\n"
        "    }\n"
    )
    return text[:idx] + loader_block + text[end_idx:]


def patch_whats_new(text: str) -> str:
    if "id: sheetLoader" in text:
        return text

    text = replace_once(
        text,
        "    function show() {\n"
        "        body.contentY = 0;\n"
        "        sheet.open = true;\n"
        "        mark.play();\n"
        "        focusTimer.restart();\n",
        "    function show() {\n"
        "        sheetUnloadTimer.stop();\n"
        "        sheetLoader.active = true;\n"
        "        if (sheetLoader.item)\n"
        "            sheetLoader.item.body.contentY = 0;\n"
        "        sheet.open = true;\n"
        "        if (sheetLoader.item)\n"
        "            sheetLoader.item.mark.play();\n"
        "        focusTimer.restart();\n",
        "WhatsNew.showLoad",
    )
    text = replace_once(
        text,
        "    visible: sheet.open || card.opacity > 0.01\n",
        "    visible: sheet.open || (!!sheetLoader.item && sheetLoader.item.card.opacity > 0.01)\n"
        "    onVisibleChanged: {\n"
        "        if (!visible && !sheet.open)\n"
        "            sheetUnloadTimer.restart();\n"
        "        else\n"
        "            sheetUnloadTimer.stop();\n"
        "    }\n",
        "WhatsNew.visible",
    )
    text = replace_once(
        text,
        "        Keys.onUpPressed: body.flick(0, Theme.dp(1600))\n"
        "        Keys.onDownPressed: body.flick(0, -Theme.dp(1600))\n",
        "        Keys.onUpPressed: {\n"
        "            if (sheetLoader.item)\n"
        "                sheetLoader.item.body.flick(0, Theme.dp(1600));\n"
        "        }\n"
        "        Keys.onDownPressed: {\n"
        "            if (sheetLoader.item)\n"
        "                sheetLoader.item.body.flick(0, -Theme.dp(1600));\n"
        "        }\n",
        "WhatsNew.keys",
    )

    body_start = "    Rectangle {\n        anchors.fill: parent\n        color: Theme.alpha(Theme.cShadow, 0.5)\n"
    comp_start = "\n    // a paragraph of the changelog:"
    idx = text.find(body_start)
    end_idx = text.find(comp_start, idx)
    if idx < 0 or end_idx <= idx:
        raise PatchError("WhatsNew.loader: missing visual card block")
    inner_body = text[idx:end_idx]
    reindented = "\n".join(("            " + ln) if ln else "" for ln in inner_body.splitlines())
    loader_block = (
        "    Timer {\n"
        "        id: sheetUnloadTimer\n\n"
        "        interval: 1500\n"
        "        onTriggered: {\n"
        "            if (!sheet.open && !sheet.visible)\n"
        "                sheetLoader.active = false;\n"
        "        }\n"
        "    }\n\n"
        "    Loader {\n"
        "        id: sheetLoader\n\n"
        "        active: false\n"
        "        asynchronous: false\n"
        "        anchors.fill: parent\n\n"
        "        sourceComponent: Component {\n"
        "            Item {\n"
        "                anchors.fill: parent\n"
        "                property alias card: card\n"
        "                property alias body: body\n"
        "                property alias mark: mark\n\n"
        f"{reindented}\n"
        "            }\n"
        "        }\n"
        "    }\n"
    )
    return text[:idx] + loader_block + text[end_idx:]


def patch_moji(text: str) -> str:
    if "dataUnloadTimer" in text:
        return text

    text = replace_once(
        text,
        "    onOpenChanged: {\n"
        "        if (mojiWindow.open) {\n"
        "            mojiWindow.dataRequested = true;\n"
        "            faceExit.stop();\n"
        "            mojiWindow.rendered = true;\n"
        "            faceEnter.restart();\n",
        "    onOpenChanged: {\n"
        "        if (mojiWindow.open) {\n"
        "            dataUnloadTimer.stop();\n"
        "            mojiWindow.dataRequested = true;\n"
        "            faceExit.stop();\n"
        "            mojiWindow.rendered = true;\n"
        "            faceEnter.restart();\n",
        "Moji.openStopUnload",
    )
    text = replace_once(
        text,
        "    ParallelAnimation {\n"
        "        id: faceExit\n\n"
        "        onFinished: mojiWindow.rendered = false\n",
        "    Timer {\n"
        "        id: dataUnloadTimer\n\n"
        "        interval: 30000\n"
        "        onTriggered: {\n"
        "            if (!mojiWindow.open && !mojiWindow.rendered)\n"
        "                mojiWindow.dataRequested = false;\n"
        "        }\n"
        "    }\n\n"
        "    ParallelAnimation {\n"
        "        id: faceExit\n\n"
        "        onFinished: {\n"
        "            mojiWindow.rendered = false;\n"
        "            if (!mojiWindow.open)\n"
        "                dataUnloadTimer.restart();\n"
        "        }\n",
        "Moji.dataUnloadTimer",
    )
    return text


def patch_sys(text: str) -> str:
    if '"sys-poll"' not in text:
        text = replace_once(
            text,
            "    property var info: ({})\n",
            "    property var info: ({})\n"
            '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
            '    property bool rustPollFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
            "    property bool rustPollOk: false\n",
            "Sys.rustProps",
        )
        legacy_poll = (
            '        command: ["sh", "-c", "echo @cpu; head -1 /proc/stat; echo @mhz; grep -m8 \'^cpu MHz\' /proc/cpuinfo | cut -d: -f2; echo @mem; grep -E \'^(MemTotal|MemAvailable|SwapTotal|SwapFree):\' /proc/meminfo; echo @disk; df -B1 --output=size,used,avail / | tail -1; echo @up; cat /proc/uptime; echo @load; cat /proc/loadavg; echo @net; tail -n +3 /proc/net/dev; echo @temp; t=\'\'; for want in coretemp k10temp zenpower cpu_thermal; do for h in /sys/class/hwmon/hwmon*; do n=$(cat \\"$h/name\\" 2>/dev/null); [ \\"$n\\" = \\"$want\\" ] || continue; [ -r \\"$h/temp1_input\\" ] && t=$(cat \\"$h/temp1_input\\") && break 2; done; done; if [ -z \\"$t\\" ]; then for h in /sys/class/hwmon/hwmon*; do n=$(cat \\"$h/name\\" 2>/dev/null); [ \\"$n\\" = acpitz ] || continue; [ -r \\"$h/temp1_input\\" ] && t=$(cat \\"$h/temp1_input\\") && break; done; fi; [ -z \\"$t\\" ] && [ -r /sys/class/thermal/thermal_zone0/temp ] && t=$(cat /sys/class/thermal/thermal_zone0/temp); echo \\"$t\\"; echo @gpu; for c in /sys/class/drm/card*/device/gpu_busy_percent; do [ -r \\"$c\\" ] && cat \\"$c\\" && exit 0; done; " + (root.info.nvidia ? "nvidia-smi --query-gpu=utilization.gpu,temperature.gpu --format=csv,noheader,nounits 2>/dev/null | head -1" : "true")]\n'
        )
        legacy_expr = legacy_poll.split("        command: ", 1)[1].rstrip("\n")
        text = replace_once(
            text,
            "    Process {\n"
            "        id: poll\n\n"
            + legacy_poll,
            "    Process {\n"
            "        id: poll\n\n"
            f'        command: root.rustPollFallback ? {legacy_expr} : (root.info.nvidia ? [root.rustBin, "sys-poll", "--nvidia"] : [root.rustBin, "sys-poll"])\n'
            "        onStarted: root.rustPollOk = false\n"
            "        onExited: (code) => {\n"
            "            if (!root.rustPollFallback && !root.rustPollOk && code !== 0 && !poll.running) {\n"
            "                root.rustPollFallback = true;\n"
            "                poll.running = true;\n"
            "            }\n"
            "        }\n",
            "Sys.pollCmd",
        )
        text = replace_once(
            text,
            "        stdout: StdioCollector {\n"
            "            onStreamFinished: root.parse(this.text)\n"
            "        }\n",
            "        stdout: StdioCollector {\n"
            "            onStreamFinished: {\n"
            "                root.rustPollOk = true;\n"
            "                root.parse(this.text);\n"
            "            }\n"
            "        }\n",
            "Sys.pollOk",
        )
    return text


def patch_privacy(text: str) -> str:
    if '"camera-holders"' not in text:
        text = replace_once(
            text,
            "    property bool armed: false\n",
            "    property bool armed: false\n"
            '    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"\n'
            '    property bool rustFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"\n'
            "    property bool rustHoldersOk: false\n",
            "Privacy.rustProps",
        )
        legacy_holders = (
            '        command: ["sh", "-c", "for d in $(find /proc/[0-9]*/fd -maxdepth 1 -lname \'/dev/video*\' -printf \'%h\\\\n\' 2>/dev/null | sort -u); do p=${d%/fd}; cat \\"$p/comm\\" 2>/dev/null; done"]\n'
        )
        legacy_expr = legacy_holders.split("        command: ", 1)[1].rstrip("\n")
        text = replace_once(
            text,
            "    Process {\n"
            "        id: holders\n\n"
            + legacy_holders,
            "    Process {\n"
            "        id: holders\n\n"
            f'        command: root.rustFallback ? {legacy_expr} : [root.rustBin, "camera-holders"]\n'
            "        onStarted: root.rustHoldersOk = false\n"
            "        onExited: (code) => {\n"
            "            if (!root.rustFallback && !root.rustHoldersOk && code !== 0 && !holders.running) {\n"
            "                root.rustFallback = true;\n"
            "                holders.running = true;\n"
            "            }\n"
            "        }\n",
            "Privacy.holdersCmd",
        )
        text = replace_once(
            text,
            "            onStreamFinished: {\n"
            '                const list = root.names(this.text.split("\\n"));\n',
            "            onStreamFinished: {\n"
            "                root.rustHoldersOk = true;\n"
            '                const list = root.names(this.text.split("\\n"));\n',
            "Privacy.holdersOk",
        )
        text = replace_once(
            text,
            "    Timer {\n"
            "        interval: 3000\n"
            "        repeat: true\n"
            "        triggeredOnStart: true\n"
            "        running: Prefs.showPrivacy\n"
            "        onTriggered: holders.running = true\n"
            "        onRunningChanged: {\n"
            "            if (!running)\n"
            "                root.cameraHolders = [];\n\n"
            "        }\n"
            "    }\n",
            "    Process {\n"
            "        id: camWatch\n\n"
            "        running: Prefs.showPrivacy && !root.rustFallback\n"
            '        command: [root.rustBin, "watch-camera"]\n'
            "        onStarted: holders.running = true\n"
            "        onRunningChanged: {\n"
            "            if (!Prefs.showPrivacy)\n"
            "                root.cameraHolders = [];\n\n"
            "        }\n"
            "        onExited: (code) => {\n"
            "            if (!root.rustFallback && code !== 0 && !camWatch.running && Prefs.showPrivacy)\n"
            "                root.rustFallback = true;\n"
            "        }\n\n"
            "        stdout: SplitParser {\n"
            "            onRead: holders.running = true\n"
            "        }\n\n"
            "    }\n\n"
            "    Timer {\n"
            "        interval: 3000\n"
            "        repeat: true\n"
            "        triggeredOnStart: true\n"
            "        running: Prefs.showPrivacy && root.rustFallback\n"
            "        onTriggered: holders.running = true\n"
            "        onRunningChanged: {\n"
            "            if (!Prefs.showPrivacy)\n"
            "                root.cameraHolders = [];\n\n"
            "        }\n"
            "    }\n",
            "Privacy.camWatch",
        )
    return text


def patch_idle(text: str) -> str:
    text = replace_once(
        text,
        "    Timer {\n"
        "        interval: root.watching ? 2500 : 30000\n"
        "        repeat: true\n"
        "        running: Prefs.loaded\n"
        "        triggeredOnStart: true\n"
        "        onTriggered: root.refresh()\n"
        "    }\n",
        "    Timer {\n"
        "        interval: 2500\n"
        "        repeat: true\n"
        "        running: Prefs.loaded && root.watching\n"
        "        triggeredOnStart: true\n"
        "        onTriggered: root.refresh()\n"
        "    }\n",
        "Idle.watchingOnlyTimer",
    )
    return text


def patch_wifi_panel(text: str) -> str:
    if "onWifiConnectedChanged:" not in text:
        old_active = (
            "    onActiveChanged: {\n"
            "        if (!root.active) {\n"
            '            root.expandedKey = "";\n'
            "            root.hiddenFormOpen = false;\n"
            "            root.hiddenFailed = false;\n"
            "        }\n"
            "    }"
        )
        new_active = (
            "    onActiveChanged: {\n"
            "        if (root.active) {\n"
            "            root.refreshActiveNetwork();\n"
            "        } else {\n"
            '            root.expandedKey = "";\n'
            "            root.hiddenFormOpen = false;\n"
            "            root.hiddenFailed = false;\n"
            "        }\n"
            "    }\n\n"
            "    onWifiConnectedChanged: root.refreshActiveNetwork()"
        )
        text = replace_once(text, old_active, new_active, "WifiPanel.reactiveRefresh")

    if "running: root.active && root.primaryDevice !== null" not in text:
        text = replace_once(
            text,
            "    Timer {\n        interval: 1000\n        running: root.primaryDevice !== null\n",
            "    Timer {\n        interval: 1000\n        running: root.active && root.primaryDevice !== null\n",
            "WifiPanel.activeTimerGate",
        )

    if "passwordInput.forceActiveFocus()" not in text:
        old_pwd = (
            "                Rectangle {\n"
            "                    id: passwordBox\n\n"
            "                    visible: netItem.showPasswordInput && !netItem.isConnected\n"
            "                    width: parent.width - Theme.dp(46)\n"
            "                    height: Theme.dp(32)\n"
            "                    radius: Theme.rad(8)\n"
            "                    color: Theme.withBlur(Theme.bgSunken)\n"
            "                    border.width: 1\n"
            "                    border.color: netItem.connectFailed ? Theme.error : (passwordInput.activeFocus ? Theme.accent : Theme.bgHigh)\n\n"
            "                    Text {\n"
            "                        anchors.left: parent.left\n"
            "                        anchors.leftMargin: Theme.dp(10)\n"
            "                        anchors.verticalCenter: parent.verticalCenter\n"
            '                        text: I18n.tr("Enter password...")\n'
            "                        color: Theme.outlineStrong\n"
            "                        font.family: Theme.fontFamily\n"
            "                        font.pixelSize: Theme.fs(11)\n"
            "                        font.variableAxes: Theme.axes(Theme.fs(11), 420, 0)\n"
            "                        visible: !passwordInput.text && !passwordInput.activeFocus\n"
            "                    }\n\n"
            "                    TextInput {\n"
            "                        id: passwordInput\n\n"
            "                        anchors.fill: parent\n"
            "                        anchors.leftMargin: Theme.dp(10)\n"
            "                        anchors.rightMargin: Theme.dp(10)\n"
            "                        verticalAlignment: Text.AlignVCenter"
        )
        new_pwd = (
            "                Rectangle {\n"
            "                    id: passwordBox\n\n"
            "                    visible: netItem.showPasswordInput && !netItem.isConnected\n"
            "                    width: parent.width - Theme.dp(46)\n"
            "                    height: Theme.dp(32)\n"
            "                    radius: Theme.rad(8)\n"
            "                    color: Theme.withBlur(Theme.bgSunken)\n"
            "                    border.width: 1\n"
            "                    border.color: netItem.connectFailed ? Theme.error : (passwordInput.activeFocus ? Theme.accent : Theme.bgHigh)\n"
            "                    onVisibleChanged: {\n"
            "                        if (visible)\n"
            "                            Qt.callLater(() => passwordInput.forceActiveFocus());\n"
            "                    }\n\n"
            "                    Text {\n"
            "                        anchors.left: parent.left\n"
            "                        anchors.leftMargin: Theme.dp(10)\n"
            "                        anchors.verticalCenter: parent.verticalCenter\n"
            '                        text: I18n.tr("Enter password...")\n'
            "                        color: Theme.outlineStrong\n"
            "                        font.family: Theme.fontFamily\n"
            "                        font.pixelSize: Theme.fs(11)\n"
            "                        font.variableAxes: Theme.axes(Theme.fs(11), 420, 0)\n"
            "                        visible: !passwordInput.text && !passwordInput.activeFocus\n"
            "                    }\n\n"
            "                    TextInput {\n"
            "                        id: passwordInput\n\n"
            "                        anchors.fill: parent\n"
            "                        leftPadding: Theme.dp(10)\n"
            "                        rightPadding: Theme.dp(10)\n"
            "                        clip: true\n"
            "                        verticalAlignment: Text.AlignVCenter"
        )
        text = replace_once(text, old_pwd, new_pwd, "WifiPanel.passwordFocus")

        old_hidden = (
            "                Column {\n"
            "                    width: parent.width\n"
            "                    visible: root.hiddenFormOpen\n"
            "                    spacing: Theme.dp(6)\n"
            "                    leftPadding: Theme.dp(4)\n"
            "                    rightPadding: Theme.dp(4)\n\n"
            "                    Rectangle {\n"
            "                        width: parent.width - Theme.dp(8)\n"
            "                        height: Theme.dp(30)\n"
            "                        radius: Theme.rad(8)\n"
            "                        color: Theme.withBlur(Theme.bgSunken)\n"
            "                        border.width: 1\n"
            "                        border.color: hiddenSsidInput.activeFocus ? Theme.accent : Theme.bgHigh)\n\n"
            "                        Text {\n"
            "                            anchors.left: parent.left\n"
            "                            anchors.leftMargin: Theme.dp(10)\n"
            "                            anchors.verticalCenter: parent.verticalCenter\n"
            '                            text: I18n.tr("Network name (SSID)")\n'
            "                            color: Theme.outlineStrong\n"
            "                            font.family: Theme.fontFamily\n"
            "                            font.pixelSize: Theme.fs(11)\n"
            "                            font.variableAxes: Theme.axes(Theme.fs(11), 420, 0)\n"
            "                            visible: !hiddenSsidInput.text && !hiddenSsidInput.activeFocus\n"
            "                        }\n\n"
            "                        TextInput {\n"
            "                            id: hiddenSsidInput\n\n"
            "                            anchors.fill: parent\n"
            "                            anchors.leftMargin: Theme.dp(10)\n"
            "                            anchors.rightMargin: Theme.dp(10)\n"
            "                            verticalAlignment: Text.AlignVCenter\n"
            "                            color: Theme.text\n"
            "                            font.family: Theme.fontFamily\n"
            "                            font.pixelSize: Theme.fs(12)\n"
            "                            font.variableAxes: Theme.axes(Theme.fs(12), 420, 0)\n"
            "                            selectByMouse: true\n"
            "                            onTextChanged: root.hiddenSsid = text\n"
            "                        }\n\n"
            "                        Behavior on border.color {\n"
            "                            enabled: !Theme.paletteSwap\n\n"
            "                            ColorAnimation {\n"
            "                                duration: Theme.barMs(150)\n"
            "                            }\n\n"
            "                        }\n\n"
            "                    }\n\n"
            "                    Rectangle {\n"
            "                        width: parent.width - Theme.dp(8)\n"
            "                        height: Theme.dp(30)\n"
            "                        radius: Theme.rad(8)\n"
            "                        color: Theme.withBlur(Theme.bgSunken)\n"
            "                        border.width: 1\n"
            "                        border.color: root.hiddenFailed ? Theme.error : (hiddenPskInput.activeFocus ? Theme.accent : Theme.bgHigh)\n\n"
            "                        Text {\n"
            "                            anchors.left: parent.left\n"
            "                            anchors.leftMargin: Theme.dp(10)\n"
            "                            anchors.verticalCenter: parent.verticalCenter\n"
            '                            text: I18n.tr("Password (leave blank if open)")\n'
            "                            color: Theme.outlineStrong\n"
            "                            font.family: Theme.fontFamily\n"
            "                            font.pixelSize: Theme.fs(11)\n"
            "                            font.variableAxes: Theme.axes(Theme.fs(11), 420, 0)\n"
            "                            visible: !hiddenPskInput.text && !hiddenPskInput.activeFocus\n"
            "                        }\n\n"
            "                        TextInput {\n"
            "                            id: hiddenPskInput\n\n"
            "                            anchors.fill: parent\n"
            "                            anchors.leftMargin: Theme.dp(10)\n"
            "                            anchors.rightMargin: Theme.dp(10)\n"
            "                            verticalAlignment: Text.AlignVCenter"
        )
        new_hidden = (
            "                Column {\n"
            "                    width: parent.width\n"
            "                    visible: root.hiddenFormOpen\n"
            "                    spacing: Theme.dp(6)\n"
            "                    leftPadding: Theme.dp(4)\n"
            "                    rightPadding: Theme.dp(4)\n"
            "                    onVisibleChanged: {\n"
            "                        if (visible)\n"
            "                            Qt.callLater(() => hiddenSsidInput.forceActiveFocus());\n"
            "                    }\n\n"
            "                    Rectangle {\n"
            "                        width: parent.width - Theme.dp(8)\n"
            "                        height: Theme.dp(30)\n"
            "                        radius: Theme.rad(8)\n"
            "                        color: Theme.withBlur(Theme.bgSunken)\n"
            "                        border.width: 1\n"
            "                        border.color: hiddenSsidInput.activeFocus ? Theme.accent : Theme.bgHigh\n\n"
            "                        Text {\n"
            "                            anchors.left: parent.left\n"
            "                            anchors.leftMargin: Theme.dp(10)\n"
            "                            anchors.verticalCenter: parent.verticalCenter\n"
            '                            text: I18n.tr("Network name (SSID)")\n'
            "                            color: Theme.outlineStrong\n"
            "                            font.family: Theme.fontFamily\n"
            "                            font.pixelSize: Theme.fs(11)\n"
            "                            font.variableAxes: Theme.axes(Theme.fs(11), 420, 0)\n"
            "                            visible: !hiddenSsidInput.text && !hiddenSsidInput.activeFocus\n"
            "                        }\n\n"
            "                        TextInput {\n"
            "                            id: hiddenSsidInput\n\n"
            "                            anchors.fill: parent\n"
            "                            leftPadding: Theme.dp(10)\n"
            "                            rightPadding: Theme.dp(10)\n"
            "                            clip: true\n"
            "                            verticalAlignment: Text.AlignVCenter\n"
            "                            color: Theme.text\n"
            "                            font.family: Theme.fontFamily\n"
            "                            font.pixelSize: Theme.fs(12)\n"
            "                            font.variableAxes: Theme.axes(Theme.fs(12), 420, 0)\n"
            "                            selectByMouse: true\n"
            "                            KeyNavigation.tab: hiddenPskInput\n"
            "                            onTextChanged: root.hiddenSsid = text\n"
            "                        }\n\n"
            "                        Behavior on border.color {\n"
            "                            enabled: !Theme.paletteSwap\n\n"
            "                            ColorAnimation {\n"
            "                                duration: Theme.barMs(150)\n"
            "                            }\n\n"
            "                        }\n\n"
            "                    }\n\n"
            "                    Rectangle {\n"
            "                        width: parent.width - Theme.dp(8)\n"
            "                        height: Theme.dp(30)\n"
            "                        radius: Theme.rad(8)\n"
            "                        color: Theme.withBlur(Theme.bgSunken)\n"
            "                        border.width: 1\n"
            "                        border.color: root.hiddenFailed ? Theme.error : (hiddenPskInput.activeFocus ? Theme.accent : Theme.bgHigh)\n\n"
            "                        Text {\n"
            "                            anchors.left: parent.left\n"
            "                            anchors.leftMargin: Theme.dp(10)\n"
            "                            anchors.verticalCenter: parent.verticalCenter\n"
            '                            text: I18n.tr("Password (leave blank if open)")\n'
            "                            color: Theme.outlineStrong\n"
            "                            font.family: Theme.fontFamily\n"
            "                            font.pixelSize: Theme.fs(11)\n"
            "                            font.variableAxes: Theme.axes(Theme.fs(11), 420, 0)\n"
            "                            visible: !hiddenPskInput.text && !hiddenPskInput.activeFocus\n"
            "                        }\n\n"
            "                        TextInput {\n"
            "                            id: hiddenPskInput\n\n"
            "                            anchors.fill: parent\n"
            "                            leftPadding: Theme.dp(10)\n"
            "                            rightPadding: Theme.dp(10)\n"
            "                            clip: true\n"
            "                            verticalAlignment: Text.AlignVCenter"
        )
        text = replace_once(text, old_hidden, new_hidden, "WifiPanel.hiddenFormFocus")

    return text


def patch_lensd_py(text: str) -> str:
    if "lens-thumbs" in text:
        return text

    old_pil = (
        "try:\n"
        "    from PIL import Image, ImageOps, PngImagePlugin\n"
        "    Image.MAX_IMAGE_PIXELS = None\n"
        "except ImportError:\n"
        "    Image = None\n\n"
        "HERE = os.path.dirname(os.path.abspath(__file__))\n"
        'HOME = os.path.expanduser("~")'
    )
    new_pil = (
        "_PIL_LOCK = threading.Lock()\n"
        "_PIL_STATE = None\n"
        "Image = None\n"
        "ImageOps = None\n"
        "PngImagePlugin = None\n\n\n"
        "def _ensure_pil():\n"
        "    global _PIL_STATE, Image, ImageOps, PngImagePlugin\n"
        "    if _PIL_STATE is not None:\n"
        "        return _PIL_STATE\n"
        "    with _PIL_LOCK:\n"
        "        if _PIL_STATE is not None:\n"
        "            return _PIL_STATE\n"
        "        try:\n"
        "            from PIL import Image as _Image, ImageOps as _ImageOps, PngImagePlugin as _PngImagePlugin\n"
        "            _Image.MAX_IMAGE_PIXELS = None\n"
        "            Image = _Image\n"
        "            ImageOps = _ImageOps\n"
        "            PngImagePlugin = _PngImagePlugin\n"
        "            _PIL_STATE = True\n"
        "        except ImportError:\n"
        "            Image = None\n"
        "            _PIL_STATE = False\n"
        "        return _PIL_STATE\n\n"
        "HERE = os.path.dirname(os.path.abspath(__file__))\n"
        'HOME = os.path.expanduser("~")\n'
        'RUST_BIN = os.path.join(HOME, ".local", "bin", "lucid-rs")'
    )
    text = replace_once(text, old_pil, new_pil, "lensd.lazyPil")

    for old_s, new_s, label in (
        ("def thumb_valid(tpath, mtime):\n    try:", "def thumb_valid(tpath, mtime):\n    _ensure_pil()\n    try:", "lensd.thumbValid"),
        (
            'def open_any(path, box=None):\n    """a pillow image the right way up, through gdk-pixbuf for what pillow can\'t\n    read; box asks for something about that size, which a jpeg decodes fast"""\n    if Image is not None:',
            'def open_any(path, box=None):\n    """a pillow image the right way up, through gdk-pixbuf for what pillow can\'t\n    read; box asks for something about that size, which a jpeg decodes fast"""\n    _ensure_pil()\n    if Image is not None:',
            "lensd.openAny",
        ),
        (
            'def video_still(path, size):\n    """a frame that stands for a video, about a tenth of the way in"""\n    os.makedirs(CACHE, exist_ok=True)',
            'def video_still(path, size):\n    """a frame that stands for a video, about a tenth of the way in"""\n    _ensure_pil()\n    os.makedirs(CACHE, exist_ok=True)',
            "lensd.videoStill",
        ),
        ("def make_thumb(path, mtime):\n    uri = uri_of(path)", "def make_thumb(path, mtime):\n    _ensure_pil()\n    uri = uri_of(path)", "lensd.makeThumb"),
        ('def palette(small, n=6):\n    im = small.convert("RGB")', 'def palette(small, n=6):\n    _ensure_pil()\n    im = small.convert("RGB")', "lensd.palette"),
        ("def apply_dihedral(im, d):\n    turns, mirror = d", "def apply_dihedral(im, d):\n    _ensure_pil()\n    turns, mirror = d", "lensd.applyDihedral"),
        (
            'def dims_of(path):\n    """width and height as the picture (or video) stands, read from its header"""\n    if is_video(path):',
            'def dims_of(path):\n    """width and height as the picture (or video) stands, read from its header"""\n    _ensure_pil()\n    if is_video(path):',
            "lensd.dimsOf",
        ),
        ('    def op_info(self, req):\n        path = req["path"]', '    def op_info(self, req):\n        _ensure_pil()\n        path = req["path"]', "lensd.opInfo"),
        (
            '    def video_info(self, path, st):\n        out = {"path": path, "size": st.st_size, "mtime": int(st.st_mtime)}',
            '    def video_info(self, path, st):\n        _ensure_pil()\n        out = {"path": path, "size": st.st_size, "mtime": int(st.st_mtime)}',
            "lensd.videoInfo",
        ),
        (
            '    def metadata(self, src, size):\n        """the original\'s exif and colour profile for the edited copy, upright now"""\n        exif, icc = None, None',
            '    def metadata(self, src, size):\n        """the original\'s exif and colour profile for the edited copy, upright now"""\n        _ensure_pil()\n        exif, icc = None, None',
            "lensd.metadata",
        ),
        (
            "    def write(self, im, out, fmt, quality, src):\n        exif, icc = self.metadata(src, im.size) if src else (None, None)",
            "    def write(self, im, out, fmt, quality, src):\n        _ensure_pil()\n        exif, icc = self.metadata(src, im.size) if src else (None, None)",
            "lensd.write",
        ),
        (
            '        src = req["src"]\n        e = ext_of(src)\n        fmt = WRITABLE.get(e)',
            '        _ensure_pil()\n        src = req["src"]\n        e = ext_of(src)\n        fmt = WRITABLE.get(e)',
            "lensd.target",
        ),
        (
            '    def op_render(self, req):\n        """a picture lens drew with its edits (the qt grab in req.tmp), written as a file"""\n        tmp = req["tmp"]',
            '    def op_render(self, req):\n        """a picture lens drew with its edits (the qt grab in req.tmp), written as a file"""\n        _ensure_pil()\n        tmp = req["tmp"]',
            "lensd.opRender",
        ),
        ('    def transformed(self, req, out, fmt):\n        src = req["src"]', '    def transformed(self, req, out, fmt):\n        _ensure_pil()\n        src = req["src"]', "lensd.transformed"),
    ):
        text = replace_once(text, old_s, new_s, label)

    old_thumbs = (
        "class Thumbs(threading.Thread):\n"
        '    """one worker, nearest first: a new ask puts its paths at the front"""\n\n'
        "    def __init__(self):\n"
        "        super().__init__(daemon=True)\n"
        "        self.lock = threading.Condition()\n"
        "        self.queue = []\n"
        "        self.failed = set()\n\n"
        "    def ask(self, items):\n"
        "        with self.lock:\n"
        '            want = [(it["path"], it["mtime"]) for it in items]\n'
        "            keys = {p for p, _ in want}\n"
        "            self.queue = want + [q for q in self.queue if q[0] not in keys]\n"
        "            self.lock.notify()\n\n"
        "    def run(self):\n"
        "        while True:\n"
        "            with self.lock:\n"
        "                while not self.queue:\n"
        "                    self.lock.wait()\n"
        "                path, mtime = self.queue.pop(0)\n"
        "            key = (path, mtime)\n"
        "            if key in self.failed:\n"
        "                continue\n"
        "            # one already made is told again: another window may be asking\n"
        "            try:\n"
        "                got = make_thumb(path, mtime)\n"
        '                send({"ev": "thumb", "path": path, "thumb": got})\n'
        "            except Exception:\n"
        "                self.failed.add(key)\n"
        '                send({"ev": "thumb", "path": path, "thumb": "", "failed": True})'
    )
    new_thumbs = (
        "class Thumbs(threading.Thread):\n"
        '    """one worker, nearest first: a new ask puts its paths at the front"""\n\n'
        "    def __init__(self):\n"
        "        super().__init__(daemon=True)\n"
        "        self.lock = threading.Condition()\n"
        "        self.queue = []\n"
        "        self.failed = set()\n"
        "        self.rust_proc = None\n"
        "        self.rust_dead = False\n\n"
        "    def ask(self, items):\n"
        "        with self.lock:\n"
        '            want = [(it["path"], it["mtime"]) for it in items]\n'
        "            keys = {p for p, _ in want}\n"
        "            self.queue = want + [q for q in self.queue if q[0] not in keys]\n"
        "            self.lock.notify()\n\n"
        "    def _use_rust(self):\n"
        "        return (\n"
        "            not self.rust_dead\n"
        '            and os.environ.get("LUCID_USE_PYTHON") != "1"\n'
        "            and os.access(RUST_BIN, os.X_OK)\n"
        "        )\n\n"
        "    def _stop_rust(self):\n"
        "        proc = self.rust_proc\n"
        "        self.rust_proc = None\n"
        "        if proc is None:\n"
        "            return\n"
        "        for stream in (proc.stdin, proc.stdout):\n"
        "            if stream is not None:\n"
        "                try:\n"
        "                    stream.close()\n"
        "                except OSError:\n"
        "                    pass\n"
        "        try:\n"
        "            if proc.poll() is None:\n"
        "                proc.terminate()\n"
        "                proc.wait(timeout=1)\n"
        "        except Exception:\n"
        "            try:\n"
        "                proc.kill()\n"
        "            except Exception:\n"
        "                pass\n\n"
        "    def _run_py_one(self, path, mtime):\n"
        "        key = (path, mtime)\n"
        "        if key in self.failed:\n"
        "            return\n"
        "        try:\n"
        "            got = make_thumb(path, mtime)\n"
        '            send({"ev": "thumb", "path": path, "thumb": got})\n'
        "        except Exception:\n"
        "            self.failed.add(key)\n"
        '            send({"ev": "thumb", "path": path, "thumb": "", "failed": True})\n\n'
        "    def run(self):\n"
        "        while True:\n"
        "            use_rust = self._use_rust()\n"
        "            limit = 24 if use_rust else 1\n"
        "            batch = []\n"
        "            with self.lock:\n"
        "                while not self.queue:\n"
        "                    self.lock.wait()\n"
        "                while self.queue and len(batch) < limit:\n"
        "                    path, mtime = self.queue.pop(0)\n"
        "                    if (path, mtime) not in self.failed:\n"
        "                        batch.append((path, mtime))\n"
        "            if not batch:\n"
        "                continue\n"
        "            if not use_rust:\n"
        "                for path, mtime in batch:\n"
        "                    self._run_py_one(path, mtime)\n"
        "                continue\n\n"
        "            pending = {path: mtime for path, mtime in batch}\n"
        "            saw_done = False\n"
        "            try:\n"
        "                if self.rust_proc is None or self.rust_proc.poll() is not None:\n"
        "                    self.rust_proc = subprocess.Popen(\n"
        '                        [RUST_BIN, "lens-thumbs", "--worker"],\n'
        "                        stdin=subprocess.PIPE,\n"
        "                        stdout=subprocess.PIPE,\n"
        "                        stderr=subprocess.DEVNULL,\n"
        "                        text=True,\n"
        "                    )\n"
        '                payload = json.dumps([{"path": p, "mtime": int(m)} for p, m in batch])\n'
        '                self.rust_proc.stdin.write(payload + "\\n")\n'
        "                self.rust_proc.stdin.flush()\n"
        "                while True:\n"
        "                    line = self.rust_proc.stdout.readline()\n"
        "                    if not line:\n"
        "                        break\n"
        "                    msg = json.loads(line)\n"
        '                    if msg.get("done"):\n'
        "                        saw_done = True\n"
        "                        break\n"
        '                    p = msg.get("path", "")\n'
        "                    raw_mtime = pending.pop(p, 0)\n"
        '                    if "thumb" in msg:\n'
        '                        send({"ev": "thumb", "path": p, "thumb": msg["thumb"]})\n'
        '                    elif msg.get("fallback"):\n'
        "                        self._run_py_one(p, raw_mtime)\n"
        "                    else:\n"
        "                        self.failed.add((p, raw_mtime))\n"
        '                        send({"ev": "thumb", "path": p, "thumb": "", "failed": True})\n'
        "            except Exception:\n"
        "                saw_done = False\n\n"
        "            if not saw_done:\n"
        "                self.rust_dead = True\n"
        "                self._stop_rust()\n"
        "                for p, raw_mtime in pending.items():\n"
        "                    self._run_py_one(p, raw_mtime)"
    )
    return replace_once(text, old_thumbs, new_thumbs, "lensd.thumbsWorker")


PATCHES: list[tuple[str, Callable[[str], str]]] = [
    ("Bt.qml", patch_bt),
    ("Clip.qml", patch_clip),
    ("Prefs.qml", patch_prefs),
    ("lucidbar/Mpris.qml", patch_mpris),
    ("lucidbar/ActiveWindow.qml", patch_active_window),
    ("lucidbar/SysTray.qml", patch_systray),
    ("lucidbar/Privacy.qml", patch_privacy),
    ("Sys.qml", patch_sys),
    ("Idle.qml", patch_idle),
    ("luciddocks/DockIcons.qml", patch_dock_icons),
    ("luciddocks/ContextMenu.qml", patch_context_menu),
    ("luciddocks/DockItem.qml", patch_focus_dispatch_single("addrs[next]", "DockItem")),
    ("luciddocks/StackPopup.qml", patch_focus_dispatch_single("entry.modelData.address", "StackPopup")),
    ("lucidswitch/Switcher.qml", patch_switcher),
    ("luciddocks/LauncherFace.qml", patch_launcher_face),
    ("luciddocks/LauncherList.qml", patch_launcher_list),
    ("luciddocks/Dock.qml", patch_dock),
    ("lucidshot/ShotOverlay.qml", patch_shot_overlay),
    ("lucidshot/ShotStage.qml", patch_shot_stage),
    ("lucidshot/ShotCards.qml", patch_shot_cards),
    ("shell.qml", patch_shell),
    ("BtAgent.qml", patch_bt_agent),
    ("BtReceive.qml", patch_bt_receive),
    ("Net.qml", patch_net),
    ("lucidosd/PinnedWindows.qml", patch_pinned_windows),
    ("lucidosd/Osd.qml", patch_osd_kbd_watch),
    ("lucidosd/ToastEvents.qml", patch_toast_events_camera),
    ("Storage.qml", patch_storage),
    ("lucidprefs/ThemePage.qml", patch_theme_page),
    ("lucidwidgets/GamesWidget.qml", patch_games_widget),
    ("Startup.qml", patch_startup),
    ("Templates.qml", patch_templates),
    ("Users.qml", patch_users),
    ("Lockscreen.qml", patch_lockscreen),
    ("luciddocks/IconTheme.qml", patch_icon_theme),
    ("Env.qml", patch_env),
    ("Pointer.qml", patch_pointer),
    ("I18n.qml", patch_i18n),
    ("lucidkeys/Keyboard.qml", patch_keyboard),
    ("lucidshot/ShotEngine.qml", patch_shot_engine),
    ("Audio.qml", patch_audio),
    ("lucidsession/Session.qml", patch_session),
    ("lucidprefs/KeybindSheet.qml", patch_keybind_sheet),
    ("lucidnews/WhatsNew.qml", patch_whats_new),
    ("lucidmoji/Moji.qml", patch_moji),
    ("lucidbar/WifiPanel.qml", patch_wifi_panel),
    ("lucidlens/lensd.py", patch_lensd_py),
    ("DesktopIcons.qml", patch_desktop_icons),
    ("Agenda.qml", patch_agenda),
    ("lucidwidgets/GithubWidget.qml", patch_github_widget),
    ("lucidprefs/PalettesPage.qml", patch_palettes_page),
    ("lucidprefs/PaletteEditor.qml", patch_palette_editor),
    ("KdeConnect.qml", patch_kdeconnect),
    ("lucidprefs/AvatarPicker.qml", patch_avatar_picker),
    ("lucidprefs/BluetoothPage.qml", patch_bluetooth_page),
    ("lucidprefs/CapturePage.qml", patch_capture_page),
    ("lucidprefs/TemplateForm.qml", patch_template_form),
    ("lucidlens/LensWindow.qml", patch_lens_window),
]


def patch_apply_theme_sh(text: str) -> str:
    if "lucid-rs gen-light-palette" not in text:
        old_light = (
            '    # rebuild when it is missing, or stale against the dark palette it came from\n'
            '    if [[ ! -f "$LIGHT" || "$PALETTE" -nt "$LIGHT" ]]; then\n'
            '        python3 "$HOME/.config/lucid/gen-light-palette.py" "$THEME_DIR" >/dev/null \\\n'
            '            || echo "warning: could not build a light palette for $THEME" >&2\n'
            '    fi'
        )
        new_light = (
            '    # rebuild when it is missing, or stale against the dark palette it came from\n'
            '    if [[ ! -f "$LIGHT" || "$PALETTE" -nt "$LIGHT" ]]; then\n'
            '        if [[ "${LUCID_USE_PYTHON:-0}" != "1" ]] && [[ -x "$HOME/.local/bin/lucid-rs" ]]; then\n'
            '            "$HOME/.local/bin/lucid-rs" gen-light-palette "$THEME_DIR" >/dev/null \\\n'
            '                || python3 "$HOME/.config/lucid/gen-light-palette.py" "$THEME_DIR" >/dev/null \\\n'
            '                || echo "warning: could not build a light palette for $THEME" >&2\n'
            '        else\n'
            '            python3 "$HOME/.config/lucid/gen-light-palette.py" "$THEME_DIR" >/dev/null \\\n'
            '                || echo "warning: could not build a light palette for $THEME" >&2\n'
            '        fi\n'
            '    fi'
        )
        text = replace_once(text, old_light, new_light, "apply-theme.sh.genLight")

    if "_lucid_app_palette()" not in text:
        old_apps = (
            'if [[ "$MODE" == light ]]; then\n'
            '    APPS=$(mktemp)\n'
            '    trap \'rm -f "$APPS"\' EXIT\n'
            '    if python3 "$HOME/.config/lucid/app-palette.py" "$PALETTE" > "$APPS" 2>/dev/null; then\n'
            '        APP_PALETTE="$APPS"\n'
            '    else\n'
            '        echo "warning: could not build the apps\' light surfaces" >&2\n'
            '    fi\n'
            'fi'
        )
        new_apps = (
            '_lucid_app_palette() {\n'
            '    if [[ "${LUCID_USE_PYTHON:-0}" != "1" ]] && [[ -x "$HOME/.local/bin/lucid-rs" ]]; then\n'
            '        "$HOME/.local/bin/lucid-rs" app-palette "$1" 2>/dev/null && return 0\n'
            '    fi\n'
            '    python3 "$HOME/.config/lucid/app-palette.py" "$1" 2>/dev/null\n'
            '}\n'
            'if [[ "$MODE" == light ]]; then\n'
            '    APPS=$(mktemp)\n'
            '    trap \'rm -f "$APPS"\' EXIT\n'
            '    if _lucid_app_palette "$PALETTE" > "$APPS"; then\n'
            '        APP_PALETTE="$APPS"\n'
            '    else\n'
            '        echo "warning: could not build the apps\' light surfaces" >&2\n'
            '    fi\n'
            'fi'
        )
        text = replace_once(text, old_apps, new_apps, "apply-theme.sh.appPalette")

    if "lucid-rs palette-env" not in text:
        old_vars = (
            'PRIMARY=$(c primary)\n'
            'ON_PRIMARY=$(c on_primary)\n'
            'PRIMARY_CONTAINER=$(c primary_container)\n'
            'SECONDARY=$(c secondary)\n'
            'SECONDARY_CONTAINER=$(c secondary_container)\n'
            'TERTIARY=$(c tertiary)\n'
            'ERROR=$(c error)\n'
            'ERROR_CONTAINER=$(c error_container)\n'
            'SURFACE=$(c surface)\n'
            'ON_SURFACE=$(c on_surface)\n'
            'SURFACE_VARIANT=$(c surface_variant)\n'
            'ON_SURFACE_VARIANT=$(c on_surface_variant)\n'
            'SURFACE_DIM=$(c surface_dim)\n'
            'SURFACE_CONTAINER_LOW=$(c surface_container_low)\n'
            'SURFACE_CONTAINER=$(c surface_container)\n'
            'SURFACE_CONTAINER_HIGH=$(c surface_container_high)\n'
            'SURFACE_CONTAINER_HIGHEST=$(c surface_container_highest)\n'
            'OUTLINE=$(c outline)\n'
            'OUTLINE_VARIANT=$(c outline_variant)\n'
            'SHADOW=$(c shadow)\n\n'
            '# roles the matugen templates want that the older palettes never defined; use\n'
            '# the real one where a palette has it, otherwise the nearest role it does\n'
            'INVERSE_PRIMARY=$(c inverse_primary); INVERSE_PRIMARY="${INVERSE_PRIMARY:-$SECONDARY}"\n'
            'TERTIARY_CONTAINER=$(c tertiary_container); TERTIARY_CONTAINER="${TERTIARY_CONTAINER:-$SECONDARY_CONTAINER}"\n'
            'SURFACE_BRIGHT=$(c surface_bright); SURFACE_BRIGHT="${SURFACE_BRIGHT:-$SURFACE_CONTAINER_HIGH}"\n'
            'PRIMARY_FIXED_DIM=$(c primary_fixed_dim); PRIMARY_FIXED_DIM="${PRIMARY_FIXED_DIM:-$PRIMARY}"'
        )
        new_vars = (
            'if [[ "${LUCID_USE_PYTHON:-0}" != "1" ]] && [[ -x "$HOME/.local/bin/lucid-rs" ]] \\\n'
            '        && _PAL_ENV=$("$HOME/.local/bin/lucid-rs" palette-env "$APP_PALETTE" 2>/dev/null); then\n'
            '    eval "$_PAL_ENV"\n'
            'else\n'
            '    PRIMARY=$(c primary)\n'
            '    ON_PRIMARY=$(c on_primary)\n'
            '    PRIMARY_CONTAINER=$(c primary_container)\n'
            '    SECONDARY=$(c secondary)\n'
            '    SECONDARY_CONTAINER=$(c secondary_container)\n'
            '    TERTIARY=$(c tertiary)\n'
            '    ERROR=$(c error)\n'
            '    ERROR_CONTAINER=$(c error_container)\n'
            '    SURFACE=$(c surface)\n'
            '    ON_SURFACE=$(c on_surface)\n'
            '    SURFACE_VARIANT=$(c surface_variant)\n'
            '    ON_SURFACE_VARIANT=$(c on_surface_variant)\n'
            '    SURFACE_DIM=$(c surface_dim)\n'
            '    SURFACE_CONTAINER_LOW=$(c surface_container_low)\n'
            '    SURFACE_CONTAINER=$(c surface_container)\n'
            '    SURFACE_CONTAINER_HIGH=$(c surface_container_high)\n'
            '    SURFACE_CONTAINER_HIGHEST=$(c surface_container_highest)\n'
            '    OUTLINE=$(c outline)\n'
            '    OUTLINE_VARIANT=$(c outline_variant)\n'
            '    SHADOW=$(c shadow)\n\n'
            '    # roles the matugen templates want that the older palettes never defined; use\n'
            '    # the real one where a palette has it, otherwise the nearest role it does\n'
            '    INVERSE_PRIMARY=$(c inverse_primary); INVERSE_PRIMARY="${INVERSE_PRIMARY:-$SECONDARY}"\n'
            '    TERTIARY_CONTAINER=$(c tertiary_container); TERTIARY_CONTAINER="${TERTIARY_CONTAINER:-$SECONDARY_CONTAINER}"\n'
            '    SURFACE_BRIGHT=$(c surface_bright); SURFACE_BRIGHT="${SURFACE_BRIGHT:-$SURFACE_CONTAINER_HIGH}"\n'
            '    PRIMARY_FIXED_DIM=$(c primary_fixed_dim); PRIMARY_FIXED_DIM="${PRIMARY_FIXED_DIM:-$PRIMARY}"\n'
            'fi'
        )
        text = replace_once(text, old_vars, new_vars, "apply-theme.sh.paletteEnv")

    if 'lucid-rs" merge-scheme' not in text:
        old_merge = (
            '        jq --slurpfile p "$PALETTE" --arg mode "$MODE" --arg image "$cur_wall" \'\n'
            '            .colors += ($p[0] | with_entries(select(.value | type == "string" and startswith("#"))\n'
            '                | .value = {dark: {color: .value}, light: {color: .value}, default: {color: .value}}))\n'
            '            | .mode = $mode | .is_dark_mode = ($mode == "dark") | .image = $image\' \\\n'
            '            "$work/scheme.json" > "$work/colours.json" 2>/dev/null; then'
        )
        new_merge = (
            '        {\n'
            '            if [[ "${LUCID_USE_PYTHON:-0}" != "1" ]] && [[ -x "$HOME/.local/bin/lucid-rs" ]]; then\n'
            '                "$HOME/.local/bin/lucid-rs" merge-scheme "$work/scheme.json" "$PALETTE" "$MODE" "$cur_wall" \\\n'
            '                    > "$work/colours.json" 2>/dev/null\n'
            '            else\n'
            '                jq --slurpfile p "$PALETTE" --arg mode "$MODE" --arg image "$cur_wall" \'\n'
            '                    .colors += ($p[0] | with_entries(select(.value | type == "string" and startswith("#"))\n'
            '                        | .value = {dark: {color: .value}, light: {color: .value}, default: {color: .value}}))\n'
            '                    | .mode = $mode | .is_dark_mode = ($mode == "dark") | .image = $image\' \\\n'
            '                    "$work/scheme.json" > "$work/colours.json" 2>/dev/null\n'
            '            fi\n'
            '        }; then'
        )
        text = replace_once(text, old_merge, new_merge, "apply-theme.sh.mergeScheme")

    return text


def patch_render_templates_sh(text: str) -> str:
    if 'lucid-rs" render-templates' not in text:
        old_head = 'set -uo pipefail\n\nUSAGE="usage: render-templates.sh'
        new_head = (
            'set -uo pipefail\n\n'
            'if [[ "${LUCID_USE_PYTHON:-0}" != "1" ]] && [[ -x "$HOME/.local/bin/lucid-rs" ]]; then\n'
            '    exec "$HOME/.local/bin/lucid-rs" render-templates "$@"\n'
            'fi\n\n'
            'USAGE="usage: render-templates.sh'
        )
        text = replace_once(text, old_head, new_head, "render-templates.sh.execRust")

    if "_lucid_app_palette_scheme()" in text:
        return text

    old_block = (
        'SHELL_OUT="$HOME/.cache/quickshell/matugen.json"\n'
        'APPS="$COLOURS"\n'
        'if [[ "$MODE" == light ]] &&\n'
        '    python3 "$HOME/.config/lucid/app-palette.py" --scheme "$COLOURS" > "$WORK/apps.json" 2>/dev/null; then\n'
        '    APPS="$WORK/apps.json"\n'
        'fi'
    )
    new_block = (
        '_lucid_app_palette_scheme() {\n'
        '    if [[ "${LUCID_USE_PYTHON:-0}" != "1" ]] && [[ -x "$HOME/.local/bin/lucid-rs" ]]; then\n'
        '        "$HOME/.local/bin/lucid-rs" app-palette --scheme "$1" 2>/dev/null && return 0\n'
        '    fi\n'
        '    python3 "$HOME/.config/lucid/app-palette.py" --scheme "$1" 2>/dev/null\n'
        '}\n'
        'SHELL_OUT="$HOME/.cache/quickshell/matugen.json"\n'
        'APPS="$COLOURS"\n'
        'if [[ "$MODE" == light ]] &&\n'
        '    _lucid_app_palette_scheme "$COLOURS" > "$WORK/apps.json"; then\n'
        '    APPS="$WORK/apps.json"\n'
        'fi'
    )
    return replace_once(text, old_block, new_block, "render-templates.sh.appPaletteScheme")


LUCID_PATCHES: list[tuple[str, Callable[[str], str]]] = [
    ("apply-theme.sh", patch_apply_theme_sh),
    ("render-templates.sh", patch_render_templates_sh),
]


def patch_set_wallpaper_sh(text: str) -> str:
    if "lucid-rs\" wall-fit" not in text:
        old_fit = (
            "make_fit_copies() {\n"
            "    # runs after the fade, niced: scales each new picture to cover the largest\n"
            "    # screen, or leaves a .orig marker when it is already close to that size\n"
            "    local img key dims sw sh tw th tmp"
        )
        new_fit = (
            "make_fit_copies() {\n"
            "    if [[ \"${LUCID_USE_PYTHON:-0}\" != \"1\" ]] && [[ -x \"$HOME/.local/bin/lucid-rs\" ]]; then\n"
            "        \"$HOME/.local/bin/lucid-rs\" wall-fit \"$FIT_DIR\" \"$FIT_SIZE\" \"$@\" && return 0\n"
            "    fi\n"
            "    # runs after the fade, niced: scales each new picture to cover the largest\n"
            "    # screen, or leaves a .orig marker when it is already close to that size\n"
            "    local img key dims sw sh tw th tmp"
        )
        text = replace_once(text, old_fit, new_fit, "set-wallpaper.sh.wallFit")

    if "lucid-rs\" wall-avg-hex" not in text:
        old_demo = (
            '    DEMO_HEX=""\n'
            "    command -v magick &>/dev/null && DEMO_HEX=$(magick \"$WALLPAPER\" -resize '1x1!' -modulate 55 -format '%[hex:u.p{0,0}]' info: 2>/dev/null | tr -dc '0-9A-Fa-f' | head -c 6 | tr a-f A-F)"
        )
        new_demo = (
            '    DEMO_HEX=""\n'
            '    if [[ "${LUCID_USE_PYTHON:-0}" != "1" ]] && [[ -x "$HOME/.local/bin/lucid-rs" ]]; then\n'
            '        DEMO_HEX=$("$HOME/.local/bin/lucid-rs" wall-avg-hex "$WALLPAPER" 2>/dev/null | tr -dc \'0-9A-Fa-f\' | head -c 6 | tr a-f A-F)\n'
            '    fi\n'
            '    [[ ${#DEMO_HEX} -eq 6 ]] || { command -v magick &>/dev/null && DEMO_HEX=$(magick "$WALLPAPER" -resize \'1x1!\' -modulate 55 -format \'%[hex:u.p{0,0}]\' info: 2>/dev/null | tr -dc \'0-9A-Fa-f\' | head -c 6 | tr a-f A-F); }'
        )
        text = replace_once(text, old_demo, new_demo, "set-wallpaper.sh.wallAvgHex")

    if "lucid-rs\" gen-pywal-palette" not in text:
        old_pywal = '        if "${LOW[@]}" "$LUCID_DIR/gen-pywal-palette.py" "$mode"; then'
        new_pywal = (
            '        if { [[ "${LUCID_USE_PYTHON:-0}" != "1" ]] && [[ -x "$HOME/.local/bin/lucid-rs" ]] \\\n'
            '                && "${LOW[@]}" "$HOME/.local/bin/lucid-rs" gen-pywal-palette "$mode"; } \\\n'
            '                || "${LOW[@]}" "$LUCID_DIR/gen-pywal-palette.py" "$mode"; then'
        )
        text = replace_once(text, old_pywal, new_pywal, "set-wallpaper.sh.genPywal")

    return text


HYPR_PATCHES: list[tuple[str, Callable[[str], str]]] = [
    ("scripts/wallpaper/set-wallpaper.sh", patch_set_wallpaper_sh),
]

MATUGEN_PATCHES: list[tuple[str, Callable[[str], str]]] = [
    ("config.toml", patch_matugen_config),
]


def apply_extra_patches(
    base_dir: Path,
    prefix: str,
    patches: list[tuple[str, Callable[[str], str]]],
    results: list[PatchResult],
    check_only: bool,
    dry_run: bool,
) -> None:
    for rel, fn in patches:
        target = base_dir / rel
        label = f"{prefix}:{rel}"
        if not target.is_file():
            results.append(PatchResult(label, "error", f"missing file: {target}"))
            continue
        original = target.read_text(encoding="utf-8")
        try:
            patched = fn(original)
        except PatchError as exc:
            results.append(PatchResult(label, "error", str(exc)))
            continue

        if patched == original:
            results.append(PatchResult(label, "already"))
        else:
            if not check_only and not dry_run:
                atomic_write(target, patched)
            results.append(PatchResult(label, "applied"))


def ensure_hypr_user_require(hypr_dir: Path, check_only: bool, dry_run: bool) -> bool:
    hl_path = hypr_dir / "hyprland.lua"
    if not hl_path.is_file():
        return False
    text = hl_path.read_text(encoding="utf-8")
    if re.search(r'^\s*(?:pcall\s*\(\s*)?require\s*\(\s*["\']hypr-user["\']\s*\)', text, re.MULTILINE):
        return False
    if check_only or dry_run:
        return True
    updated = text.rstrip() + '\n\nrequire("hypr-user")\n'
    atomic_write(hl_path, updated)
    log_line(f'Restored require("hypr-user") in {hl_path}')
    return True


def cleanup_orphaned_monitors(uid: int) -> int:
    """Terminate PPID==1 orphaned Lucid monitor helpers left by previous restarts."""
    patterns = (
        ("nmcli monitor",),
        ("pactl subscribe",),
        ("udevadm monitor", "--subsystem-match=usb/usb_device"),
        ("gsettings monitor", "org.gnome.desktop.interface", "icon-theme"),
        ("gdbus monitor", "org.freedesktop.login1"),
        ("inotifywait", "/dev/video"),
        ("wl-paste", "cliphist store"),
        ("lucid-rs",),
    )
    killed = 0
    for name in os.listdir("/proc"):
        if not name.isdigit():
            continue
        pid = int(name)
        try:
            stat_text = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8", errors="replace")
            rparen = stat_text.rfind(")")
            if rparen < 0:
                continue
            fields = stat_text[rparen + 2 :].split()
            if len(fields) < 2 or int(fields[1]) != 1:
                continue
            proc_uid = None
            for line in Path(f"/proc/{pid}/status").read_text(encoding="utf-8", errors="replace").splitlines():
                if line.startswith("Uid:"):
                    proc_uid = int(line.split()[1])
                    break
            if proc_uid != uid:
                continue
            raw_cmd = Path(f"/proc/{pid}/cmdline").read_bytes()
            cmd = raw_cmd.replace(b"\x00", b" ").decode("utf-8", errors="replace").strip()
            if any(all(tok in cmd for tok in pat) for pat in patterns):
                os.kill(pid, signal.SIGTERM)
                killed += 1
        except (OSError, ValueError):
            continue
    if killed:
        log_line(f"Cleaned up {killed} orphaned PPID=1 Lucid monitor process(es).")
    return killed


def reload_quickshell(qs_dir: Path) -> None:
    try:
        listed = subprocess.run(["qs", "list"], capture_output=True, text=True, check=False)
        running = (f"Config path: {qs_dir}/shell.qml" in listed.stdout) or (
            subprocess.run(["pgrep", "-u", str(os.getuid()), "-x", "quickshell"], capture_output=True, check=False).returncode == 0
        )
    except FileNotFoundError:
        running = False

    if not running:
        log_line("Quickshell is not running; skipping reload.")
        return

    time.sleep(0.5)
    uid = str(os.getuid())
    kill_res = subprocess.run(["qs", "kill", "-p", str(qs_dir)], capture_output=True, check=False)
    if kill_res.returncode != 0:
        subprocess.run(["pkill", "-TERM", "-u", uid, "-x", "quickshell"], capture_output=True, check=False)

    def any_qs_alive() -> bool:
        return subprocess.run(["pgrep", "-u", uid, "-x", "quickshell"], capture_output=True, check=False).returncode == 0

    for _ in range(25):
        if not any_qs_alive():
            break
        time.sleep(0.1)

    if any_qs_alive():
        subprocess.run(["pkill", "-TERM", "-u", uid, "-x", "quickshell"], capture_output=True, check=False)
        for _ in range(15):
            if not any_qs_alive():
                break
            time.sleep(0.1)

    if any_qs_alive():
        subprocess.run(["pkill", "-KILL", "-u", uid, "-x", "quickshell"], capture_output=True, check=False)
        for _ in range(15):
            if not any_qs_alive():
                break
            time.sleep(0.1)

    cleanup_orphaned_monitors(os.getuid())

    cmd = ["bash", str(LAUNCH_SHELL)] if LAUNCH_SHELL.is_file() else ["quickshell"]
    with open(os.devnull, "w", encoding="utf-8") as devnull:
        subprocess.Popen(
            cmd,
            stdin=subprocess.DEVNULL,
            stdout=devnull,
            stderr=devnull,
            start_new_session=True,
        )
    log_line(f"Restarted Quickshell via {' '.join(cmd)}")


def main() -> int:
    parser = argparse.ArgumentParser(description="Apply persistent Lucid QML customizations.")
    parser.add_argument("--quickshell-dir", type=Path, default=DEFAULT_QS_DIR)
    parser.add_argument("--hypr-dir", type=Path, default=DEFAULT_HYPR_DIR)
    parser.add_argument("--lucid-dir", type=Path, default=DEFAULT_LUCID_DIR)
    parser.add_argument("--check", action="store_true", help="Exit 0 if all patches already applied, 1 otherwise")
    parser.add_argument("--dry-run", action="store_true", help="Test patches without writing files")
    parser.add_argument("--reload", action="store_true", help="Always reload Quickshell after applying")
    parser.add_argument("--reload-if-changed", action="store_true", help="Reload Quickshell if files changed")
    parser.add_argument("--skip-hypr-check", action="store_true")
    args = parser.parse_args()

    qs_dir: Path = args.quickshell_dir
    lucid_dir: Path = args.lucid_dir
    results: list[PatchResult] = []
    changed_count = 0

    for rel, fn in PATCHES:
        target = qs_dir / rel
        if not target.is_file():
            results.append(PatchResult(rel, "error", f"missing file: {target}"))
            continue
        original = target.read_text(encoding="utf-8")
        try:
            patched = fn(original)
        except PatchError as exc:
            results.append(PatchResult(rel, "error", str(exc)))
            continue

        if patched == original:
            results.append(PatchResult(rel, "already"))
        else:
            changed_count += 1
            if not args.check and not args.dry_run:
                atomic_write(target, patched)
            results.append(PatchResult(rel, "applied"))

    if qs_dir == DEFAULT_QS_DIR or lucid_dir != DEFAULT_LUCID_DIR:
        apply_extra_patches(lucid_dir, "lucid", LUCID_PATCHES, results, args.check, args.dry_run)
    if qs_dir == DEFAULT_QS_DIR or args.hypr_dir != DEFAULT_HYPR_DIR:
        apply_extra_patches(args.hypr_dir, "hypr", HYPR_PATCHES, results, args.check, args.dry_run)
    if qs_dir == DEFAULT_QS_DIR and DEFAULT_MATUGEN_DIR.is_dir():
        apply_extra_patches(DEFAULT_MATUGEN_DIR, "matugen", MATUGEN_PATCHES, results, args.check, args.dry_run)

    hypr_changed = False
    if not args.skip_hypr_check and qs_dir == DEFAULT_QS_DIR:
        hypr_changed = ensure_hypr_user_require(args.hypr_dir, args.check, args.dry_run)

    nautilus_changed: list[str] = []
    if qs_dir == DEFAULT_QS_DIR:
        nautilus_changed = ensure_nautilus(check_only=args.check, dry_run=args.dry_run)

    custom_changed: list[str] = []
    try:
        custom_changed = ensure_custom_files(qs_dir, check_only=args.check, dry_run=args.dry_run)
        changed_count += len(custom_changed)
    except PatchError as exc:
        results.append(PatchResult("custom_files", "error", str(exc)))

    errors = [r for r in results if r.status == "error"]
    applied = [r for r in results if r.status == "applied"]
    already = [r for r in results if r.status == "already"]

    for r in errors:
        log_line(f"ERROR {r.relpath}: {r.detail}")
    for r in applied:
        mode_tag = "DRY-RUN" if args.dry_run else ("NEEDS-PATCH" if args.check else "APPLIED")
        log_line(f"{mode_tag} {r.relpath}")
    for item in nautilus_changed:
        mode_tag = "DRY-RUN" if args.dry_run else ("NEEDS-PATCH" if args.check else "APPLIED")
        log_line(f"{mode_tag} nautilus:{item}")
    for item in custom_changed:
        mode_tag = "DRY-RUN" if args.dry_run else ("NEEDS-PATCH" if args.check else "APPLIED")
        log_line(f"{mode_tag} custom:{item}")

    if not applied and not errors and not hypr_changed and not nautilus_changed and not custom_changed:
        if args.dry_run or args.check:
            print(f"All {len(already)} files already patched cleanly.")
        if args.reload and not args.dry_run and not args.check and qs_dir == DEFAULT_QS_DIR:
            reload_quickshell(qs_dir)
        return 0

    if args.check:
        print(f"Summary: {len(applied)} need patch, {len(already)} already patched, {len(errors)} errors.")
        return 1

    print(f"Summary: {len(applied)} applied, {len(already)} already patched, {len(errors)} errors.")

    if errors:
        return 2

    if hypr_changed and not args.dry_run:
        subprocess.run(["hyprctl", "reload"], capture_output=True, check=False)

    if (args.reload or (args.reload_if_changed and changed_count > 0)) and not args.dry_run and qs_dir == DEFAULT_QS_DIR:
        reload_quickshell(qs_dir)

    return 0


if __name__ == "__main__":
    sys.exit(main())
