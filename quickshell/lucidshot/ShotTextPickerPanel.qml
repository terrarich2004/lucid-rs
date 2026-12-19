import QtQuick
import Quickshell
import Quickshell.Io
import Quickshell.Wayland
import qs
import qs.lucidui

// Interactive Material You character-level OCR modal for LucidShot.
// Supports post-capture cards and edit handoff from ShotStageText:
// drag across any characters (even mid-word), 2x-click word, 3x-click line,
// refine in the editable preview box, Ctrl+C copy without closing, Enter copy & close.
PanelWindow {
    id: picker

    property var engine: null
    property bool open: false
    property bool loading: false
    property string status: "" // "" | "ok" | "empty" | "notool" | "fail"
    property string imagePath: ""
    property int imgW: 0
    property int imgH: 0
    property string fullText: ""
    property var chars: []
    property var lines: []
    property var words: []
    property var codes: []
    property int anchorCaret: -1
    property int focusCaret: -1
    property int requestId: 0
    property int hoverLine: -1
    property bool copiedFlash: false
    property string copiedMessage: "Скопировано!"
    property bool _syncingEdit: false

    signal notify(string icon, string text, bool warn)

    readonly property url imageUrl: picker.imagePath === "" ? "" : (picker.engine ? picker.engine.fileUrl(picker.imagePath) : ("file://" + encodeURI(picker.imagePath)))
    readonly property string boxesScript: Qt.resolvedUrl("ocr_boxes.py").toString().replace("file://", "")
    readonly property string upstreamOcrScript: Qt.resolvedUrl("ocr.py").toString().replace("file://", "")
    readonly property string pickerRunDir: (Quickshell.env("XDG_RUNTIME_DIR") || "/tmp") + "/lucid-shot/ocr-picker"
    readonly property string rustBin: Quickshell.env("HOME") + "/.local/bin/lucid-rs"
    property bool rustOcrFallback: Quickshell.env("LUCID_USE_PYTHON") === "1"
    property var lastOcrArgs: []

    readonly property int selStart: (picker.anchorCaret >= 0 && picker.focusCaret >= 0 && picker.anchorCaret !== picker.focusCaret)
        ? Math.min(picker.anchorCaret, picker.focusCaret)
        : -1
    readonly property int selEnd: (picker.anchorCaret >= 0 && picker.focusCaret >= 0 && picker.anchorCaret !== picker.focusCaret)
        ? (Math.max(picker.anchorCaret, picker.focusCaret) - 1)
        : -1
    readonly property int selectedCount: (picker.selStart >= 0 && picker.selEnd >= picker.selStart)
        ? (picker.selEnd - picker.selStart + 1)
        : 0

    readonly property string selectedText: {
        const s0 = picker.selStart;
        const s1 = picker.selEnd;
        const cs = picker.chars;
        const ls = picker.lines;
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

    onSelectedTextChanged: picker.syncPreviewFromSelection()

    function screenForName(name) {
        if (name && name !== "") {
            const match = Quickshell.screens.find((s) => s.name === name);
            if (match)
                return match;
        }
        return Monitors.focusedScreen || null;
    }

    function openFromFrame(srcPath, cropRect, screenName) {
        if (!srcPath || srcPath === "") {
            picker.notify("warning", "Не удалось открыть изображение для OCR", true);
            return;
        }

        const scr = picker.screenForName(screenName);
        if (scr)
            picker.screen = scr;

        ocrProc.running = false;
        copiedTimer.stop();

        picker.requestId++;
        const req = picker.requestId;

        picker.loading = true;
        picker.status = "";
        picker.imagePath = "";
        picker.imgW = 0;
        picker.imgH = 0;
        picker.fullText = "";
        picker.chars = [];
        picker.lines = [];
        picker.words = [];
        picker.codes = [];
        picker.anchorCaret = -1;
        picker.focusCaret = -1;
        picker.hoverLine = -1;
        picker.copiedFlash = false;
        picker._syncingEdit = true;
        previewEdit.text = "";
        picker._syncingEdit = false;

        let geom = "";
        if (cropRect && cropRect.w > 0 && cropRect.h > 0) {
            geom = Math.max(0, Math.round(cropRect.x)) + "," + Math.max(0, Math.round(cropRect.y)) + "," + Math.max(1, Math.round(cropRect.w)) + "," + Math.max(1, Math.round(cropRect.h));
        }
        const lang = picker.engine ? picker.engine.ocrLang() : (Prefs.shotOcrLang || "eng+rus");

        picker.open = true;
        focusTimer.restart();

        ocrProc.activeReqId = req;
        ocrProc.drained = false;
        ocrProc.ended = false;
        ocrProc.lastExitCode = 0;
        picker.lastOcrArgs = [srcPath, geom, lang, picker.pickerRunDir, picker.upstreamOcrScript];
        ocrProc.command = picker.rustOcrFallback ? ["python3", picker.boxesScript].concat(picker.lastOcrArgs) : [picker.rustBin, "ocr-boxes"].concat(picker.lastOcrArgs);
        ocrProc.running = true;
    }

    function openFromFile(filePath, screenName) {
        picker.openFromFrame(filePath, null, screenName);
    }

    function openFromResult(res, screenName) {
        if (!res)
            return;

        const scr = picker.screenForName(screenName);
        if (scr)
            picker.screen = scr;

        ocrProc.running = false;
        copiedTimer.stop();

        picker.requestId++;
        picker.loading = false;
        picker.hoverLine = -1;
        picker.copiedFlash = false;
        picker.imagePath = String(res.image || "");
        picker.imgW = Number(res.width) || 0;
        picker.imgH = Number(res.height) || 0;
        picker.fullText = String(res.fullText || "");
        picker.chars = Array.isArray(res.chars) ? res.chars : [];
        picker.lines = Array.isArray(res.lines) ? res.lines : [];
        picker.words = Array.isArray(res.words) ? res.words : [];
        picker.codes = Array.isArray(res.codes) ? res.codes : [];
        picker.anchorCaret = typeof res.anchorCaret === "number" ? res.anchorCaret : -1;
        picker.focusCaret = typeof res.focusCaret === "number" ? res.focusCaret : -1;
        picker.status = res.status || "ok";

        if (picker.chars.length === 0 && picker.fullText !== "") {
            picker._syncingEdit = true;
            previewEdit.text = picker.fullText;
            picker._syncingEdit = false;
        } else {
            picker.syncPreviewFromSelection();
        }

        picker.open = true;
        focusTimer.restart();
    }

    function close() {
        if (!picker.open)
            return;
        ocrProc.running = false;
        copiedTimer.stop();
        focusTimer.stop();
        picker.requestId++;
        picker.open = false;
        picker.loading = false;
    }

    function syncPreviewFromSelection() {
        picker._syncingEdit = true;
        previewEdit.text = picker.selectedText;
        previewEdit.cursorPosition = previewEdit.text.length;
        picker._syncingEdit = false;
    }

    function selectAll() {
        if (!picker.chars || picker.chars.length === 0)
            return;
        picker.anchorCaret = 0;
        picker.focusCaret = picker.chars.length;
    }

    function clearSelection() {
        picker.anchorCaret = -1;
        picker.focusCaret = -1;
        picker._syncingEdit = true;
        previewEdit.text = "";
        picker._syncingEdit = false;
    }

    function selectWord(wordIdx) {
        if (wordIdx < 0 || wordIdx >= picker.words.length)
            return;
        const w = picker.words[wordIdx];
        picker.anchorCaret = w.start;
        picker.focusCaret = w.end + 1;
    }

    function selectLine(lineIdx) {
        if (lineIdx < 0 || lineIdx >= picker.lines.length)
            return;
        const ln = picker.lines[lineIdx];
        picker.anchorCaret = ln.start;
        picker.focusCaret = ln.end + 1;
    }

    function copyTextUtf8(txt) {
        if (!txt || txt.length === 0)
            return false;
        Quickshell.execDetached(["sh", "-c", "printf '%s' \"$1\" | wl-copy --type 'text/plain;charset=utf-8' >/dev/null 2>&1", "sh", String(txt)]);
        return true;
    }

    function flashCopied(msg) {
        picker.copiedMessage = msg || "Скопировано!";
        picker.copiedFlash = true;
        copiedTimer.restart();
    }

    function currentCopyPayload() {
        if (previewEdit.selectedText && previewEdit.selectedText.length > 0)
            return previewEdit.selectedText;
        if (previewEdit.text && previewEdit.text.length > 0)
            return previewEdit.text;
        return picker.selectedText;
    }

    function copySelected(andClose) {
        const payload = picker.currentCopyPayload();
        if (!payload || payload.length === 0)
            return false;
        picker.copyTextUtf8(payload);
        if (andClose) {
            const count = picker.selectedCount;
            picker.notify("copy", count > 0 ? ("Скопировано (" + count + " симв.)") : "Фрагмент скопирован", false);
            picker.close();
        } else {
            picker.flashCopied(picker.selectedCount > 0 ? ("Скопировано (" + picker.selectedCount + " симв.)") : "Скопировано!");
        }
        return true;
    }

    function copyAll(andClose) {
        const payload = picker.fullText !== "" ? picker.fullText : (picker.codes.length > 0 ? picker.codes.join("\n") : "");
        if (!payload || payload.length === 0)
            return false;
        picker.copyTextUtf8(payload);
        if (andClose) {
            picker.notify("copy", "Весь текст скопирован", false);
            picker.close();
        } else {
            picker.flashCopied("Весь текст скопирован");
        }
        return true;
    }

    function copyCode(code) {
        if (!code || code === "")
            return;
        picker.copyTextUtf8(code);
        picker.flashCopied("Код скопирован");
    }

    color: "transparent"
    visible: (picker.open || card.opacity > 0.01) && Monitors.surfacesUp
    exclusiveZone: -1
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.namespace: "lucid-shot-text"
    WlrLayershell.keyboardFocus: picker.open ? WlrKeyboardFocus.Exclusive : WlrKeyboardFocus.None

    anchors {
        top: true
        bottom: true
        left: true
        right: true
    }

    Timer {
        id: focusTimer

        interval: 40
        onTriggered: {
            if (picker.open)
                keyScope.forceActiveFocus();
        }
    }

    Timer {
        id: copiedTimer

        interval: 1600
        onTriggered: picker.copiedFlash = false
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
            if (ocrProc.activeReqId !== picker.requestId)
                return;

            let res = null;
            try {
                res = JSON.parse(ocrOut.text);
            } catch (e) {
                if (!picker.rustOcrFallback && picker.lastOcrArgs.length >= 4) {
                    picker.rustOcrFallback = true;
                    ocrProc.command = ["python3", picker.boxesScript].concat(picker.lastOcrArgs);
                    ocrProc.running = true;
                    return;
                }
                picker.status = "fail";
                picker.loading = false;
                return;
            }
            if (!picker.rustOcrFallback && ocrProc.lastExitCode !== 0 && picker.lastOcrArgs.length >= 4) {
                picker.rustOcrFallback = true;
                ocrProc.command = ["python3", picker.boxesScript].concat(picker.lastOcrArgs);
                ocrProc.running = true;
                return;
            }

            if (res.image)
                picker.imagePath = res.image;
            picker.imgW = Number(res.width) || 0;
            picker.imgH = Number(res.height) || 0;
            picker.fullText = String(res.fullText || "");
            picker.chars = Array.isArray(res.chars) ? res.chars : [];
            picker.lines = Array.isArray(res.lines) ? res.lines : [];
            picker.words = Array.isArray(res.words) ? res.words : [];
            picker.codes = Array.isArray(res.codes) ? res.codes : [];
            picker.status = res.status || "fail";
            picker.loading = false;

            if (picker.chars.length === 0 && picker.fullText !== "") {
                picker._syncingEdit = true;
                previewEdit.text = picker.fullText;
                picker._syncingEdit = false;
            }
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

    // Keyboard handler (when overlay is open)
    FocusScope {
        id: keyScope

        anchors.fill: parent
        focus: true

        Keys.onPressed: (event) => {
            if (!picker.open)
                return;

            if (event.key === Qt.Key_Escape) {
                event.accepted = true;
                picker.close();
                return;
            }

            const ctrl = (event.modifiers & Qt.ControlModifier) !== 0;

            if (ctrl && event.key === Qt.Key_C) {
                if (picker.copySelected(false))
                    event.accepted = true;
                else if (picker.copyAll(false))
                    event.accepted = true;
                return;
            }

            if (ctrl && event.key === Qt.Key_A && !previewEdit.activeFocus) {
                if (picker.chars.length > 0) {
                    picker.selectAll();
                    event.accepted = true;
                }
                return;
            }

            if ((event.key === Qt.Key_Return || event.key === Qt.Key_Enter) && (!previewEdit.activeFocus || ctrl)) {
                event.accepted = true;
                if (!picker.copySelected(true))
                    picker.copyAll(true);
                return;
            }
        }
    }

    // Dimmed M3 scrim backdrop
    Rectangle {
        anchors.fill: parent
        color: Theme.alpha(Theme.cShadow, 0.56)
        opacity: picker.open ? 1 : 0

        Behavior on opacity {
            NumberAnimation {
                duration: picker.open ? Theme.durShort : Theme.durExit
                easing.type: Theme.easeStandard
            }
        }

        MouseArea {
            anchors.fill: parent
            onClicked: picker.close()
        }
    }

    // Main Material You expressive modal card
    Rectangle {
        id: card

        readonly property int pad: Theme.dp(20)
        readonly property int headerH: Theme.dp(46)
        readonly property int codesH: picker.codes.length > 0 ? (Theme.dp(34) + Theme.dp(10)) : 0
        readonly property int editH: Theme.dp(74)
        readonly property int footerH: Theme.dp(40)

        anchors.centerIn: parent
        width: Math.max(Math.min(picker.width - Theme.dp(32), Theme.dp(540)), Math.min(picker.width - Theme.dp(48), Theme.dp(1060)))
        height: Math.max(Math.min(picker.height - Theme.dp(32), Theme.dp(420)), Math.min(picker.height - Theme.dp(48), Theme.dp(820)))
        radius: Theme.shapeXl
        color: Theme.bgOpaque
        border.width: 1
        border.color: Theme.alpha(Theme.outline, 0.45)
        clip: true
        opacity: picker.open ? 1 : 0
        scale: picker.open ? 1 : 0.94

        Behavior on opacity {
            NumberAnimation {
                duration: picker.open ? Theme.durEnter : Theme.durExit
                easing.type: Easing.Bezier
                easing.bezierCurve: picker.open ? Theme.easeEmphasizedDecel : Theme.easeEmphasizedAccel
            }
        }

        Behavior on scale {
            NumberAnimation {
                duration: picker.open ? Theme.durDefaultSpatial : Theme.durExit
                easing.type: Easing.Bezier
                easing.bezierCurve: picker.open ? Theme.curveDefaultSpatial : Theme.easeEmphasizedAccel
            }
        }

        // Prevent scrim clicks inside the card
        MouseArea {
            anchors.fill: parent
        }

        // Header bar
        Item {
            id: header

            x: card.pad
            y: card.pad
            width: card.width - card.pad * 2
            height: card.headerH

            Rectangle {
                id: iconBadge

                anchors.left: parent.left
                anchors.verticalCenter: parent.verticalCenter
                width: Theme.dp(40)
                height: Theme.dp(40)
                radius: Theme.shapeMd
                color: Theme.primaryContainer

                Icon {
                    anchors.centerIn: parent
                    name: "document_scanner"
                    size: Theme.dp(22)
                    color: Theme.fgPrimaryContainer
                }
            }

            Column {
                anchors.left: iconBadge.right
                anchors.leftMargin: Theme.dp(14)
                anchors.right: langPill.left
                anchors.rightMargin: Theme.dp(12)
                anchors.verticalCenter: parent.verticalCenter
                spacing: Theme.dp(2)

                LText {
                    width: parent.width
                    role: "titleMedium"
                    color: Theme.text
                    elide: Text.ElideRight
                    text: "Выбор текста со скриншота"
                }

                LText {
                    width: parent.width
                    role: "bodySmall"
                    color: picker.selectedCount > 0 ? Theme.primary : Theme.subtext
                    elide: Text.ElideRight
                    text: {
                        if (picker.loading)
                            return "Анализирую изображение…";
                        if (picker.status === "notool")
                            return "Не установлен tesseract — распознавание недоступно";
                        if (picker.status === "empty")
                            return "Текст и QR-коды не обнаружены";
                        if (picker.status === "fail")
                            return "Не удалось распознать текст";
                        if (picker.selectedCount > 0)
                            return "Выбрано символов: " + picker.selectedCount + " · Enter или Ctrl+C — копировать";
                        if (picker.chars.length > 0)
                            return "Протяните курсором как в браузере · 2× слово · 3× строка · Shift+клик — дотянуть";
                        return "Готово к копированию";
                    }
                }
            }

            Rectangle {
                id: langPill

                anchors.right: closeBtn.left
                anchors.rightMargin: Theme.dp(10)
                anchors.verticalCenter: parent.verticalCenter
                visible: !picker.loading
                height: Theme.dp(26)
                width: langText.implicitWidth + Theme.dp(16)
                radius: Theme.radiusPill
                color: Theme.surfaceHigh
                border.width: 1
                border.color: Theme.divider

                LText {
                    id: langText

                    anchors.centerIn: parent
                    role: "labelSmall"
                    color: Theme.subtext
                    text: (Prefs.shotOcrLang || "eng").toUpperCase()
                }
            }

            ShotButton {
                id: closeBtn

                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                size: Theme.dp(36)
                icon: "close"
                tip: "Закрыть (Esc)"
                tipAbove: false
                onClicked: picker.close()
            }
        }

        // Interactive screenshot viewport with character-level highlight bands
        Rectangle {
            id: canvasArea

            readonly property real fitScale: (picker.imgW > 0 && picker.imgH > 0)
                ? Math.min((width - Theme.dp(24)) / picker.imgW, (height - Theme.dp(24)) / picker.imgH, 2.5)
                : 1.0

            x: card.pad
            y: header.y + header.height + Theme.dp(12)
            width: card.width - card.pad * 2
            height: Math.max(Theme.dp(160), footerRow.y - card.editH - card.codesH - Theme.dp(24) - y)
            radius: Theme.shapeLg
            color: Theme.surfaceLowest
            border.width: 1
            border.color: Theme.divider
            clip: true

            Image {
                id: shotImg

                visible: picker.imagePath !== ""
                anchors.centerIn: parent
                width: Math.max(1, Math.round(picker.imgW * canvasArea.fitScale))
                height: Math.max(1, Math.round(picker.imgH * canvasArea.fitScale))
                source: picker.imageUrl
                cache: false
                asynchronous: false
                smooth: true
                mipmap: true
                fillMode: Image.Stretch
                opacity: (picker.status === "empty" && picker.codes.length === 0) ? 0.55 : 1.0
            }

            // Per-line subtle cue & continuous character selection bands over shotImg
            Item {
                id: overlayRect

                visible: shotImg.visible && !picker.loading
                anchors.fill: shotImg

                Repeater {
                    model: picker.lines

                    Item {
                        id: lineItem

                        required property var modelData
                        required property int index

                        readonly property bool hasSelection: picker.selStart >= 0 && picker.selEnd >= modelData.start && picker.selStart <= modelData.end
                        readonly property var bandRange: {
                            if (!hasSelection)
                                return { "x": 0, "w": 0 };
                            const cs = picker.chars;
                            const a = Math.max(modelData.start, picker.selStart);
                            const b = Math.min(modelData.end, picker.selEnd);
                            let mn = cs[a].x0;
                            let mx = cs[a].x1;
                            for (let i = a + 1; i <= b; i++) {
                                if (cs[i].x0 < mn)
                                    mn = cs[i].x0;
                                if (cs[i].x1 > mx)
                                    mx = cs[i].x1;
                            }
                            const px0 = mn * overlayRect.width;
                            const px1 = Math.max(px0 + Theme.dp(2), mx * overlayRect.width);
                            return { "x": px0 - lineItem.x, "w": px1 - px0 };
                        }

                        x: modelData.x * overlayRect.width
                        y: modelData.y * overlayRect.height
                        width: Math.max(Theme.dp(4), modelData.w * overlayRect.width)
                        height: Math.max(Theme.dp(8), modelData.h * overlayRect.height)

                        Rectangle {
                            anchors.fill: parent
                            anchors.margins: -Theme.dp(2)
                            radius: Theme.dp(4)
                            color: picker.hoverLine === lineItem.index
                                ? Theme.alpha(Theme.primary, 0.14)
                                : Theme.alpha(Theme.primary, 0.06)
                            border.width: picker.hoverLine === lineItem.index ? 1 : 0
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
                    id: stageMouse

                    property real pressX: 0
                    property real pressY: 0
                    property bool didDrag: false
                    property bool shiftHeld: false
                    property bool suppressNextRelease: false
                    property double lastDblMs: 0
                    property real lastDblX: 0
                    property real lastDblY: 0

                    function lineAt(mx, my) {
                        const ls = picker.lines;
                        const padX = Theme.dp(6);
                        const padY = Theme.dp(4);
                        for (let i = 0; i < ls.length; i++) {
                            const lx = ls[i].x * overlayRect.width - padX;
                            const ly = ls[i].y * overlayRect.height - padY;
                            const lw = ls[i].w * overlayRect.width + padX * 2;
                            const lh = ls[i].h * overlayRect.height + padY * 2;
                            if (mx >= lx && mx <= lx + lw && my >= ly && my <= ly + lh)
                                return i;
                        }
                        return -1;
                    }

                    function wordAt(mx, my) {
                        const ws = picker.words;
                        const padX = Theme.dp(3);
                        const padY = Theme.dp(4);
                        for (let i = 0; i < ws.length; i++) {
                            const wx = ws[i].x * overlayRect.width - padX;
                            const wy = ws[i].y * overlayRect.height - padY;
                            const ww = ws[i].w * overlayRect.width + padX * 2;
                            const wh = ws[i].h * overlayRect.height + padY * 2;
                            if (mx >= wx && mx <= wx + ww && my >= wy && my <= wy + wh)
                                return i;
                        }
                        return -1;
                    }

                    function caretAt(mx, my) {
                        const ls = picker.lines;
                        const cs = picker.chars;
                        if (!ls || ls.length === 0 || !cs || cs.length === 0)
                            return -1;

                        const padY = Theme.dp(4);
                        let targetLine = -1;
                        let bestScore = 1e18;

                        for (let i = 0; i < ls.length; i++) {
                            const lx0 = ls[i].x * overlayRect.width;
                            const lx1 = (ls[i].x + ls[i].w) * overlayRect.width;
                            const ly0 = ls[i].y * overlayRect.height - padY;
                            const ly1 = (ls[i].y + ls[i].h) * overlayRect.height + padY;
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
                        if (mx <= cs[ln.start].x0 * overlayRect.width)
                            return ln.start;
                        if (mx >= cs[ln.end].x1 * overlayRect.width)
                            return ln.end + 1;

                        for (let ci = ln.start; ci <= ln.end; ci++) {
                            const midX = (cs[ci].x0 + cs[ci].x1) * 0.5 * overlayRect.width;
                            if (mx < midX)
                                return ci;
                        }
                        return ln.end + 1;
                    }

                    anchors.fill: parent
                    hoverEnabled: true
                    acceptedButtons: Qt.LeftButton
                    cursorShape: picker.hoverLine >= 0 ? Qt.IBeamCursor : Qt.CrossCursor

                    onExited: picker.hoverLine = -1

                    onPressed: (mouse) => {
                        mouse.accepted = true;
                        keyScope.forceActiveFocus();

                        const now = Date.now();
                        if (now - lastDblMs <= 450
                            && Math.abs(mouse.x - lastDblX) <= Theme.dp(12)
                            && Math.abs(mouse.y - lastDblY) <= Theme.dp(12)) {
                            const li = lineAt(mouse.x, mouse.y);
                            if (li >= 0) {
                                picker.selectLine(li);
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

                        if (shiftHeld && picker.anchorCaret >= 0) {
                            picker.focusCaret = c;
                        } else {
                            picker.anchorCaret = c;
                            picker.focusCaret = c;
                        }
                    }

                    onPositionChanged: (mouse) => {
                        picker.hoverLine = lineAt(mouse.x, mouse.y);
                        if (!pressed || suppressNextRelease)
                            return;

                        if (!didDrag) {
                            if (Math.abs(mouse.x - pressX) + Math.abs(mouse.y - pressY) < Theme.dp(3))
                                return;
                            didDrag = true;
                        }

                        const c = caretAt(mouse.x, mouse.y);
                        if (c >= 0)
                            picker.focusCaret = c;
                    }

                    onDoubleClicked: (mouse) => {
                        if (mouse.button !== Qt.LeftButton)
                            return;
                        lastDblMs = Date.now();
                        lastDblX = mouse.x;
                        lastDblY = mouse.y;

                        const wi = wordAt(mouse.x, mouse.y);
                        if (wi >= 0) {
                            picker.selectWord(wi);
                            suppressNextRelease = true;
                            return;
                        }
                        const li = lineAt(mouse.x, mouse.y);
                        if (li >= 0) {
                            picker.selectLine(li);
                            suppressNextRelease = true;
                        }
                    }

                    onReleased: (mouse) => {
                        if (suppressNextRelease) {
                            suppressNextRelease = false;
                            return;
                        }
                        if (!didDrag && !shiftHeld) {
                            picker.clearSelection();
                        }
                    }
                }
            }

            // Loading indicator
            Column {
                visible: picker.loading
                anchors.centerIn: parent
                spacing: Theme.dp(12)

                LoadingIndicator {
                    anchors.horizontalCenter: parent.horizontalCenter
                    running: picker.loading
                    contained: true
                    width: Theme.dp(48)
                    height: Theme.dp(48)
                }

                LText {
                    anchors.horizontalCenter: parent.horizontalCenter
                    role: "bodyMedium"
                    color: Theme.subtext
                    text: "Распознаю текст…"
                }
            }

            // Empty / error banner pill when OCR returned nothing usable
            Rectangle {
                visible: !picker.loading && (picker.status === "empty" || picker.status === "notool" || picker.status === "fail") && picker.codes.length === 0
                anchors.centerIn: parent
                width: Math.min(parent.width - Theme.dp(32), statusRow.implicitWidth + Theme.dp(28))
                height: Theme.dp(44)
                radius: Theme.radiusPill
                color: Theme.alpha(Theme.surfaceContainer, 0.92)
                border.width: 1
                border.color: picker.status === "empty" ? Theme.divider : Theme.error

                Row {
                    id: statusRow

                    anchors.centerIn: parent
                    spacing: Theme.dp(10)

                    Icon {
                        anchors.verticalCenter: parent.verticalCenter
                        name: picker.status === "empty" ? "search_off" : "warning"
                        size: Theme.dp(18)
                        color: picker.status === "empty" ? Theme.subtext : Theme.error
                    }

                    LText {
                        anchors.verticalCenter: parent.verticalCenter
                        role: "bodyMedium"
                        color: Theme.text
                        text: picker.status === "notool"
                            ? "Установите пакет tesseract для распознавания текста"
                            : (picker.status === "empty" ? "Текст на этом фрагменте не найден" : "Ошибка при распознавании текста")
                    }
                }
            }
        }

        // Detected QR/Barcode chips (if any)
        Flickable {
            id: codesStrip

            visible: picker.codes.length > 0
            x: card.pad
            y: previewBox.y - card.codesH
            width: card.width - card.pad * 2
            height: Theme.dp(34)
            contentWidth: codesRow.implicitWidth
            contentHeight: height
            clip: true
            interactive: contentWidth > width

            Row {
                id: codesRow

                anchors.verticalCenter: parent.verticalCenter
                spacing: Theme.dp(8)

                Repeater {
                    model: picker.codes

                    Chip {
                        required property string modelData

                        kind: "assist"
                        icon: "crop_free"
                        text: modelData
                        onClicked: picker.copyCode(modelData)
                    }
                }
            }
        }

        // Editable selected-text preview box
        Rectangle {
            id: previewBox

            x: card.pad
            y: footerRow.y - height - Theme.dp(12)
            width: card.width - card.pad * 2
            height: card.editH
            radius: Theme.shapeLg
            color: Theme.surfaceHigh
            border.width: 1
            border.color: previewEdit.activeFocus ? Theme.primary : Theme.divider
            clip: true

            Flickable {
                id: editFlick

                anchors.fill: parent
                anchors.margins: Theme.dp(10)
                contentWidth: width
                contentHeight: Math.max(height, previewEdit.contentHeight)
                clip: true

                function ensureVisible(r) {
                    if (contentY >= r.y)
                        contentY = r.y;
                    else if (contentY + height <= r.y + r.height)
                        contentY = r.y + r.height - height;
                }

                TextEdit {
                    id: previewEdit

                    width: editFlick.width
                    height: Math.max(editFlick.height, contentHeight)
                    wrapMode: TextEdit.Wrap
                    selectByMouse: true
                    color: Theme.text
                    selectionColor: Theme.primaryContainer
                    selectedTextColor: Theme.fgPrimaryContainer
                    font.family: Theme.fontFamily
                    font.pixelSize: Theme.typeSize("bodyMedium")
                    onCursorRectangleChanged: editFlick.ensureVisible(cursorRectangle)

                    Keys.onPressed: (event) => {
                        if (event.key === Qt.Key_Escape) {
                            event.accepted = true;
                            picker.close();
                        } else if ((event.modifiers & Qt.ControlModifier) && event.key === Qt.Key_C) {
                            if (picker.copySelected(false))
                                event.accepted = true;
                        } else if ((event.modifiers & Qt.ControlModifier) && (event.key === Qt.Key_Return || event.key === Qt.Key_Enter)) {
                            event.accepted = true;
                            if (!picker.copySelected(true))
                                picker.copyAll(true);
                        }
                    }
                }

                LText {
                    anchors.left: parent.left
                    anchors.right: parent.right
                    anchors.top: parent.top
                    visible: previewEdit.text === ""
                    role: "bodySmall"
                    color: Theme.subtext
                    wrapMode: Text.Wrap
                    text: "Выделенный фрагмент появится здесь — при желании текст можно подправить перед копированием."
                }
            }
        }

        // Bottom Material You action row
        Item {
            id: footerRow

            x: card.pad
            y: card.height - card.pad - height
            width: card.width - card.pad * 2
            height: card.footerH

            Row {
                anchors.left: parent.left
                anchors.verticalCenter: parent.verticalCenter
                spacing: Theme.dp(8)

                Button {
                    variant: "tonal"
                    size: "s"
                    icon: "select_all"
                    text: "Выбрать всё"
                    disabled: picker.loading || picker.chars.length === 0
                    onClicked: picker.selectAll()
                }

                Button {
                    variant: "text"
                    size: "s"
                    icon: "clear_all"
                    text: "Сбросить"
                    visible: picker.selectedCount > 0 || previewEdit.text !== ""
                    onClicked: picker.clearSelection()
                }
            }

            Row {
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                spacing: Theme.dp(8)

                Rectangle {
                    visible: opacity > 0.01
                    opacity: picker.copiedFlash ? 1 : 0
                    anchors.verticalCenter: parent.verticalCenter
                    height: Theme.dp(32)
                    width: flashRow.implicitWidth + Theme.dp(20)
                    radius: Theme.radiusPill
                    color: Theme.primaryContainer

                    Behavior on opacity {
                        NumberAnimation {
                            duration: Theme.durQuick
                        }
                    }

                    Row {
                        id: flashRow

                        anchors.centerIn: parent
                        spacing: Theme.dp(6)

                        Icon {
                            anchors.verticalCenter: parent.verticalCenter
                            name: "check"
                            size: Theme.dp(16)
                            color: Theme.fgPrimaryContainer
                        }

                        LText {
                            anchors.verticalCenter: parent.verticalCenter
                            role: "labelMedium"
                            color: Theme.fgPrimaryContainer
                            text: picker.copiedMessage
                        }
                    }
                }

                Button {
                    variant: "outlined"
                    size: "s"
                    icon: "notes"
                    text: "Копировать всё"
                    disabled: picker.loading || (picker.fullText === "" && picker.codes.length === 0)
                    onClicked: picker.copyAll(true)
                }

                Button {
                    variant: "filled"
                    size: "s"
                    icon: "content_copy"
                    text: picker.selectedCount > 0 ? ("Копировать (" + picker.selectedCount + " симв.)") : "Копировать"
                    disabled: picker.loading || (previewEdit.text === "" && picker.selectedText === "")
                    onClicked: picker.copySelected(true)
                }
            }
        }
    }
}
