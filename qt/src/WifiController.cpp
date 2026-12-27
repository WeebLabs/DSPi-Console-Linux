#include "WifiController.h"
#include "AppUpdater.h"
#include "DSPiBridge.h"

#include <QDir>
#include <QJsonDocument>
#include <QPointer>
#include <QProcess>
#include <QStandardPaths>
#include <QThreadPool>
#include <QDebug>
#include <utility>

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

// The Bluetooth page of the desktop's own settings, or a Bluetooth manager
// that is installed: the program and its arguments, empty where neither is
QStringList findBluetoothSettings()
{
    const QStringList desktops = QString::fromLocal8Bit(qgetenv("XDG_CURRENT_DESKTOP")).toLower().split(':');
    QList<QStringList> tries;
    if (desktops.contains("kde"))
        tries << QStringList { "systemsettings", "kcm_bluetooth" } << QStringList { "systemsettings5", "kcm_bluetooth" };
    if (desktops.contains("gnome") || desktops.contains("unity"))
        tries << QStringList { "gnome-control-center", "bluetooth" };
    if (desktops.contains("budgie"))
        tries << QStringList { "budgie-control-center", "bluetooth" };
    if (desktops.contains("pantheon"))
        tries << QStringList { "io.elementary.settings", "settings://network/bluetooth" };
    tries << QStringList { "blueman-manager" } << QStringList { "blueberry" } << QStringList { "overskride" };
    for (QStringList t : tries) {
        const QString program = QStandardPaths::findExecutable(t.takeFirst());
        if (!program.isEmpty()) return QStringList { program } + t;
    }
    return {};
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
    // the Wireless table, which has the inputs' copy under "bluetooth" and
    // "wifi_inputs"
    const QVariantMap copy = readJson([](char *b, uint32_t n) { return dspi_radio_strings_json(b, n); }).toMap();
    m_strings = copy.value(QStringLiteral("wireless")).toMap();
    if (!m_strings.contains(QStringLiteral("bluetooth")))
        m_strings.insert(QStringLiteral("bluetooth"), copy.value(QStringLiteral("bluetooth")));

    // Another board, or the same one over another link: what the Wireless
    // page and the Inputs page showed belongs to the old one
    connect(m_bridge, &DSPiBridge::linkSelectionChanged, this, &WifiController::deviceChanged);
    connect(m_bridge, &DSPiBridge::devicesChanged, this, &WifiController::deviceChanged);
    // RADIO (0x12) moves the Wireless page; BT_STATE and now playing (0x13,
    // 0x14) and the source masks (0x16) the inputs' live status (macOS
    // re-reads on the page)
    connect(m_bridge, &DSPiBridge::radioNotified, this, [this](int flags) {
        if (flags & NOTIFY_RADIO) {
            m_addressReads = 0;
            if (!m_snapshot.isEmpty()) refreshSnapshot();
        }
        if (flags & (NOTIFY_RADIO | NOTIFY_BT_STATE | NOTIFY_BT_NOW_PLAYING | NOTIFY_INPUT_SOURCES)) {
            if (!m_inputs.isEmpty()) refreshInputs();
        }
    });
    // The selected input leads the device's own status bits
    connect(m_bridge, &DSPiBridge::stateChanged, this, [this]() {
        const int source = m_bridge->inputSource();
        if (source == m_inputSource) return;
        const bool radio = source >= INPUT_SOURCE_BLUETOOTH || m_inputSource >= INPUT_SOURCE_BLUETOOTH;
        m_inputSource = source;
        if (m_inputs.isEmpty()) return;
        readInputs();
        if (radio) refreshInputs();
    });

    m_addressTimer.setSingleShot(true);
    m_addressTimer.setInterval(2000);
    connect(&m_addressTimer, &QTimer::timeout, this, &WifiController::refreshSnapshot);

    m_bluetoothSettings = findBluetoothSettings();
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
    if (events & DSPI_WIFI_EVENT_RADIO) {
        readInputs();
        readOp();
    }
}

void WifiController::readStatus()
{
    const QVariantMap st = readJson([this](char *b, uint32_t n) { return dspi_wifi_status_json(m_core, b, n); }).toMap();
    const bool changed = st != m_status;
    // A device out of reach is not connected until it answers again
    const bool reach = st.value("available") != m_status.value("available");
    m_status = st;
    m_bridge->setWifiStatus(st);
    if (reach) emit m_bridge->statusChanged();
    // A link notice ("Wi-Fi lost. Continuing over Bluetooth.", "Back on
    // USB.") shows for its 6 s where the other notices show (macOS
    // DeviceLinkStatus.notice, an info label)
    const QString notice = st.value("notice").toString();
    if (notice != m_noticeShown) {
        m_noticeShown = notice;
        if (!notice.isEmpty()) m_bridge->showLinkNotice(notice);
    }
    if (changed) emit statusChanged();
    // A pick that led nowhere, or a device given up on, has no line of its
    // own once nothing is in use
    const QString error = st.value("link").toString() == QLatin1String("usb") && st.value("access_problem").isNull()
        ? st.value("error").toString() : QString();
    if (error != m_errorShown) {
        m_errorShown = error;
        if (!error.isEmpty()) m_bridge->showNotice(error);
    }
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
        } else if (name == QLatin1String("join") && !m_snapshot.isEmpty()) {
            // A failed join has stored the network all the same
            refreshSnapshot();
        }
        const bool reset = name == QLatin1String("reset_wireless") || name == QLatin1String("forget_pairings");
        if (reset || name == QLatin1String("set_bt_config")) {
            // Applied, or a confirmed reset, which replaces unapplied edits
            if (result.value("ok").toBool()) setBluetoothEdits(-1);
            if (!m_inputs.isEmpty()) refreshInputs();
            // The switches decide which sources are offered
            m_bridge->refreshBluetoothConfig();
        }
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

void WifiController::unlockTokens()
{
    if (m_up) dspi_wifi_unlock_tokens(m_core);
}

void WifiController::reconnect()
{
    const QString serial = m_status.value("serial").toString();
    if (m_up && !serial.isEmpty()) dspi_wifi_select(m_core, serial.toUtf8().constData());
}

void WifiController::openBluetoothSettings()
{
    if (m_bluetoothSettings.isEmpty()) return;
    QProcess p;
    p.setProgram(m_bluetoothSettings.first());
    p.setArguments(m_bluetoothSettings.mid(1));
    // The AppImage's own libraries are not for the desktop's programs
    QProcessEnvironment env = QProcessEnvironment::systemEnvironment();
    const QString appDir = env.value("APPDIR");
    if (!appDir.isEmpty()) {
        env = AppUpdater::relaunchEnvironment(env, appDir);
        env.remove("QT_QPA_PLATFORMTHEME");
    }
    p.setProcessEnvironment(env);
    if (!p.startDetached()) qWarning() << "DSPi: could not open" << m_bluetoothSettings;
}

bool WifiController::refusedOverWifi(int cmdId, bool isSet) const
{
    return dspi_wifi_refused_over_wifi(uint16_t(cmdId), isSet);
}

// ── Settings > Wireless / Inputs ──

void WifiController::deviceChanged()
{
    const QString key = m_bridge->selectedSerial() + '/' + m_bridge->deviceLink();
    if (key == m_deviceKey) return;
    m_deviceKey = key;
    m_readGeneration++;
    m_addressTimer.stop();
    m_addressReads = 0;
    m_snapshotInFlight = m_inputsInFlight = m_snapshotAgain = m_inputsAgain = m_inputsSaving = false;
    emit readingChanged();
    setBluetoothEdits(-1);
    if (!m_snapshot.isEmpty()) { m_snapshot.clear(); emit snapshotChanged(); }
    if (!m_inputs.isEmpty()) { m_inputs.clear(); emit inputsChanged(); }
    clearOp();
}

// A few GETs: on the thread pool, one at a time, dropped when the board
// changed meanwhile
void WifiController::refreshSnapshot()
{
    if (!m_up) return;
    if (m_snapshotInFlight) { m_snapshotAgain = true; return; }
    m_snapshotInFlight = true;
    emit readingChanged();
    FfiCore *core = m_core;
    const quint64 generation = m_readGeneration;
    QPointer<WifiController> self(this);
    QThreadPool::globalInstance()->start([self, core, generation]() {
        const QVariantMap snap = readJson([core](char *b, uint32_t n) { return dspi_radio_snapshot_json(core, b, n); }).toMap();
        QMetaObject::invokeMethod(self, [self, snap, generation]() {
            if (!self || generation != self->m_readGeneration) return;
            self->m_snapshotInFlight = false;
            if (std::exchange(self->m_snapshotAgain, false)) self->refreshSnapshot();
            else emit self->readingChanged();
            if (snap.isEmpty()) return;
            // A read that got lost says so beside what was last read
            QVariantMap next = snap;
            const QVariantMap error = snap.value("error").toMap();
            if (!snap.value("ok").toBool() && self->m_snapshot.value("ok").toBool()
                && error.value("code").toString() != QLatin1String("radio_absent")) {
                next = self->m_snapshot;
                next.insert("error", error);
            }
            const QVariantMap now = next.value("snapshot").toMap();
            const bool addressDue = now.value("wifi_state").toString() == QLatin1String("joined")
                && now.value("ip").toString().isEmpty();
            if (!addressDue) self->m_addressReads = 0;
            else if (self->m_addressReads < 15) { self->m_addressReads++; self->m_addressTimer.start(); }
            if (next == self->m_snapshot) return;
            self->m_snapshot = next;
            emit self->snapshotChanged();
        }, Qt::QueuedConnection);
    });
}

void WifiController::refreshInputs()
{
    if (!m_up) return;
    if (m_inputsInFlight) { m_inputsAgain = true; return; }
    m_inputsInFlight = true;
    FfiCore *core = m_core;
    const quint64 generation = m_readGeneration;
    QPointer<WifiController> self(this);
    QThreadPool::globalInstance()->start([self, core, generation]() {
        dspi_radio_inputs_refresh(core);
        QMetaObject::invokeMethod(self, [self, generation]() {
            if (!self || generation != self->m_readGeneration) return;
            self->m_inputsInFlight = false;
            self->readInputs();
            if (std::exchange(self->m_inputsAgain, false)) self->refreshInputs();
        }, Qt::QueuedConnection);
    });
}

// What the core holds of them: no device access
void WifiController::readInputs()
{
    if (!m_up) return;
    m_inputSource = m_bridge->inputSource();
    const uint8_t source = uint8_t(m_inputSource);
    const QVariantMap in = readJson([this, source](char *b, uint32_t n) { return dspi_radio_inputs_json(m_core, source, b, n); }).toMap();
    if (in == m_inputs) return;
    m_inputs = in;
    // The device now holds what was edited
    if (in.value("ok").toBool() && in.value("config").toMap().value("raw").toInt() == m_bluetoothEdits) setBluetoothEdits(-1);
    emit inputsChanged();
    // The switches decide which sources are offered
    const bool saving = in.value("wifi").toMap().value("saving").toBool();
    if (std::exchange(m_inputsSaving, saving) && !saving) m_bridge->refreshBluetoothConfig();
}

void WifiController::setBluetoothEdits(int bits)
{
    if (bits == m_bluetoothEdits) return;
    m_bluetoothEdits = bits;
    emit bluetoothEditsChanged();
}

bool WifiController::setWifiInput(int row, bool on)
{
    const bool ok = m_up && dspi_radio_set_wifi_input(m_core, uint8_t(m_bridge->inputSource()), uint8_t(row), on);
    readInputs();
    return ok;
}

bool WifiController::setWifiAutoSwitch(bool on)
{
    const bool ok = m_up && dspi_radio_set_wifi_auto_switch(m_core, on);
    readInputs();
    return ok;
}

bool WifiController::setVbanName(const QString &name)
{
    const bool ok = m_up && dspi_radio_set_vban_name(m_core, name.toUtf8().constData());
    readInputs();
    return ok;
}

bool WifiController::join(const QString &ssid, const QString &passphrase, int security)
{
    if (!m_up) return false;
    QByteArray s = ssid.toUtf8(), p = passphrase.toUtf8();
    const bool ok = dspi_radio_join(m_core, s.constData(), p.constData(), uint8_t(security));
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
bool WifiController::enableBluetoothControl(bool allowReplace) { return m_up && dspi_radio_enable_ble(m_core, allowReplace); }
bool WifiController::disableBluetoothControl() { return m_up && dspi_radio_disable_ble(m_core); }
bool WifiController::newToken() { return m_up && dspi_radio_new_token(m_core); }
bool WifiController::setOpenMode(bool on) { return m_up && dspi_radio_set_open_mode(m_core, on); }
bool WifiController::resetWireless() { return m_up && dspi_radio_reset(m_core, DSPI_RADIO_RESET_WIRELESS); }
bool WifiController::forgetPairings() { return m_up && dspi_radio_reset(m_core, DSPI_RADIO_RESET_PAIRINGS); }
bool WifiController::setBluetoothConfig(int bits) { return m_up && dspi_radio_set_bt_config(m_core, uint8_t(bits)); }

void WifiController::clearOp()
{
    // One still running (a join) goes on showing
    if (m_op.isEmpty() || m_opWasRunning) return;
    // The core keeps the last outcome; the page forgets it
    m_op.clear();
    emit opChanged();
}
