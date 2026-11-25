import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import "VestingBackend.js" as Backend
import "VestingMath.js" as VM

// Claim flow: destination, pre-claim summary, privacy disclosure (private path, every time).
Dialog {
    id: root

    property var position: null          // a position object from Backend.listPositions
    property string actor: ""
    signal claimed(var result)

    readonly property bool isPrivate: privateRadio.checked
    readonly property string destKind: isPrivate ? "private" : "public"
    readonly property string dest: destBox.editText.trim()
    readonly property int claimableNow: position ? position.claimable : 0
    readonly property var feeRes: position ? Backend.estimateClaimFee(position.id, destKind) : null
    readonly property int fee: feeRes && feeRes.ok ? feeRes.value : 0
    readonly property int gasBal: position ? Backend.gasBalance(position.beneficiary).value : 0
    // Live hints for the private path; the backend repeats these checks on submit.
    readonly property bool destIsPrivate: Backend.isPrivateAccount(dest).value
    readonly property bool gasShort: gasBal < fee

    parent: Overlay.overlay
    anchors.centerIn: parent
    modal: true
    width: Math.min(560, parent ? parent.width - 32 : 560)
    height: Math.min(parent ? parent.height - 32 : 620, 620)
    title: position ? qsTr("Claim from %1").arg(position.id) : ""

    onAboutToShow: {
        publicRadio.checked = true
        ack.checked = false
        notice.text = ""
        destBox.editText = actor
    }

    footer: RowLayout {
        Item { Layout.fillWidth: true }
        Button {
            text: qsTr("Confirm claim")
            enabled: !root.isPrivate || ack.checked
            onClicked: root.submit()
        }
        Button { text: qsTr("Cancel"); onClicked: root.close() }
        Item { width: 4 }
    }

    function submit() {
        // claim() takes only the target account, so the private path is guarded here first.
        var r = isPrivate ? Backend.validatePrivateTarget(dest) : { ok: true }
        if (r.ok) r = Backend.claim(position.id, dest, Backend.chainTime().value)
        if (r.ok) { close(); claimed(r.value) }
        else { notice.text = r.message; notice.isError = true }
    }

    ScrollView {
        anchors.fill: parent
        contentWidth: availableWidth
        clip: true

        ColumnLayout {
            width: parent.width
            spacing: 8

            Label { text: qsTr("Destination"); font.bold: true }
            RowLayout {
                RadioButton {
                    id: publicRadio
                    text: qsTr("Public account")
                    onToggled: destBox.editText = root.actor
                }
                RadioButton {
                    id: privateRadio
                    text: qsTr("Private (shielded) account")
                    onToggled: destBox.editText = Backend.PRIVATE_ACCOUNTS[0]
                }
            }
            ComboBox {
                id: destBox
                Layout.fillWidth: true
                editable: true
                model: root.isPrivate ? Backend.PRIVATE_ACCOUNTS : [root.actor]
            }
            Label {
                Layout.fillWidth: true
                visible: root.isPrivate && !root.destIsPrivate
                color: "#c0392b"
                wrapMode: Text.Wrap
                text: Backend.MESSAGES.NOT_PRIVATE_ACCOUNT({ dest: root.dest })
            }

            Label { text: qsTr("Summary"); font.bold: true }
            GridLayout {
                columns: 2
                Label { text: qsTr("Claimable now") }
                Label { text: VM.fmtAmount(root.claimableNow) + " " + Backend.ASSET }
                Label { text: qsTr("Estimated fee (mock units)") }
                Label { text: VM.fmtAmount(root.fee) }
                Label { text: qsTr("Gas on %1").arg(root.position ? root.position.beneficiary : "") }
                Label { text: VM.fmtAmount(root.gasBal) }
            }
            Label {
                Layout.fillWidth: true
                visible: root.isPrivate && root.gasShort
                color: "#c0392b"
                wrapMode: Text.Wrap
                text: root.position ? Backend.MESSAGES.INSUFFICIENT_GAS({
                    account: root.position.beneficiary, balance: root.gasBal, fee: root.fee }) : ""
            }

            Rectangle {
                Layout.fillWidth: true
                visible: root.isPrivate
                color: "#fff8e1"
                border.color: "#f9a825"
                radius: 4
                implicitHeight: disclosure.implicitHeight + 16
                ColumnLayout {
                    id: disclosure
                    anchors.fill: parent
                    anchors.margins: 8
                    Label { text: qsTr("Privacy disclosure"); font.bold: true }
                    Label {
                        Layout.fillWidth: true
                        wrapMode: Text.Wrap
                        text: qsTr("Visible on-chain: the claim amount, the beneficiary address (%1) and the vesting schedule address (%2).")
                              .arg(root.position ? root.position.beneficiary : "").arg(root.position ? root.position.id : "")
                    }
                    Label {
                        Layout.fillWidth: true
                        wrapMode: Text.Wrap
                        text: qsTr("Not traceable: the destination private account and any later movement of the claimed tokens.")
                    }
                    Label {
                        Layout.fillWidth: true
                        wrapMode: Text.Wrap
                        text: qsTr("The link between you and this vesting schedule stays public.")
                    }
                    CheckBox { id: ack; text: qsTr("I have read this disclosure") }
                }
            }

            Notice { id: notice; Layout.fillWidth: true; isError: true }
        }
    }
}
