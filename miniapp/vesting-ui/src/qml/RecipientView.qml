import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import "VestingBackend.js" as Backend
import "VestingMath.js" as VM

// Recipient view: the acting account's vesting positions and the claim action.
ScrollView {
    id: root

    property string actor: ""
    property int revision: 0
    signal mutated()

    property var positions: []
    property string lastMessage: ""
    property bool lastIsError: false

    contentWidth: availableWidth
    clip: true

    function reload() {
        var r = Backend.listPositions(actor)
        positions = r.ok ? r.value : []
    }
    onActorChanged: { lastMessage = ""; reload() }
    onRevisionChanged: reload()
    Component.onCompleted: reload()

    ClaimDialog {
        id: claimDialog
        actor: root.actor
        onClaimed: function (result) {
            root.lastIsError = false
            root.lastMessage = qsTr("Claimed %1 to %2 (%3 account). Fee paid: %4 (mock units).")
                .arg(VM.fmtAmount(result.amount)).arg(result.to).arg(result.destKind).arg(result.fee)
            root.mutated()
        }
    }
    TransferDialog {
        id: transferDialog
        onTransferred: { root.lastIsError = false; root.lastMessage = qsTr("Beneficiary transferred."); root.mutated() }
    }

    ColumnLayout {
        width: root.availableWidth
        spacing: 12

        Label { text: qsTr("My vesting positions"); font.bold: true; font.pixelSize: 18 }
        Notice { Layout.fillWidth: true; text: root.lastMessage; isError: root.lastIsError }
        Label { visible: root.positions.length === 0; text: qsTr("No vesting positions for %1.").arg(root.actor) }

        Repeater {
            model: root.positions
            delegate: Rectangle {
                id: card
                required property var modelData
                Layout.fillWidth: true
                implicitHeight: col.implicitHeight + 20
                color: modelData.cancelled ? "#f3f3f3" : "#ffffff"
                border.color: "#c8c8c8"
                radius: 6

                ColumnLayout {
                    id: col
                    anchors.fill: parent
                    anchors.margins: 10
                    spacing: 6

                    RowLayout {
                        Label {
                            text: card.modelData.id + "  |  " + card.modelData.label + "  |  " + Backend.ASSET
                            font.bold: true
                        }
                        Label {
                            visible: card.modelData.cancelled
                            text: qsTr("CANCELLED")
                            color: "#c0392b"
                            font.bold: true
                        }
                        Label {
                            visible: card.modelData.cancelled
                            text: qsTr("(vesting frozen at %1)").arg(VM.fmtTime(card.modelData.cancelledAt))
                            color: "#666666"
                        }
                    }
                    GridLayout {
                        columns: 2
                        columnSpacing: 16
                        Label { text: qsTr("Total locked") }
                        Label { text: VM.fmtAmount(card.modelData.total) }
                        Label { text: qsTr("Claimed so far") }
                        Label { text: VM.fmtAmount(card.modelData.claimed) }
                        Label { text: qsTr("Claimable now") }
                        Label { text: VM.fmtAmount(card.modelData.claimable); font.bold: true }
                        Label { text: qsTr("Next unlock") }
                        Label { Layout.fillWidth: true; wrapMode: Text.Wrap; text: VM.describeNext(card.modelData.nextUnlock) }
                    }
                    RowLayout {
                        Button {
                            text: qsTr("Claim...")
                            onClicked: { claimDialog.position = card.modelData; claimDialog.open() }
                        }
                        Button {
                            visible: card.modelData.transferable
                            text: qsTr("Transfer beneficiary...")
                            onClicked: { transferDialog.scheduleId = card.modelData.id; transferDialog.open() }
                        }
                    }
                }
            }
        }
    }
}
