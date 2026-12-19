import QtQuick
import Quickshell
import Quickshell.Io

// Thin IPC-owning LazyLoader host for ShotTextPickerPanel.
// Keeps `shottext` IPC registered permanently at startup while deferring
// instantiation of the 1100+ line OCR PanelWindow until actually opened.
Scope {
    id: root

    property var engine: null
    readonly property bool open: panelLoader.item ? panelLoader.item.open : false
    property var pendingOp: null

    signal notify(string icon, string text, bool warn)

    function dispatchOp(item, op) {
        if (!item || !op)
            return ;

        if (op.fn === "openFromFrame")
            item.openFromFrame(op.args[0], op.args[1], op.args[2]);
        else if (op.fn === "openFromFile")
            item.openFromFile(op.args[0], op.args[1]);
        else if (op.fn === "openFromResult")
            item.openFromResult(op.args[0], op.args[1]);
    }

    function runOrQueue(fnName, args) {
        unloadTimer.stop();
        const op = {
            "fn": fnName,
            "args": args
        };
        if (panelLoader.item) {
            root.pendingOp = null;
            panelLoader.active = true;
            root.dispatchOp(panelLoader.item, op);
        } else {
            root.pendingOp = op;
            panelLoader.active = true;
        }
    }

    function openFromFrame(srcPath, cropRect, screenName) {
        root.runOrQueue("openFromFrame", [srcPath, cropRect, screenName]);
    }

    function openFromFile(filePath, screenName) {
        root.runOrQueue("openFromFile", [filePath, screenName]);
    }

    function openFromResult(res, screenName) {
        root.runOrQueue("openFromResult", [res, screenName]);
    }

    function close() {
        root.pendingOp = null;
        if (panelLoader.item)
            panelLoader.item.close();
        else
            panelLoader.active = false;
    }

    Timer {
        id: unloadTimer

        interval: 600
        repeat: false
        onTriggered: {
            if (!panelLoader.item || !panelLoader.item.open) {
                root.pendingOp = null;
                panelLoader.active = false;
            }
        }
    }

    LazyLoader {
        id: panelLoader

        active: false

        onItemChanged: {
            if (item && root.pendingOp) {
                const op = root.pendingOp;
                root.pendingOp = null;
                root.dispatchOp(item, op);
            }
        }

        component: Component {
            ShotTextPickerPanel {
                engine: root.engine
                onNotify: (icon, text, warn) => root.notify(icon, text, warn)
                onOpenChanged: {
                    if (open)
                        unloadTimer.stop();
                    else
                        unloadTimer.restart();
                }
            }
        }
    }

    IpcHandler {
        target: "shottext"

        function open(path: string): void {
            root.openFromFile(path, "");
        }

        function close(): void {
            root.close();
        }
    }
}
