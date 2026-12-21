#ifndef WIFICONTROLLER_H
#define WIFICONTROLLER_H

#include <QObject>
#include <QVariantList>
#include <QVariantMap>

extern "C" {
#include "dspi_core.h"
}

class DSPiBridge;

// Wi-Fi devices and the radio for QML (`wifi`): the Wi-Fi link's status
// (failover, liveness, who holds control), the routes the device menu
// merges, discovery, Take Control, and Settings > Wireless and the
// Bluetooth input (snapshot, Bluetooth switches, the adoption and reset
// operations). Wraps the core's dspi_wifi_* / dspi_radio_* C ABI.
//
// The core's events arrive on core threads and are forwarded to the UI
// thread; each re-reads only what its bit names and emits that property's
// own signal (never the bridge's stateChanged). Radio reads that talk to
// the device (snapshot, Bluetooth) run on the thread pool.
class WifiController : public QObject
{
    Q_OBJECT
    // dspi_wifi_status_json: {link, serial, liveness, holding, connecting,
    // failing_over, via_failover, wifi_host, access_problem, access_message,
    // conflict: {holder, take_control_help}, notice, error, ...}
    Q_PROPERTY(QVariantMap status READ status NOTIFY statusChanged)
    // dspi_wifi_devices_json: every device this computer may drive over Wi-Fi
    Q_PROPERTY(QVariantList devices READ devices NOTIFY devicesChanged)
    // Settings > Wireless: {ok, snapshot | error}, empty until read
    Q_PROPERTY(QVariantMap snapshot READ snapshot NOTIFY snapshotChanged)
    // Bluetooth: {ok, config: {sink, discoverable, connectable, auto_switch,
    // raw}, live: {...}}, empty until read
    Q_PROPERTY(QVariantMap bluetooth READ bluetooth NOTIFY bluetoothChanged)
    // The running or last operation: {op, running, stage, result, networks}
    Q_PROPERTY(QVariantMap op READ op NOTIFY opChanged)
    // The macOS copy for the Wireless page and the Bluetooth section
    Q_PROPERTY(QVariantMap strings READ strings CONSTANT)
    Q_PROPERTY(bool available READ available CONSTANT)

public:
    // After the LinkController (its device list merges the Wi-Fi routes).
    WifiController(DSPiBridge *bridge, const QString &dataDir, QObject *parent = nullptr);
    ~WifiController() override;
    // Before the core is freed: BYE to the device, discovery off.
    void shutdown();

    QVariantMap status() const { return m_status; }
    QVariantList devices() const { return m_devices; }
    QVariantMap snapshot() const { return m_snapshot; }
    QVariantMap bluetooth() const { return m_bluetooth; }
    QVariantMap op() const { return m_op; }
    QVariantMap strings() const { return m_strings; }
    bool available() const { return m_up; }

    // Discovery runs while a Wi-Fi device is known or "Find hubs
    // automatically" is on (macOS); the Link side reports the latter.
    void setLookForHubs(bool on);

    // Take Control of `serial` from whoever holds it: only from a person's
    // action, after the unsaved-changes prompts (QML)
    Q_INVOKABLE bool takeControl(const QString &serial);
    // The board in use over Wi-Fi again (after the link dropped)
    Q_INVOKABLE void reconnect();
    // The device refuses this command over the network
    Q_INVOKABLE bool refusedOverWifi(int cmdId, bool isSet) const;

    // ── Settings > Wireless / Bluetooth (reads off the UI thread) ──
    Q_INVOKABLE void refreshSnapshot();
    Q_INVOKABLE void refreshBluetooth();
    // Operations (USB only); progress and outcome arrive through `op`
    Q_INVOKABLE bool join(const QString &ssid, const QString &passphrase, int security, const QString &country);
    Q_INVOKABLE bool scan(const QString &hiddenSsid = QString());
    Q_INVOKABLE bool forgetNetwork();
    Q_INVOKABLE bool setJoinEnabled(bool on);
    Q_INVOKABLE bool provision(int port, bool allowReplace);
    Q_INVOKABLE bool disableControl();
    Q_INVOKABLE bool setOpenMode(bool on);
    Q_INVOKABLE bool resetWireless();
    Q_INVOKABLE bool forgetPairings();
    Q_INVOKABLE bool setBluetoothConfig(int bits);
    // Forget the outcome shown under the page (a new device, the page left)
    Q_INVOKABLE void clearOp();

signals:
    void statusChanged();
    void devicesChanged();
    void snapshotChanged();
    void bluetoothChanged();
    void opChanged();
    // An operation finished: its name and outcome ({ok, error, ...})
    void opFinished(const QString &op, const QVariantMap &result);

private:
    static void event(uint32_t events, void *userData);
    void onEvents(uint32_t events);
    void readStatus();
    void readDevices();
    void readOp();
    void updateDiscovery();
    void deviceChanged();

    DSPiBridge *m_bridge;
    FfiCore *m_core;
    bool m_up = false;
    bool m_lookForHubs = false;
    uint32_t m_discovery = 0;
    QVariantMap m_status, m_snapshot, m_bluetooth, m_op, m_strings;
    QVariantList m_devices;
    QString m_noticeShown;
    QString m_deviceKey;              // the board the snapshot/Bluetooth were read from
    quint64 m_readGeneration = 0;     // stale reads (another board) are dropped
    bool m_snapshotInFlight = false;
    bool m_bluetoothInFlight = false;
    bool m_opWasRunning = false;
};

#endif // WIFICONTROLLER_H
