import QtQuick
import QtQuick.Controls

// One-line result banner: green on success, red on error. Hidden when text is empty.
Rectangle {
    id: root
    property string text: ""
    property bool isError: false

    visible: text !== ""
    color: isError ? "#fde8e8" : "#e6f4ea"
    border.color: isError ? "#c0392b" : "#2e7d32"
    radius: 4
    implicitHeight: label.implicitHeight + 16

    Label {
        id: label
        anchors.fill: parent
        anchors.margins: 8
        text: root.text
        color: "#222222"
        wrapMode: Text.Wrap
    }
}
