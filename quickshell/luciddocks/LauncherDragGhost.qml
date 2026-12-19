import QtQuick
import QtQuick.Effects
import Quickshell
import Quickshell.Widgets
import qs
import qs.lucidicons
import qs.lucidui

// Elevated floating row displayed while long-press reordering a pinned app in LauncherList.
Item {
    id: ghost

    property bool active: false
    property bool settling: false
    property real cs: Prefs.launcherScale
    property int leadSlot: Prefs.launcherLeadSlot
    property int edgeSpace: Prefs.launcherEdgeSpace
    property int betweenSpace: Prefs.launcherBetweenSpace
    property string title: ""
    property string subtitle: ""
    property string iconName: ""
    property string appSlot: ""
    property bool running: false
    property real targetY: 0

    readonly property bool tonal: ghost.appSlot !== "" && !Prefs.envLegacyIcons

    x: 0
    y: ghost.targetY
    visible: ghost.active || ghost.settling
    scale: ghost.active ? 1.025 : 1.0
    z: 20

    Behavior on y {
        enabled: ghost.settling

        NumberAnimation {
            duration: Theme.durQuick
            easing.type: Easing.OutCubic
        }
    }

    Behavior on scale {
        NumberAnimation {
            duration: Theme.durFastSpatial
            easing.type: Easing.Bezier
            easing.bezierCurve: Theme.curveFastSpatial
        }
    }

    RectangularShadow {
        anchors.fill: card
        radius: card.radius
        blur: Theme.dp(24)
        offset.y: Theme.dp(8)
        color: Theme.alpha(Theme.shadow, Theme.isLight ? 0.22 : 0.48)
    }

    Rectangle {
        id: card

        anchors.fill: parent
        radius: Theme.shapeXl
        color: Theme.primaryContainer
        border.width: 1.5
        border.color: Theme.alpha(Theme.primary, 0.55)

        Item {
            id: lead

            x: ghost.edgeSpace
            anchors.verticalCenter: parent.verticalCenter
            width: ghost.leadSlot
            height: ghost.leadSlot

            Loader {
                anchors.centerIn: parent
                active: ghost.tonal

                sourceComponent: TonalIcon {
                    size: Math.round(ghost.leadSlot * 0.88)
                    slot: ghost.appSlot
                    hovered: true
                }
            }

            IconImage {
                anchors.centerIn: parent
                width: Math.round(ghost.leadSlot * 0.88)
                height: Math.round(ghost.leadSlot * 0.88)
                visible: ghost.iconName !== "" && !ghost.tonal
                source: ghost.iconName === "" ? "" : (IconTheme.generation >= 0 && IconTheme.pathFor(ghost.iconName) !== "" ? IconTheme.pathFor(ghost.iconName) : Quickshell.iconPath(ghost.iconName, true))
            }
        }

        Column {
            id: textCol

            x: ghost.edgeSpace + ghost.leadSlot + ghost.betweenSpace
            anchors.verticalCenter: parent.verticalCenter
            width: Math.max(0, parent.width - textCol.x - ghost.edgeSpace - Math.round(34 * ghost.cs))
            spacing: Theme.dp(2)

            TextMetrics {
                id: titleMetrics

                font: titleText.font
                text: ghost.title
            }

            Row {
                width: parent.width
                spacing: Math.round(7 * ghost.cs)

                LText {
                    id: titleText

                    width: Math.min(Math.ceil(titleMetrics.width) + Theme.dp(2), Math.max(0, parent.width - (dotMark.visible ? dotMark.width + parent.spacing : 0)))
                    elide: Text.ElideRight
                    role: "bodyLarge"
                    size: Math.round(Theme.typeSize("bodyLarge") * ghost.cs)
                    text: ghost.title
                    color: Theme.fgPrimaryContainer
                }

                Rectangle {
                    id: dotMark

                    anchors.verticalCenter: titleText.verticalCenter
                    width: Math.round(6 * ghost.cs)
                    height: dotMark.width
                    radius: dotMark.width / 2
                    visible: ghost.running
                    color: Theme.fgPrimaryContainer
                }
            }

            LText {
                width: parent.width
                elide: Text.ElideRight
                role: "bodyMedium"
                size: Math.round(Theme.typeSize("bodyMedium") * ghost.cs)
                text: ghost.subtitle
                color: Theme.alpha(Theme.fgPrimaryContainer, 0.76)
                visible: ghost.subtitle !== ""
            }
        }

        Icon {
            anchors.right: parent.right
            anchors.rightMargin: ghost.edgeSpace
            anchors.verticalCenter: parent.verticalCenter
            name: "drag_indicator"
            size: Math.round(20 * ghost.cs)
            color: Theme.alpha(Theme.fgPrimaryContainer, 0.85)
        }
    }
}
