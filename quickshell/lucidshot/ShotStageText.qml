import QtQuick
import QtQuick.Effects
import Quickshell
import Quickshell.Io
import qs
import qs.lucidui

// In-place Material You character-level OCR selector directly over ShotStage's
// selected region. Works like browser / Live Text selection: drag across any
// characters (even mid-word), double-click a word, triple-click a line,
// Shift-click to extend, Ctrl+C to copy without closing, Enter to copy & close.
Item {
    id: root

    property var stage: null
    property int requestId: 0
    property string viewPath: ""
    property int imgW: 0
    property int imgH: 0
    property string fullText: ""
    property var chars: []
    property var lines: []
    property var words: []
    property var codes: []
    property int anchorCaret: -1
    property int focusCaret: -1
    property int hoverLine: -1
    property bool copiedFlash: false
    property string copiedMessage: "Скопировано!"

    readonly property bool active: root.stage !== null && root.stage.phase === "textpick"
    readonly property string boxesScript: Qt.resolvedUrl("ocr_boxes.py").toString().replace("file://", "")
    readonly property string upstreamOcrScript: Qt.resolvedUrl("ocr.py").toString().replace("file://", "")
    readonly property string pickerRunDir: (Quickshell.env("XDG_RUNTIME_DIR") || "/tmp") + "/lucid-shot/ocr-picker"
    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"
    property bool rustOcrFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"
    property var lastOcrArgs: []

    readonly property int selStart: (root.anchorCaret >= 0 && root.focusCaret >= 0 && root.anchorCaret !== root.focusCaret)
        ? Math.min(root.anchorCaret, root.focusCaret)
        : -1
    readonly property int selEnd: (root.anchorCaret >= 0 && root.focusCaret >= 0 && root.anchorCaret !== root.focusCaret)
        ? (Math.max(root.anchorCaret, root.focusCaret) - 1)
        : -1
    readonly property int selectedCount: (root.selStart >= 0 && root.selEnd >= root.selStart)
        ? (root.selEnd - root.selStart + 1)
        : 0

    readonly property string selectedText: {
        const s0 = root.selStart;
        const s1 = root.selEnd;
        const cs = root.chars;
        const ls = root.lines;
        if (s0 < 0 || s1 < s0 || !cs || cs.length === 0 || !ls || ls.length === 0)
            return "";
        const lineChunks = [];
        for (let li = 0; li < ls.length; li++) {
            const ln = ls[li];
            if (s1 < ln.start || s0 > ln.end)
                continue;
            const a = Math.max(ln.start, s0);
            const b = Math.min(ln.end, s1);
            let buf = "";
            for (let ci = a; ci <= b; ci++)
                buf += cs[ci].ch;
            if (buf.length > 0)
                lineChunks.push(buf);
        }
        return lineChunks.join("\n");
    }

    visible: root.active
    anchors.fill: parent

    function reset() {
        ocrProc.running = false;
        copiedTimer.stop();
        root.requestId++;
        root.viewPath = "";
        root.imgW = 0;
        root.imgH = 0;
        root.fullText = "";
        root.chars = [];
        root.lines = [];
        root.words = [];
        root.codes = [];
        root.anchorCaret = -1;
        root.focusCaret = -1;
        root.hoverLine = -1;
        root.copiedFlash = false;
    }

    function startSelection() {
        const s = root.stage;
        if (!s || !s.hasSel || s.basePath === "")
            return;

        s.readFrom = s.phase === "mark" ? "mark" : "select";
        s.phase = "read";

        root.reset();
        root.requestId++;
        const req = root.requestId;

        const px = Math.max(0, Math.round((s.selX - s.baseRect.x) * s.ratio));
        const py = Math.max(0, Math.round((s.selY - s.baseRect.y) * s.ratio));
        const pw = Math.max(1, Math.round(s.selW * s.ratio));
        const ph = Math.max(1, Math.round(s.selH * s.ratio));
        const geom = px + "," + py + "," + pw + "," + ph;
        const lang = s.engine ? s.engine.ocrLang() : (Prefs.shotOcrLang || "eng+rus");

        ocrProc.activeReqId = req;
        ocrProc.drained = false;
        ocrProc.ended = false;
        ocrProc.lastExitCode = 0;
        root.lastOcrArgs = [s.basePath, geom, lang, root.pickerRunDir, root.upstreamOcrScript];
        ocrProc.command = root.rustOcrFallback ? ["python3", root.boxesScript].concat(root.lastOcrArgs) : [root.rustBin, "ocr-boxes"].concat(root.lastOcrArgs);
        ocrProc.running = true;
    }

    function goBack() {
        const s = root.stage;
        root.reset();
        if (!s)
            return;
        if (s.readFrom === "mark") {
            s.phase = "mark";
        } else {
            s.clearSel();
            s.phase = "select";
        }
        s.forceActiveFocus();
    }

    function openInModal() {
        const s = root.stage;
        if (!s || !s.textPicker)
            return;
        const payload = {
            "status": "ok",
            "image": root.viewPath,
            "width": root.imgW,
            "height": root.imgH,
            "fullText": root.fullText,
            "chars": root.chars,
            "lines": root.lines,
            "words": root.words,
            "codes": root.codes,
            "anchorCaret": root.anchorCaret,
            "focusCaret": root.focusCaret
        };
        const scr = s.screenName;
        root.reset();
        s.textPicker.openFromResult(payload, scr);
        s.finished();
    }

    function copyTextUtf8(txt) {
        if (!txt || txt.length === 0)
            return false;
        Quickshell.execDetached(["sh", "-c", "printf '%s' \"$1\" | wl-copy --type 'text/plain;charset=utf-8' >/dev/null 2>&1", "sh", String(txt)]);
        return true;
    }

    function flashCopied(msg) {
        root.copiedMessage = msg || "Скопировано!";
        root.copiedFlash = true;
        copiedTimer.restart();
    }

    function copySelected(andClose) {
        const hasSel = root.selectedText.length > 0;
        let payload = root.selectedText;
        if (!hasSel) {
            if (!andClose)
                return root.copyAll(false);
            payload = root.fullText !== "" ? root.fullText : root.codes.join("\n");
        }
        if (!payload || payload.length === 0)
            return false;

        root.copyTextUtf8(payload);
        if (andClose) {
            const s = root.stage;
            const msg = hasSel ? ("Скопировано (" + root.selectedCount + " симв.)") : "Весь текст скопирован";
            root.reset();
            if (s) {
                s.notify("copy", msg, false);
                s.closeRequested();
            }
        } else {
            root.flashCopied(hasSel ? ("Скопировано (" + root.selectedCount + " симв.)") : "Весь текст скопирован");
        }
        return true;
    }

    function copyAll(andClose) {
        const payload = root.fullText !== "" ? root.fullText : root.codes.join("\n");
        if (!payload || payload.length === 0)
            return false;

        root.copyTextUtf8(payload);
        if (andClose) {
            const s = root.stage;
            root.reset();
            if (s) {
                s.notify("copy", "Весь текст скопирован", false);
                s.closeRequested();
            }
        } else {
            root.flashCopied("Весь текст скопирован");
        }
        return true;
    }

    function copyCode(code) {
        if (!code || code === "")
            return;
        root.copyTextUtf8(code);
        root.flashCopied("Код скопирован");
    }

    function selectAll() {
        if (!root.chars || root.chars.length === 0)
            return;
        root.anchorCaret = 0;
        root.focusCaret = root.chars.length;
    }

    function clearSelection() {
        root.anchorCaret = -1;
        root.focusCaret = -1;
    }

    function selectWord(wordIdx) {
        if (wordIdx < 0 || wordIdx >= root.words.length)
            return;
        const w = root.words[wordIdx];
        root.anchorCaret = w.start;
        root.focusCaret = w.end + 1;
    }

    function selectLine(lineIdx) {
        if (lineIdx < 0 || lineIdx >= root.lines.length)
            return;
        const ln = root.lines[lineIdx];
        root.anchorCaret = ln.start;
        root.focusCaret = ln.end + 1;
    }

    function handleKey(e) {
        const ctrl = (e.modifiers & Qt.ControlModifier) !== 0;
        e.accepted = true;

        if (ctrl && e.key === Qt.Key_C) {
            root.copySelected(false);
            return;
        }
        if (ctrl && e.key === Qt.Key_A) {
            root.selectAll();
            return;
        }
        if (e.key === Qt.Key_Return || e.key === Qt.Key_Enter) {
            root.copySelected(true);
            return;
        }
        if (e.key === Qt.Key_Backspace || e.key === Qt.Key_Delete) {
            if (root.selectedCount > 0)
                root.clearSelection();
            else
                root.goBack();
            return;
        }
    }

    Timer {
        id: copiedTimer

        interval: 1600
        onTriggered: root.copiedFlash = false
    }

    Process {
        id: ocrProc

        property int activeReqId: 0
        property bool drained: false
        property bool ended: false
        property int lastExitCode: 0

        function settle() {
            if (!ocrProc.drained || !ocrProc.ended)
                return;

            ocrProc.drained = false;
            ocrProc.ended = false;
            const s = root.stage;
            if (!s || ocrProc.activeReqId !== root.requestId || s.phase !== "read")
                return;

            let res = null;
            try {
                res = JSON.parse(ocrOut.text);
            } catch (e) {
                if (!root.rustOcrFallback && root.lastOcrArgs.length >= 4) {
                    root.rustOcrFallback = true;
                    ocrProc.command = ["python3", root.boxesScript].concat(root.lastOcrArgs);
                    ocrProc.running = true;
                    return;
                }
                s.notify("warning", I18n.tr("The text could not be read"), true);
                root.goBack();
                return;
            }
            if (!root.rustOcrFallback && ocrProc.lastExitCode !== 0 && root.lastOcrArgs.length >= 4) {
                root.rustOcrFallback = true;
                ocrProc.command = ["python3", root.boxesScript].concat(root.lastOcrArgs);
                ocrProc.running = true;
                return;
            }

            const st = res.status || "fail";
            if (st === "ok") {
                const cs = Array.isArray(res.chars) ? res.chars : [];
                const ls = Array.isArray(res.lines) ? res.lines : [];
                const ws = Array.isArray(res.words) ? res.words : [];
                const cds = Array.isArray(res.codes) ? res.codes : [];
                if (cs.length === 0 && cds.length === 0) {
                    s.notify("search_off", I18n.tr("No text found there"), false);
                    root.goBack();
                    return;
                }
                root.viewPath = String(res.image || "");
                root.imgW = Number(res.width) || 0;
                root.imgH = Number(res.height) || 0;
                root.fullText = String(res.fullText || "");
                root.chars = cs;
                root.lines = ls;
                root.words = ws;
                root.codes = cds;
                s.phase = "textpick";
                s.forceActiveFocus();
                return;
            }

            if (st === "notool") {
                s.notify("warning", I18n.tr("Install tesseract to copy text"), true);
                root.reset();
                s.closeRequested();
                return;
            }

            s.notify(st === "empty" ? "search_off" : "warning", st === "empty" ? I18n.tr("No text found there") : I18n.tr("The text could not be read"), st !== "empty");
            root.goBack();
        }

        onStarted: {
            ocrProc.drained = false;
            ocrProc.ended = false;
            ocrProc.lastExitCode = 0;
        }
        onExited: (code) => {
            ocrProc.lastExitCode = code;
            ocrProc.ended = true;
            ocrProc.settle();
        }

        stdout: StdioCollector {
            id: ocrOut

            onStreamFinished: {
                ocrProc.drained = true;
                ocrProc.settle();
            }
        }
    }

    // Backdrop outside the selected zone: left click clears selection, right goes back
    MouseArea {
        anchors.fill: parent
        acceptedButtons: Qt.LeftButton | Qt.RightButton
        onPressed: (mouse) => {
            if (root.stage)
                root.stage.forceActiveFocus();
            if (mouse.button === Qt.RightButton)
                root.goBack();
            else
                root.clearSelection();
        }
    }

    // Per-line subtle backdrop + continuous character selection bands right over the frozen pixels
    Item {
        id: zone

        x: root.stage ? root.stage.selX : 0
        y: root.stage ? root.stage.selY : 0
        width: root.stage ? root.stage.selW : 0
        height: root.stage ? root.stage.selH : 0
        clip: true

        Repeater {
            model: root.lines

            Item {
                id: lineItem

                required property var modelData
                required property int index

                readonly property bool hasSelection: root.selStart >= 0 && root.selEnd >= modelData.start && root.selStart <= modelData.end
                readonly property var bandRange: {
                    if (!hasSelection)
                        return { "x": 0, "w": 0 };
                    const cs = root.chars;
                    const a = Math.max(modelData.start, root.selStart);
                    const b = Math.min(modelData.end, root.selEnd);
                    let mn = cs[a].x0;
                    let mx = cs[a].x1;
                    for (let i = a + 1; i <= b; i++) {
                        if (cs[i].x0 < mn)
                            mn = cs[i].x0;
                        if (cs[i].x1 > mx)
                            mx = cs[i].x1;
                    }
                    const px0 = mn * zone.width;
                    const px1 = Math.max(px0 + Theme.dp(2), mx * zone.width);
                    return { "x": px0 - lineItem.x, "w": px1 - px0 };
                }

                x: modelData.x * zone.width
                y: modelData.y * zone.height
                width: Math.max(Theme.dp(4), modelData.w * zone.width)
                height: Math.max(Theme.dp(8), modelData.h * zone.height)

                Rectangle {
                    anchors.fill: parent
                    anchors.margins: -Theme.dp(2)
                    radius: Theme.dp(4)
                    color: root.hoverLine === lineItem.index
                        ? Theme.alpha(Theme.primary, 0.14)
                        : Theme.alpha(Theme.primary, 0.06)
                    border.width: root.hoverLine === lineItem.index ? 1 : 0
                    border.color: Theme.alpha(Theme.primary, 0.32)

                    Behavior on color {
                        enabled: !Theme.paletteSwap

                        ColorAnimation {
                            duration: Theme.durQuick
                        }
                    }
                }

                Rectangle {
                    visible: lineItem.hasSelection && lineItem.bandRange.w > 0
                    x: lineItem.bandRange.x
                    y: -Theme.dp(2)
                    width: lineItem.bandRange.w
                    height: lineItem.height + Theme.dp(4)
                    radius: Theme.dp(3)
                    color: Theme.alpha(Theme.primary, 0.38)
                }
            }
        }

        MouseArea {
            id: zoneMouse

            property real pressX: 0
            property real pressY: 0
            property bool didDrag: false
            property bool shiftHeld: false
            property bool suppressNextRelease: false
            property double lastDblMs: 0
            property real lastDblX: 0
            property real lastDblY: 0

            function lineAt(mx, my) {
                const ls = root.lines;
                const padX = Theme.dp(6);
                const padY = Theme.dp(4);
                for (let i = 0; i < ls.length; i++) {
                    const lx = ls[i].x * zone.width - padX;
                    const ly = ls[i].y * zone.height - padY;
                    const lw = ls[i].w * zone.width + padX * 2;
                    const lh = ls[i].h * zone.height + padY * 2;
                    if (mx >= lx && mx <= lx + lw && my >= ly && my <= ly + lh)
                        return i;
                }
                return -1;
            }

            function wordAt(mx, my) {
                const ws = root.words;
                const padX = Theme.dp(3);
                const padY = Theme.dp(4);
                for (let i = 0; i < ws.length; i++) {
                    const wx = ws[i].x * zone.width - padX;
                    const wy = ws[i].y * zone.height - padY;
                    const ww = ws[i].w * zone.width + padX * 2;
                    const wh = ws[i].h * zone.height + padY * 2;
                    if (mx >= wx && mx <= wx + ww && my >= wy && my <= wy + wh)
                        return i;
                }
                return -1;
            }

            function caretAt(mx, my) {
                const ls = root.lines;
                const cs = root.chars;
                if (!ls || ls.length === 0 || !cs || cs.length === 0)
                    return -1;

                const padY = Theme.dp(4);
                let targetLine = -1;
                let bestScore = 1e18;

                // Prefer lines whose vertical band contains my; fall back to vertically closest line
                for (let i = 0; i < ls.length; i++) {
                    const lx0 = ls[i].x * zone.width;
                    const lx1 = (ls[i].x + ls[i].w) * zone.width;
                    const ly0 = ls[i].y * zone.height - padY;
                    const ly1 = (ls[i].y + ls[i].h) * zone.height + padY;
                    const dy = my < ly0 ? (ly0 - my) : (my > ly1 ? my - ly1 : 0);
                    const dx = mx < lx0 ? (lx0 - mx) : (mx > lx1 ? mx - lx1 : 0);
                    const score = dy * dy * 16.0 + dx;
                    if (score < bestScore) {
                        bestScore = score;
                        targetLine = i;
                    }
                }

                if (targetLine < 0)
                    return -1;

                const ln = ls[targetLine];
                if (mx <= cs[ln.start].x0 * zone.width)
                    return ln.start;
                if (mx >= cs[ln.end].x1 * zone.width)
                    return ln.end + 1;

                for (let ci = ln.start; ci <= ln.end; ci++) {
                    const midX = (cs[ci].x0 + cs[ci].x1) * 0.5 * zone.width;
                    if (mx < midX)
                        return ci;
                }
                return ln.end + 1;
            }

            anchors.fill: parent
            hoverEnabled: true
            acceptedButtons: Qt.LeftButton | Qt.RightButton
            cursorShape: root.hoverLine >= 0 ? Qt.IBeamCursor : Qt.CrossCursor

            onExited: root.hoverLine = -1

            onPressed: (mouse) => {
                mouse.accepted = true;
                if (root.stage)
                    root.stage.forceActiveFocus();
                if (mouse.button === Qt.RightButton) {
                    root.goBack();
                    return;
                }

                const now = Date.now();
                if (now - lastDblMs <= 450
                    && Math.abs(mouse.x - lastDblX) <= Theme.dp(12)
                    && Math.abs(mouse.y - lastDblY) <= Theme.dp(12)) {
                    const li = lineAt(mouse.x, mouse.y);
                    if (li >= 0) {
                        root.selectLine(li);
                        suppressNextRelease = true;
                        lastDblMs = 0;
                        return;
                    }
                }

                suppressNextRelease = false;
                pressX = mouse.x;
                pressY = mouse.y;
                didDrag = false;
                shiftHeld = (mouse.modifiers & Qt.ShiftModifier) !== 0;

                const c = caretAt(mouse.x, mouse.y);
                if (c < 0)
                    return;

                if (shiftHeld && root.anchorCaret >= 0) {
                    root.focusCaret = c;
                } else {
                    root.anchorCaret = c;
                    root.focusCaret = c;
                }
            }

            onPositionChanged: (mouse) => {
                root.hoverLine = lineAt(mouse.x, mouse.y);
                if (!pressed || mouse.button === Qt.RightButton || suppressNextRelease)
                    return;

                if (!didDrag) {
                    if (Math.abs(mouse.x - pressX) + Math.abs(mouse.y - pressY) < Theme.dp(3))
                        return;
                    didDrag = true;
                }

                const c = caretAt(mouse.x, mouse.y);
                if (c >= 0)
                    root.focusCaret = c;
            }

            onDoubleClicked: (mouse) => {
                if (mouse.button !== Qt.LeftButton)
                    return;
                lastDblMs = Date.now();
                lastDblX = mouse.x;
                lastDblY = mouse.y;

                const wi = wordAt(mouse.x, mouse.y);
                if (wi >= 0) {
                    root.selectWord(wi);
                    suppressNextRelease = true;
                    return;
                }
                const li = lineAt(mouse.x, mouse.y);
                if (li >= 0) {
                    root.selectLine(li);
                    suppressNextRelease = true;
                }
            }

            onReleased: (mouse) => {
                if (mouse.button === Qt.RightButton)
                    return;
                if (suppressNextRelease) {
                    suppressNextRelease = false;
                    return;
                }
                if (!didDrag && !shiftHeld) {
                    root.clearSelection();
                }
            }
        }
    }

    // Toolbar positioning matching ShotStage / ShotToolbar metrics
    readonly property int barPad: Theme.dp(28)
    readonly property int barBodyH: Theme.dp(64)
    readonly property real barLowY: (root.stage ? root.stage.height - root.stage.dockBand : root.height) - Theme.dp(40) - barBodyH - barPad
    readonly property real barHighY: Theme.dp(24) - barPad
    readonly property bool barHigh: {
        const s = root.stage;
        if (!s || !s.hasSel)
            return false;
        const reachesLow = s.selY + s.selH > root.barLowY + root.barPad - Theme.dp(16);
        const clearHigh = s.selY > root.barHighY + root.barPad + root.barBodyH + Theme.dp(16);
        return reachesLow && clearHigh;
    }

    // Floating QR/Barcode + Live selected preview strip
    Column {
        id: floatingStrip

        anchors.horizontalCenter: parent.horizontalCenter
        y: root.barHigh
            ? (barContainer.y + barContainer.barOffset + root.barBodyH + Theme.dp(10))
            : (barContainer.y + barContainer.barOffset - height - Theme.dp(10))
        spacing: Theme.dp(8)
        visible: root.codes.length > 0 || root.selectedCount > 0 || root.copiedFlash

        Row {
            anchors.horizontalCenter: parent.horizontalCenter
            visible: root.codes.length > 0
            spacing: Theme.dp(8)

            Repeater {
                model: root.codes

                Chip {
                    required property string modelData

                    kind: "assist"
                    icon: "crop_free"
                    text: modelData
                    onClicked: root.copyCode(modelData)
                }
            }
        }

        Rectangle {
            id: previewPill

            anchors.horizontalCenter: parent.horizontalCenter
            visible: root.selectedCount > 0 || root.copiedFlash
            height: Theme.dp(40)
            width: Math.min(root.width - Theme.dp(64), previewRow.implicitWidth + Theme.dp(24))
            radius: Theme.radiusPill
            color: Theme.surfaceContainer
            border.width: 1
            border.color: Theme.alpha(Theme.outline, 0.35)

            MouseArea {
                anchors.fill: parent
                onPressed: (m) => { m.accepted = true; }
            }

            Row {
                id: previewRow

                anchors.centerIn: parent
                spacing: Theme.dp(10)

                Rectangle {
                    anchors.verticalCenter: parent.verticalCenter
                    height: Theme.dp(26)
                    width: badgeRow.implicitWidth + Theme.dp(16)
                    radius: Theme.radiusPill
                    color: Theme.primaryContainer

                    Row {
                        id: badgeRow

                        anchors.centerIn: parent
                        spacing: Theme.dp(5)

                        Icon {
                            anchors.verticalCenter: parent.verticalCenter
                            name: root.copiedFlash ? "check" : "content_copy"
                            size: Theme.dp(14)
                            color: Theme.fgPrimaryContainer
                        }

                        LText {
                            anchors.verticalCenter: parent.verticalCenter
                            role: "labelMedium"
                            tabular: true
                            color: Theme.fgPrimaryContainer
                            text: root.copiedFlash
                                ? root.copiedMessage
                                : (root.selectedCount + " симв.")
                        }
                    }
                }

                LText {
                    anchors.verticalCenter: parent.verticalCenter
                    visible: root.selectedText !== ""
                    role: "bodyMedium"
                    color: Theme.text
                    elide: Text.ElideRight
                    width: Math.min(implicitWidth, root.width - Theme.dp(240))
                    text: root.selectedText.replace(/\n+/g, " ↵ ")
                }
            }
        }
    }

    // Material You expressive pill toolbar + FAB matching ShotToolbar
    Item {
        id: barContainer

        readonly property real barOffset: root.barPad

        x: Math.round((root.width - width) / 2)
        y: root.barHigh ? root.barHighY : root.barLowY
        width: pill.width + Theme.dp(8) + fab.width + root.barPad * 2
        height: root.barBodyH + root.barPad * 2

        Behavior on y {
            NumberAnimation {
                duration: Theme.durDefaultSpatial
                easing.type: Easing.Bezier
                easing.bezierCurve: Theme.curveDefaultSpatial
            }
        }

        RectangularShadow {
            anchors.fill: pill
            radius: pill.radius
            blur: Theme.dp(20)
            offset.y: Theme.dp(4)
            color: Theme.alpha(Theme.shadow, Theme.isLight ? 0.18 : 0.4)
        }

        Rectangle {
            id: pill

            x: root.barPad
            y: root.barPad
            width: btnRow.implicitWidth + Theme.dp(16)
            height: root.barBodyH
            radius: height / 2
            color: Theme.surfaceContainer

            MouseArea {
                anchors.fill: parent
                onPressed: (m) => { m.accepted = true; }
            }

            Row {
                id: btnRow

                x: Theme.dp(8)
                anchors.verticalCenter: parent.verticalCenter
                spacing: Theme.dp(4)

                ShotButton {
                    anchors.verticalCenter: parent.verticalCenter
                    icon: "arrow_back"
                    tip: "Назад (ПКМ)"
                    tipAbove: !root.barHigh
                    onClicked: root.goBack()
                }

                Rectangle {
                    anchors.verticalCenter: parent.verticalCenter
                    width: 1
                    height: Theme.dp(24)
                    color: Theme.alpha(Theme.outline, 0.7)
                }

                ShotButton {
                    anchors.verticalCenter: parent.verticalCenter
                    icon: "select_all"
                    tip: "Выбрать всё (Ctrl+A)"
                    tipAbove: !root.barHigh
                    disabled: root.chars.length === 0
                    onClicked: root.selectAll()
                }

                ShotButton {
                    anchors.verticalCenter: parent.verticalCenter
                    icon: "clear_all"
                    tip: "Снять выделение"
                    tipAbove: !root.barHigh
                    disabled: root.selectedCount === 0
                    onClicked: root.clearSelection()
                }

                ShotButton {
                    anchors.verticalCenter: parent.verticalCenter
                    icon: "notes"
                    tip: "Копировать весь текст"
                    tipAbove: !root.barHigh
                    disabled: root.fullText === "" && root.codes.length === 0
                    onClicked: root.copyAll(true)
                }

                ShotButton {
                    anchors.verticalCenter: parent.verticalCenter
                    visible: root.stage !== null && root.stage.textPicker !== null
                    icon: "edit"
                    tip: "Открыть в редакторе (править / уточнить)"
                    tipAbove: !root.barHigh
                    onClicked: root.openInModal()
                }

                ShotButton {
                    anchors.verticalCenter: parent.verticalCenter
                    icon: "close"
                    tip: "Закрыть (Esc)"
                    tipAbove: !root.barHigh
                    onClicked: {
                        if (root.stage)
                            root.stage.close();
                    }
                }
            }
        }

        ShotFab {
            id: fab

            x: pill.x + pill.width + Theme.dp(8)
            anchors.verticalCenter: pill.verticalCenter
            icon: "content_copy"
            fill: Theme.primary
            ink: Theme.fgPrimary
            tipAbove: !root.barHigh
            tip: root.selectedCount > 0
                ? ("Копировать выбранное (" + root.selectedCount + " симв.) (Enter)")
                : "Копировать весь текст (Enter)"
            onClicked: root.copySelected(true)
        }
    }
}
