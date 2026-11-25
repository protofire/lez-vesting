import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import "VestingBackend.js" as Backend

// Transfer the beneficiary of a (transferable) schedule.
Dialog {
    id: root
    property string scheduleId: ""
    signal transferred()

    parent: Overlay.overlay
    anchors.centerIn: parent
    modal: true
    width: Math.min(480, parent ? parent.width - 32 : 480)
    title: qsTr("Transfer beneficiary of %1").arg(scheduleId)
    standardButtons: Dialog.Ok | Dialog.Cancel

    onAboutToShow: { target.text = ""; notice.text = "" }
    onAccepted: {
        var r = Backend.transferBeneficiary(scheduleId, target.text.trim())
        if (r.ok) transferred()
        else { notice.text = r.message; open() }   // keep the dialog up with the error
    }

    ColumnLayout {
        width: parent.width
        Label {
            Layout.fillWidth: true
            wrapMode: Text.Wrap
            text: qsTr("The new beneficiary receives all remaining rights, including vested-unclaimed tokens. This cannot be undone by you.")
        }
        TextField {
            id: target
            Layout.fillWidth: true
            placeholderText: qsTr("New beneficiary account")
        }
        Notice { Layout.fillWidth: true; id: notice; isError: true }
    }
}
