#include "WifiController.h"
#include "DSPiBridge.h"

#include <QDir>
#include <QJsonDocument>
#include <QPointer>
#include <QThreadPool>
#include <QDebug>

namespace {
// A dspi_wifi_* / dspi_radio_* JSON call: the length it needs comes back;
// read again with a bigger buffer when the first one was short.
template <typename F>
QVariant readJson(F call)
{
    QByteArray buf(4096, '\0');
    for (int attempt = 0; attempt < 3; attempt++) {
        const uint32_t need = call(buf.data(), uint32_t(buf.size()));
        if (need == 0) return QVariant();
        if (need <= uint32_t(buf.size()))
            return QJsonDocument::fromJson(QByteArray(buf.constData(), int(need) - 1)).toVariant();
        buf.resize(int(need) + 256);
    }
    return QVariant();
}
}

WifiController::WifiController(DSPiBridge *bridge, const QString &dataDir, QObject *parent)
    : QObject(parent), m_bridge(bridge), m_core(bridge->core())
{
    QDir().mkpath(dataDir);
    const QByteArray dir = dataDir.toUtf8();
    // Called here, on the UI thread: a command this thread sends over Wi-Fi
    // then never waits more than a second (as dspi_link_remote_init)
    m_up = dspi_wifi_init(m_core, dir.constData(), &WifiController::event, this);
    if (!m_up) qWarning() << "Wi-Fi: could not start";
    // {"wireless": {..., "bluetooth": {...}}, "bluetooth": {...}}: QML reads
    // the Wireless table, the Bluetooth copy under its "bluetooth" key
    const QVariantMap copy = readJson([](char *b, uint32_t n) { return dspi_radio_strings_json(b, n); }).toMap();
    m_strings = copy.value(QStringLiteral("wireless")).toMap();
    if (!m_strings.contains(QStringLiteral("bluetooth")))
        m_strings.insert(QStringLiteral("bluetooth"), copy.value(QStringLiteral("bluetooth")));

    // Another board, or the same one over another link: what the Wireless
    // page and the Bluetooth section showed belongs to the old one
    connect(m_bridge, &DSPiBridge::linkSelectionChanged, this, &WifiController::deviceChanged);
    connect(m_bridge, &DSPiBridge::devicesChanged, this, &WifiController::deviceChanged);
    // RADIO (0x12) moves the Wireless page; BT_STATE and now playing (0x13,
    // 0x14) the Bluetooth section's live status (macOS re-reads on the page)
    connect(m_bridge, &DSPiBridge::radioNotified, this, [this](int flags) {
        if (flags & NOTIFY_RADIO) {
            if (!m_snapshot.isEmpty()) refreshSnapshot();
        }
        if (flags & (NOTIFY_RADIO | NOTIFY_BT_STATE | NOTIFY_BT_NOW_PLAYING)) {
            if (!m_bluetooth.isEmpty()) refreshBluetooth();
        }
    });

    readStatus();
    readDevices();
    readOp();
}

WifiController::~WifiController()
{
    shutdown();
}

void WifiController::shutdown()
{
    if (!m_up) return;
    dspi_wifi_set_event_callback(m_core, nullptr, nullptr);
    dspi_wifi_set_discovery(m_core, 0);
    dspi_wifi_shutdown(m_core);
    m_up = false;
}

// ── Events (core threads) ──

void WifiController::event(uint32_t events, void *userData)
{
    auto *self = static_cast<WifiController *>(userData);
    QMetaObject::invokeMethod(self, [self, events]() { self->onEvents(events); }, Qt::QueuedConnection);
}

void WifiController::onEvents(uint32_t events)
{
    if (!m_up) return;
    if (events & (DSPI_WIFI_EVENT_STATUS | DSPI_WIFI_EVENT_NOTICE | DSPI_WIFI_EVENT_SELECTION)) readStatus();
    if (events & DSPI_WIFI_EVENT_DEVICES) readDevices();
    if (events & DSPI_WIFI_EVENT_RADIO) readOp();
}

void WifiController::readStatus()
{
    const QVariantMap st = readJson([this](char *b, uint32_t n) { return dspi_wifi_status_json(m_core, b, n); }).toMap();
    const bool changed = st != m_status;
    m_status = st;
    m_bridge->setWifiStatus(st);
    // A link notice ("USB disconnected. Continuing over Wi-Fi.", "Back on
    // USB.") shows for its 6 s where the other notices show (macOS
    // DeviceLinkStatus.notice, an info label)
    const QString notice = st.value("notice").toString();
    if (notice != m_noticeShown) {
        m_noticeShown = notice;
        if (!notice.isEmpty()) m_bridge->showLinkNotice(notice);
    }
    if (changed) emit statusChanged();
}

void WifiController::readDevices()
{
    const QVariantList d = readJson([this](char *b, uint32_t n) { return dspi_wifi_devices_json(m_core, b, n); }).toList();
    if (d != m_devices) {
        m_devices = d;
        emit devicesChanged();
    }
    updateDiscovery();
}

void WifiController::readOp()
{
    const QVariantMap o = readJson([this](char *b, uint32_t n) { return dspi_radio_op_json(m_core, b, n); }).toMap();
    if (o == m_op) return;
    m_op = o;
    emit opChanged();
    const bool running = o.value("running").toBool();
    if (m_opWasRunning && !running) {
        const QString name = o.value("op").toString();
        const QVariantMap result = o.value("result").toMap();
        // An operation that read the device back hands its snapshot over
        if (result.contains("snapshot")) {
            m_snapshot = QVariantMap{ { "ok", true }, { "snapshot", result.value("snapshot") } };
            emit snapshotChanged();
        }
        if (result.contains("bluetooth") || name == QLatin1String("reset_wireless")) refreshBluetooth();
        // The Bluetooth switches decide whether input source 7 is offered
        if (name == QLatin1String("set_bt_config") || name == QLatin1String("reset_wireless")) m_bridge->refreshBluetoothConfig();
        emit opFinished(name, result);
    }
    m_opWasRunning = running;
}

// ── Discovery ──

void WifiController::setLookForHubs(bool on)
{
    if (on == m_lookForHubs) return;
    m_lookForHubs = on;
    updateDiscovery();
}

// macOS: discovery runs while a Wi-Fi device is on record or the Link side
// looks for hubs on its own (re-checked as the routes change: adoption and
// resets emit DEVICES)
void WifiController::updateDiscovery()
{
    if (!m_up) return;
    const bool known = dspi_wifi_record_count(m_core) > 0;
    const uint32_t flags = (known || m_lookForHubs)
        ? uint32_t(DSPI_WIFI_DISCOVER_BROADCAST | DSPI_WIFI_DISCOVER_MDNS | DSPI_WIFI_DISCOVER_KNOWN) : 0u;
    if (flags == m_discovery) return;
    m_discovery = flags;
    dspi_wifi_set_discovery(m_core, flags);
}

// ── Control ──

bool WifiController::takeControl(const QString &serial)
{
    if (!m_up || serial.isEmpty()) return false;
    return dspi_wifi_take_control(m_core, serial.toUtf8().constData());
}

void WifiController::reconnect()
{
    const QString serial = m_status.value("serial").toString();
    if (m_up && !serial.isEmpty()) dspi_wifi_select(m_core, serial.toUtf8().constData());
}

bool WifiController::refusedOverWifi(int cmdId, bool isSet) const
{
    return dspi_wifi_refused_over_wifi(uint16_t(cmdId), isSet);
}

// ── Settings > Wireless / Bluetooth ──

void WifiController::deviceChanged()
{
    const QString key = m_bridge->selectedSerial() + (m_bridge->onWifi() ? QStringLiteral("/wifi") : QString());
    if (key == m_deviceKey) return;
    m_deviceKey = key;
    m_readGeneration++;
    m_snapshotInFlight = m_bluetoothInFlight = false;
    if (!m_snapshot.isEmpty()) { m_snapshot.clear(); emit snapshotChanged(); }
    if (!m_bluetooth.isEmpty()) { m_bluetooth.clear(); emit bluetoothChanged(); }
    clearOp();
}

// A few GETs: on the thread pool, one at a time, dropped when the board
// changed meanwhile
void WifiController::refreshSnapshot()
{
    if (!m_up || m_snapshotInFlight) return;
    m_snapshotInFlight = true;
    FfiCore *core = m_core;
    const quint64 generation = m_readGeneration;
    QPointer<WifiController> self(this);
    QThreadPool::globalInstance()->start([self, core, generation]() {
        const QVariantMap snap = readJson([core](char *b, uint32_t n) { return dspi_radio_snapshot_json(core, b, n); }).toMap();
        QMetaObject::invokeMethod(self, [self, snap, generation]() {
            if (!self || generation != self->m_readGeneration) return;
            self->m_snapshotInFlight = false;
            if (snap.isEmpty() || snap == self->m_snapshot) return;
            self->m_snapshot = snap;
            emit self->snapshotChanged();
        }, Qt::QueuedConnection);
    });
}

void WifiController::refreshBluetooth()
{
    if (!m_up || m_bluetoothInFlight) return;
    m_bluetoothInFlight = true;
    FfiCore *core = m_core;
    const quint64 generation = m_readGeneration;
    QPointer<WifiController> self(this);
    QThreadPool::globalInstance()->start([self, core, generation]() {
        const QVariantMap bt = readJson([core](char *b, uint32_t n) { return dspi_radio_bt_json(core, b, n); }).toMap();
        QMetaObject::invokeMethod(self, [self, bt, generation]() {
            if (!self || generation != self->m_readGeneration) return;
            self->m_bluetoothInFlight = false;
            if (bt.isEmpty() || bt == self->m_bluetooth) return;
            self->m_bluetooth = bt;
            emit self->bluetoothChanged();
        }, Qt::QueuedConnection);
    });
}

bool WifiController::join(const QString &ssid, const QString &passphrase, int security, const QString &country)
{
    if (!m_up) return false;
    QByteArray s = ssid.toUtf8(), p = passphrase.toUtf8(), c = country.trimmed().toUpper().toUtf8();
    const bool ok = dspi_radio_join(m_core, s.constData(), p.constData(), uint8_t(security), c.isEmpty() ? nullptr : c.constData());
    // The core has its own copy (zeroed after use); none stays here
    p.fill('\0');
    return ok;
}

bool WifiController::scan(const QString &hiddenSsid)
{
    if (!m_up) return false;
    const QByteArray h = hiddenSsid.trimmed().toUtf8();
    return dspi_radio_scan(m_core, h.isEmpty() ? nullptr : h.constData());
}

bool WifiController::forgetNetwork() { return m_up && dspi_radio_forget_network(m_core); }
bool WifiController::setJoinEnabled(bool on) { return m_up && dspi_radio_set_join_enabled(m_core, on); }

bool WifiController::provision(int port, bool allowReplace)
{
    if (!m_up) return false;
    // The record is named after the board (its own name once read)
    const QByteArray name = m_bridge->knownDeviceNames().value(m_bridge->selectedSerial()).toString().toUtf8();
    return dspi_radio_provision(m_core, uint16_t(qBound(0, port, 65535)), allowReplace, name.isEmpty() ? nullptr : name.constData());
}

bool WifiController::disableControl() { return m_up && dspi_radio_disable_control(m_core); }
bool WifiController::setOpenMode(bool on) { return m_up && dspi_radio_set_open_mode(m_core, on); }
bool WifiController::resetWireless() { return m_up && dspi_radio_reset(m_core, DSPI_RADIO_RESET_WIRELESS); }
bool WifiController::forgetPairings() { return m_up && dspi_radio_reset(m_core, DSPI_RADIO_RESET_PAIRINGS); }
bool WifiController::setBluetoothConfig(int bits) { return m_up && dspi_radio_set_bt_config(m_core, uint8_t(bits)); }

void WifiController::clearOp()
{
    m_opWasRunning = false;
    if (m_op.isEmpty()) return;
    // The core keeps the last outcome; the page forgets it
    m_op.clear();
    emit opChanged();
}
