import QtQuick
import QtQuick.Effects
import qs
import qs.lucidui

// Material You right-click context menu hosted inside LauncherList.
// Works identically whether the launcher is open inside the dock or top bar.
Item {
    id: menu

    property bool open: false
    property int rowIndex: -1
    property string appTitle: ""
    property bool isPinned: false
    property int pinnedPos: -1
    property real anchorX: 0
    property real anchorY: 0

    readonly property real cardW: Theme.dp(224)
    readonly property real cardH: itemsCol.implicitHeight + Theme.dp(12)
    readonly property real clampedX: Math.max(Theme.dp(8), Math.min(Math.max(Theme.dp(8), menu.width - menu.cardW - Theme.dp(8)), menu.anchorX))
    readonly property real preferredY: (menu.anchorY + menu.cardH + Theme.dp(8) > menu.height) ? (menu.anchorY - menu.cardH) : menu.anchorY
    readonly property real clampedY: Math.max(Theme.dp(8), Math.min(Math.max(Theme.dp(8), menu.height - menu.cardH - Theme.dp(8)), menu.preferredY))

    readonly property var items: {
        var arr = [];
        arr.push(menu.isPinned ? {
            "id": "unpin",
            "label": "Открепить",
            "icon": "keep_off",
            "danger": false,
            "divider": false
        } : {
            "id": "pin",
            "label": "Закрепить в начале",
            "icon": "keep",
            "danger": false,
            "divider": false
        });

        if (menu.isPinned && menu.pinnedPos > 0) {
            arr.push({
                "id": "moveTop",
                "label": "В самый верх",
                "icon": "vertical_align_top",
                "danger": false,
                "divider": false
            });
        }

        arr.push({
            "id": "open",
            "label": "Открыть",
            "icon": "open_in_new",
            "danger": false,
            "divider": false
        });

        arr.push({
            "id": "hide",
            "label": "Скрыть из списка",
            "icon": "visibility_off",
            "danger": true,
            "divider": true
        });

        return arr;
    }

    signal actionChosen(string action, int rowIndex)

    anchors.fill: parent
    z: 30
    visible: menu.open || card.opacity > 0.01

    function showAt(index, title, pinned, pos, x, y) {
        menu.rowIndex = index;
        menu.appTitle = title || "";
        menu.isPinned = pinned === true;
        menu.pinnedPos = typeof pos === "number" ? pos : -1;
        menu.anchorX = x;
        menu.anchorY = y;
        menu.open = true;
    }

    function close() {
        menu.open = false;
    }

    MouseArea {
        anchors.fill: parent
        acceptedButtons: Qt.LeftButton | Qt.RightButton
        hoverEnabled: true
        onPressed: (m) => {
            m.accepted = true;
            menu.close();
        }
        onWheel: (w) => {
            w.accepted = true;
            menu.close();
        }
    }

    RectangularShadow {
        anchors.fill: card
        radius: card.radius
        blur: Theme.dp(18)
        offset.y: Theme.dp(4)
        color: Theme.alpha(Theme.shadow, Theme.isLight ? 0.2 : 0.45)
        opacity: card.opacity
        scale: card.scale
    }

    Rectangle {
        id: card

        x: menu.clampedX
        y: menu.clampedY
        width: menu.cardW
        height: menu.cardH
        radius: Theme.radiusMd
        color: Theme.bgOpaque
        border.width: 1
        border.color: Theme.alpha(Theme.outline, 0.35)
        clip: true
        opacity: menu.open ? 1 : 0
        scale: menu.open ? 1 : 0.94
        transformOrigin: menu.preferredY < menu.anchorY ? Item.Bottom : Item.Top

        Behavior on opacity {
            NumberAnimation {
                duration: menu.open ? Theme.durEnter : Theme.durExit
                easing.type: Easing.Bezier
                easing.bezierCurve: menu.open ? Theme.easeEmphasizedDecel : Theme.easeEmphasizedAccel
            }
        }

        Behavior on scale {
            NumberAnimation {
                duration: menu.open ? Theme.durDefaultSpatial : Theme.durExit
                easing.type: Easing.Bezier
                easing.bezierCurve: menu.open ? Theme.curveDefaultSpatial : Theme.easeEmphasizedAccel
            }
        }

        // Prevent clicks inside card from reaching scrim
        MouseArea {
            anchors.fill: parent
            acceptedButtons: Qt.LeftButton | Qt.RightButton
            onPressed: (m) => {
                m.accepted = true;
            }
        }

        Column {
            id: itemsCol

            x: Theme.dp(6)
            y: Theme.dp(6)
            width: parent.width - Theme.dp(12)
            spacing: Theme.dp(2)

            Repeater {
                model: menu.items

                Column {
                    id: itemWrap

                    required property var modelData
                    required property int index

                    width: itemsCol.width
                    spacing: Theme.dp(2)

                    Rectangle {
                        visible: itemWrap.modelData.divider === true
                        width: parent.width - Theme.dp(12)
                        x: Theme.dp(6)
                        height: 1
                        color: Theme.divider
                    }

                    Item {
                        width: parent.width
                        height: Theme.dp(36)

                        StateLayer {
                            radius: Theme.rad(10)
                            tint: itemWrap.modelData.danger ? Theme.error : Theme.text
                            onClicked: {
                                const act = itemWrap.modelData.id;
                                const idx = menu.rowIndex;
                                menu.close();
                                menu.actionChosen(act, idx);
                            }
                        }

                        Row {
                            anchors.fill: parent
                            anchors.leftMargin: Theme.dp(10)
                            anchors.rightMargin: Theme.dp(10)
                            spacing: Theme.dp(10)

                            Icon {
                                anchors.verticalCenter: parent.verticalCenter
                                name: itemWrap.modelData.icon
                                size: Theme.dp(18)
                                color: itemWrap.modelData.danger ? Theme.error : Theme.primary
                            }

                            LText {
                                anchors.verticalCenter: parent.verticalCenter
                                width: parent.width - Theme.dp(28)
                                role: "bodyMedium"
                                elide: Text.ElideRight
                                color: itemWrap.modelData.danger ? Theme.error : Theme.text
                                text: itemWrap.modelData.label
                            }
                        }
                    }
                }
            }
        }
    }
}
