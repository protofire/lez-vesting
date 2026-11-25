import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import "VestingBackend.js" as Backend
import "VestingMath.js" as VM

// Creator view: create schedules, and manage the ones the acting account created.
ScrollView {
    id: root

    property string actor: ""
    property int revision: 0
    signal mutated()

    property var schedules: []
    property string lastMessage: ""
    property bool lastIsError: false
    property var selected: null

    contentWidth: availableWidth
    clip: true

    function reload() {
        var r = Backend.listCreated(actor)
        schedules = r.ok ? r.value : []
    }
    function report(r, okText) {
        lastIsError = !r.ok
        lastMessage = r.ok ? okText : r.message
        if (r.ok) mutated()
    }
    onActorChanged: { lastMessage = ""; reload() }
    onRevisionChanged: reload()
    Component.onCompleted: reload()

    ConfirmDialog {
        id: cancelDialog
        title: qsTr("Cancel schedule?")
        body: root.selected
            ? qsTr("Cancelling %1 freezes vesting when the cancel executes (amounts shown use the current chain time). Unvested %2 return to the creator. Vested but unclaimed %3 stay claimable by the beneficiary. Already claimed: %4. This cannot be undone.")
                .arg(root.selected.id).arg(VM.fmtAmount(root.selected.unvested))
                .arg(VM.fmtAmount(root.selected.vested - root.selected.claimed)).arg(VM.fmtAmount(root.selected.claimed))
            : ""
        onAccepted: {
            // notAfter: the cancel is only valid if it executes within this window
            var r = Backend.cancel(root.selected.id, Backend.chainTime().value + 120)
            root.report(r, r.ok ? qsTr("Cancelled. %1 returned to creator; %2 stays claimable.")
                .arg(VM.fmtAmount(r.value.returnedToCreator)).arg(VM.fmtAmount(r.value.vestedUnclaimed)) : "")
        }
    }
    ConfirmDialog {
        id: lockDialog
        title: qsTr("Make irrevocable (non-cancelable)?")
        body: qsTr("This is irreversible: after this nobody, including you, can cancel the schedule.")
        onAccepted: root.report(Backend.makeIrrevocable(root.selected.id), qsTr("Schedule is now irrevocable (non-cancelable)."))
    }
    TransferDialog {
        id: transferDialog
        onTransferred: { root.lastIsError = false; root.lastMessage = qsTr("Beneficiary transferred."); root.mutated() }
    }

    ColumnLayout {
        width: root.availableWidth
        spacing: 12

        CreateScheduleForm {
            Layout.fillWidth: true
            onCreated: function (id) { root.lastMessage = ""; root.mutated() }
        }

        Label { text: qsTr("Schedules I created"); font.bold: true; font.pixelSize: 18 }
        Notice { Layout.fillWidth: true; text: root.lastMessage; isError: root.lastIsError }
        Label { visible: root.schedules.length === 0; text: qsTr("No schedules created by %1.").arg(root.actor) }

        Repeater {
            model: root.schedules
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
                        Label { visible: card.modelData.cancelled; text: qsTr("CANCELLED"); color: "#c0392b"; font.bold: true }
                        Label { visible: !card.modelData.cancelled && !card.modelData.cancelable; text: qsTr("irrevocable"); color: "#666666" }
                        Label { visible: card.modelData.transferable; text: qsTr("transferable"); color: "#666666" }
                    }
                    GridLayout {
                        columns: 2
                        columnSpacing: 16
                        Label { text: qsTr("Beneficiary") }
                        Label { text: card.modelData.beneficiary }
                        Label { text: qsTr("Total / vested / claimed") }
                        Label {
                            text: VM.fmtAmount(card.modelData.total) + " / " + VM.fmtAmount(card.modelData.vested)
                                  + " / " + VM.fmtAmount(card.modelData.claimed)
                        }
                        Label { text: qsTr("Cancel authority") }
                        Label { text: card.modelData.cancelAuthority || qsTr("creator") }
                        Label { visible: card.modelData.isMilestones; text: qsTr("Milestone authority") }
                        Label { visible: card.modelData.isMilestones; text: card.modelData.milestoneAuthority || qsTr("creator") }
                        Label { visible: card.modelData.isMilestones; text: qsTr("Milestones") }
                        Label {
                            visible: card.modelData.isMilestones
                            Layout.fillWidth: true
                            wrapMode: Text.Wrap
                            text: !card.modelData.isMilestones ? "" : card.modelData.curve.amounts.map(function (amt, i) {
                                return "#" + i + " " + VM.fmtAmount(amt) + (card.modelData.signalled[i] ? " [signalled]" : " [pending]")
                            }).join("   ")
                        }
                    }
                    RowLayout {
                        visible: card.modelData.isMilestones
                        Label { text: qsTr("Signal milestone index") }
                        SpinBox { id: idx; from: 0; to: Math.max(0, card.modelData.isMilestones ? card.modelData.curve.amounts.length - 1 : 0) }
                        Button {
                            text: qsTr("Signal")
                            onClicked: root.report(Backend.signalMilestone(card.modelData.id, idx.value),
                                                   qsTr("Milestone #%1 signalled.").arg(idx.value))
                        }
                    }
                    RowLayout {
                        Button {
                            text: qsTr("Cancel schedule...")
                            enabled: !card.modelData.cancelled
                            onClicked: { root.selected = card.modelData; cancelDialog.open() }
                        }
                        Button {
                            text: qsTr("Make irrevocable...")
                            enabled: !card.modelData.cancelled && card.modelData.cancelable
                            onClicked: { root.selected = card.modelData; lockDialog.open() }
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
