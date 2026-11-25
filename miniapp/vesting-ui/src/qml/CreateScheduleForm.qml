import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import "VestingBackend.js" as Backend
import "VestingMath.js" as VM

// Create-schedule form with every parameter the program takes.
ColumnLayout {
    id: root
    signal created(string scheduleId)

    // 0 = cliff + linear, 1 = linear (cliff == start), 2 = milestones
    readonly property int typeIndex: typeBox.currentIndex
    readonly property bool isMilestone: typeIndex === 2
    readonly property bool hasCliff: typeIndex === 0

    function submit() {
        var params = {
            beneficiary: beneficiary.text.trim(),
            total: parseInt(total.text, 10),
            cancelable: cancelable.checked,
            transferable: transferable.checked,
            cancelAuthority: cancelAuthority.text.trim() || null,
            milestoneAuthority: isMilestone ? (milestoneAuthority.text.trim() || null) : null,
            salt: Date.now().toString(16) + Math.floor(Math.random() * 1e9).toString(16)  // fresh per click
        }
        if (isMilestone) {
            params.curve = { kind: VM.MILESTONES, amounts: tranches.text.split(",").map(function (x) { return parseInt(x.trim(), 10) }) }
        } else {
            var startT = VM.parseTime(start.text)
            params.curve = { kind: VM.LINEAR, start: startT, end: VM.parseTime(end.text),
                             cliff: hasCliff ? VM.parseTime(cliff.text) : startT }
        }
        var r = Backend.create([params])
        if (r.ok) { notice.text = qsTr("Created %1.").arg(r.value.scheduleIds[0]); notice.isError = false; created(r.value.scheduleIds[0]) }
        else { notice.text = r.message; notice.isError = true }
    }

    spacing: 6

    Label { text: qsTr("Create schedule"); font.bold: true; font.pixelSize: 18 }
    GridLayout {
        columns: 2
        columnSpacing: 12
        Layout.fillWidth: true

        Label { text: qsTr("Asset") }
        Label { text: qsTr("Native LEZ (token-program assets are planned)") }
        Label { text: qsTr("Beneficiary") }
        TextField { id: beneficiary; Layout.fillWidth: true; placeholderText: qsTr("Account id") }
        Label { text: qsTr("Total amount") }
        TextField {
            id: total
            Layout.fillWidth: true
            placeholderText: qsTr("Whole base units")
            validator: RegularExpressionValidator { regularExpression: /^[0-9]{1,15}$/ }
        }
        Label { text: qsTr("Type") }
        ComboBox { id: typeBox; Layout.fillWidth: true; model: [qsTr("Cliff + linear"), qsTr("Linear"), qsTr("Milestone")] }

        Label { visible: !root.isMilestone; text: qsTr("Start (UTC)") }
        TextField { id: start; visible: !root.isMilestone; Layout.fillWidth: true; placeholderText: "YYYY-MM-DD or YYYY-MM-DD HH:MM" }
        Label { visible: root.hasCliff; text: qsTr("Cliff date (UTC)") }
        TextField { id: cliff; visible: root.hasCliff; Layout.fillWidth: true; placeholderText: "YYYY-MM-DD" }
        Label { visible: !root.isMilestone; text: qsTr("End (UTC)") }
        TextField { id: end; visible: !root.isMilestone; Layout.fillWidth: true; placeholderText: "YYYY-MM-DD" }

        Label { visible: root.isMilestone; text: qsTr("Tranche amounts") }
        TextField {
            id: tranches
            visible: root.isMilestone
            Layout.fillWidth: true
            placeholderText: qsTr("Comma separated, must add up to the total, e.g. 300,300,400")
        }

        Label { text: qsTr("Cancel authority") }
        TextField { id: cancelAuthority; Layout.fillWidth: true; placeholderText: qsTr("Optional, defaults to creator") }
        Label { visible: root.isMilestone; text: qsTr("Milestone authority") }
        TextField { id: milestoneAuthority; visible: root.isMilestone; Layout.fillWidth: true; placeholderText: qsTr("Optional, defaults to creator") }
    }
    CheckBox { id: cancelable; checked: true; text: qsTr("Cancelable (can be turned off later, never back on)") }
    CheckBox { id: transferable; checked: false; text: qsTr("Transferable (fixed at creation, cannot be changed afterwards)") }
    Button { text: qsTr("Create schedule"); onClicked: root.submit() }
    Notice { id: notice; Layout.fillWidth: true }
}
