import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import "VestingBackend.js" as Backend

// Entry point (metadata.json "view"). Plain Qt Quick Controls 2: no Logos.* imports, so it
// also runs under a bare Qt runtime. (The Logos design system module is not used here.)
Rectangle {
    id: root

    property int revision: 0   // bumped after every state change so the views reload
    property string actor: Backend.ACCOUNTS[0]

    color: "#fafafa"

    function bump() { revision += 1 }

    ColumnLayout {
        anchors.fill: parent
        anchors.margins: 12
        spacing: 8

        Rectangle {
            Layout.fillWidth: true
            color: "#ffe082"
            border.color: "#f57f17"
            implicitHeight: banner.implicitHeight + 12
            Label {
                id: banner
                anchors.fill: parent
                anchors.margins: 6
                wrapMode: Text.Wrap
                font.bold: true
                text: qsTr("MOCK DATA - no chain calls. Schedules, balances and results below are in-memory and reset on reload.")
            }
        }

        RowLayout {
            Label { text: qsTr("Acting as") }
            ComboBox {
                id: actorBox
                model: Backend.ACCOUNTS
                onActivated: { root.actor = currentText; Backend.setActor(root.actor); root.bump() }
            }
            Label { text: qsTr("(mock account switch; the real app uses the wallet's selected account)"); color: "#666666" }
        }

        TabBar {
            id: tabs
            Layout.fillWidth: true
            TabButton { text: qsTr("Recipient") }
            TabButton { text: qsTr("Creator") }
        }

        StackLayout {
            Layout.fillWidth: true
            Layout.fillHeight: true
            currentIndex: tabs.currentIndex

            RecipientView { actor: root.actor; revision: root.revision; onMutated: root.bump() }
            CreatorView { actor: root.actor; revision: root.revision; onMutated: root.bump() }
        }
    }

    Component.onCompleted: Backend.setActor(root.actor)
}
