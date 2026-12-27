#ifndef WIFICONTROLLER_H
#define WIFICONTROLLER_H

#include <QObject>
#include <QTimer>
#include <QVariantList>
#include <QVariantMap>

extern "C" {
#include "dspi_core.h"
}

class DSPiBridge;

// Wireless devices and the radio for QML (`wifi`): the status of the Wi-Fi or
// Bluetooth link (liveness, who holds control), the routes the device menu
// merges, discovery, Take Control, and Settings > Wireless and the radio's
// inputs (snapshot, Bluetooth switches, Wi-Fi inputs, the adoption and reset
// operations). Wraps the core's dspi_wifi_* / dspi_radio_* C ABI.
//
// The core's events arrive on core threads and are forwarded to the UI
// thread; each re-reads only what its bit names and emits that property's
// own signal (never the bridge's stateChanged). Radio reads that talk to
// the device (snapshot, inputs) run on the thread pool.
class WifiController : public QObject
{
    Q_OBJECT
    // dspi_wifi_status_json: {link, serial, liveness, holding, connecting,
    // auto, moving, awaited, wifi_host, bluetooth (this computer's),
    // liveness_message, access_problem, access_message,
    // conflict: {serial, holder, message, take_control_help}, notice, error, ...}
    Q_PROPERTY(QVariantMap status READ status NOTIFY statusChanged)
    // dspi_wifi_devices_json: every device this computer may drive over the air
    Q_PROPERTY(QVariantList devices READ devices NOTIFY devicesChanged)
    // Settings > Wireless: {ok, snapshot | error}, empty until read
    // (with `error` beside `ok` when a later read failed)
    Q_PROPERTY(QVariantMap snapshot READ snapshot NOTIFY snapshotChanged)
    Q_PROPERTY(bool reading READ reading NOTIFY readingChanged)
    // Settings > Inputs, the radio's part (dspi_radio_inputs_json): the
    // Bluetooth switches and status, and the Wi-Fi inputs with this app's
    // writes over them; empty until read
    Q_PROPERTY(QVariantMap inputs READ inputs NOTIFY inputsChanged)
    // The Bluetooth switches as edited but not applied, -1 for none
    Q_PROPERTY(int bluetoothEdits READ bluetoothEdits WRITE setBluetoothEdits NOTIFY bluetoothEditsChanged)
    // The running or last operation: {op, running, stage, result, networks}
    Q_PROPERTY(QVariantMap op READ op NOTIFY opChanged)
    // The macOS copy for the Wireless page and the radio's inputs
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
    bool reading() const { return m_snapshotInFlight; }
    QVariantMap inputs() const { return m_inputs; }
    int bluetoothEdits() const { return m_bluetoothEdits; }
    void setBluetoothEdits(int bits);
    QVariantMap op() const { return m_op; }
    QVariantMap strings() const { return m_strings; }
    bool available() const { return m_up; }

    // Discovery runs while a Wi-Fi device is known or "Find hubs
    // automatically" is on (macOS); the Link side reports the latter.
    void setLookForHubs(bool on);

    // Take Control of `serial` from whoever holds it: only from a person's
    // action, after the unsaved-changes prompts (QML)
    Q_INVOKABLE bool takeControl(const QString &serial);
    // The keyring's own unlock prompt, for the devices' access tokens
    Q_INVOKABLE void unlockTokens();
    // This computer's Bluetooth settings, where the desktop's are known
    Q_PROPERTY(bool canOpenBluetoothSettings READ canOpenBluetoothSettings CONSTANT)
    bool canOpenBluetoothSettings() const { return !m_bluetoothSettings.isEmpty(); }
    Q_INVOKABLE void openBluetoothSettings();
    // The board in use over the air again (after the link dropped)
    Q_INVOKABLE void reconnect();
    // The device refuses this command over the network
    Q_INVOKABLE bool refusedOverWifi(int cmdId, bool isSet) const;

    // ── Settings > Wireless / Inputs (reads off the UI thread) ──
    Q_INVOKABLE void refreshSnapshot();
    Q_INVOKABLE void refreshInputs();
    // Settings > Inputs, written at once (USB only); `inputs` follows
    Q_INVOKABLE bool setWifiInput(int row, bool on);
    Q_INVOKABLE bool setWifiAutoSwitch(bool on);
    Q_INVOKABLE bool setVbanName(const QString &name);
    // Operations (USB only); progress and outcome arrive through `op`
    Q_INVOKABLE bool join(const QString &ssid, const QString &passphrase, int security);
    Q_INVOKABLE bool scan(const QString &hiddenSsid = QString());
    Q_INVOKABLE bool forgetNetwork();
    Q_INVOKABLE bool setJoinEnabled(bool on);
    Q_INVOKABLE bool provision(int port, bool allowReplace);
    Q_INVOKABLE bool disableControl();
    Q_INVOKABLE bool enableBluetoothControl(bool allowReplace);
    Q_INVOKABLE bool disableBluetoothControl();
    // A new access token, the control switches as they are
    Q_INVOKABLE bool newToken();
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
    void readingChanged();
    void inputsChanged();
    void bluetoothEditsChanged();
    void opChanged();
    // An operation finished: its name and outcome ({ok, error, ...})
    void opFinished(const QString &op, const QVariantMap &result);

private:
    static void event(uint32_t events, void *userData);
    void onEvents(uint32_t events);
    void readStatus();
    void readDevices();
    void readOp();
    void readInputs();
    void updateDiscovery();
    void deviceChanged();

    DSPiBridge *m_bridge;
    FfiCore *m_core;
    bool m_up = false;
    bool m_lookForHubs = false;
    uint32_t m_discovery = 0;
    QVariantMap m_status, m_snapshot, m_inputs, m_op, m_strings;
    QVariantList m_devices;
    QString m_noticeShown;
    QString m_errorShown;
    QStringList m_bluetoothSettings;  // the program and its arguments
    QString m_deviceKey;              // the board the snapshot and the inputs were read from
    quint64 m_readGeneration = 0;     // stale reads (another board) are dropped
    bool m_snapshotInFlight = false;
    bool m_snapshotAgain = false;     // asked for while one was in flight
    // The device reports that it joined, not the address that follows:
    // read again every 2 s until it has one
    QTimer m_addressTimer;
    int m_addressReads = 0;
    bool m_inputsInFlight = false;
    bool m_inputsAgain = false;
    bool m_inputsSaving = false;
    int m_inputSource = -1;
    int m_bluetoothEdits = -1;
    bool m_opWasRunning = false;
};

#endif // WIFICONTROLLER_H
