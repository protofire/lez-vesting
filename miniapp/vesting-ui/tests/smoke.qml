import QtQuick
import "../src/qml"
import "../src/qml/VestingBackend.js" as Backend

// Load smoke test under a bare Qt runtime: Main.qml instantiates, and ClaimDialog reacts to a
// low-gas beneficiary without mutating state.
// Run: QT_QPA_PLATFORM=offscreen qml tests/smoke.qml   (expects "SMOKE OK", exit code 0)
Item {
    width: 900
    height: 700

    Loader { id: loader; anchors.fill: parent; source: "../src/qml/Main.qml" }
    ClaimDialog { id: dlg }

    function check(cond, what) {
        if (!cond) { console.log("SMOKE FAIL: " + what); Qt.exit(1) }
    }

    Timer {
        interval: 1500
        running: true
        onTriggered: {
            check(loader.status === Loader.Ready, "Main.qml status " + loader.status)
            Backend.setActor("lez_me_low")
            var pos = Backend.listPositions("lez_me_low").value.filter(function (p) { return p.id === "S-4" })[0]
            check(pos && pos.claimable > 0, "seeded cancelled position has vested-unclaimed tokens")
            dlg.actor = "lez_me_low"
            dlg.position = pos
            dlg.open()
            check(dlg.gasShort, "ClaimDialog flags insufficient gas")
            dlg.submit()   // backend rejects; the claim must leave state untouched
            var after = Backend.listPositions("lez_me_low").value.filter(function (p) { return p.id === "S-4" })[0]
            check(after.claimed === 0, "failed claim did not consume tokens")
            console.log("SMOKE OK: Main.qml loaded; low-gas claim rejected, state unchanged")
            Qt.quit()
        }
    }
}
