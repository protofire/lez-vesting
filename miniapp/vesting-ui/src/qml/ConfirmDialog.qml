import QtQuick
import QtQuick.Controls

// Generic confirm dialog: set title/body, call open(), react to accepted.
Dialog {
    id: root
    property string body: ""

    parent: Overlay.overlay
    anchors.centerIn: parent
    modal: true
    width: Math.min(480, parent ? parent.width - 32 : 480)
    standardButtons: Dialog.Ok | Dialog.Cancel

    Label {
        width: parent.width
        text: root.body
        wrapMode: Text.Wrap
    }
}
