#include "DSPiBridge.h"
#include "DeviceOperations.h"
#include "HostAudioFormat.h"
#include <QJsonArray>
#include <QRegularExpression>
#include <QJsonDocument>
#include <QJsonObject>
#include <QCoreApplication>
#include <QDebug>
#include <QSettings>
#include <QDateTime>
#include <QDir>
#include <QFile>
#include <QProcess>
#include <QJSEngine>
#include <QTemporaryFile>
#include <QThreadPool>
#include <cstring>
#include <cmath>
#include <array>

// Channel colors matching the macOS Console's ChannelPalette.
static const char *kInputColors[MAX_INPUTS] = {
    "#4A8FE3", // IN1 - blue
    "#F57373", // IN2 - red
    "#73C78C", // IN3 - green
    "#EDB34D", // IN4 - amber
    "#998CEB", // IN5 - violet
    "#E68CC7", // IN6 - pink
    "#66C7D1", // IN7 - teal
    "#CCB86B", // IN8 - olive
};

static const char *kOutputColors[MAX_OUTPUTS] = {
    "#45C2A3", // OUT1 - teal
    "#59D180", // OUT2 - green
    "#F0C459", // OUT3 - amber
    "#F2A64D", // OUT4 - orange
    "#598CF2", // OUT5 - blue
    "#8CB3F2", // OUT6 - light blue
    "#D97390", // OUT7 - rose
    "#F299A6", // OUT8 - pink
};

bool DSPiBridge::s_usbDisabled = false;

// A text from the core: `call` fills the buffer and returns the size it needs,
// so one that was too small is grown and filled again
template <typename F>
static QByteArray coreText(F call, int room = 4096) {
    QByteArray buf(room, '\0');
    for (int attempt = 0; attempt < 3; attempt++) {
        const uint32_t needed = call(buf.data(), uint32_t(buf.size()));
        if (needed == 0) break;
        if (needed <= uint32_t(buf.size())) return buf.left(int(needed) - 1);
        buf = QByteArray(int(needed) + 256, '\0');
    }
    return {};
}

DSPiBridge::DSPiBridge(QObject *parent)
    : QObject(parent)
{
    m_core = dspi_core_new();
    dspi_reload_by_job(m_core);
    m_operations = new DeviceOperations(this);
    connect(m_operations, &DeviceOperations::currentChanged, this, &DSPiBridge::operationChanged);
    connect(m_operations, &DeviceOperations::progressChanged, this, &DSPiBridge::operationProgressChanged);
    // Every state change may make the preset dirty or clean again
    connect(this, &DSPiBridge::stateChanged, this, &DSPiBridge::updatePresetDirty);
    connect(this, &DSPiBridge::stateChanged, this, [this]() { noteEnabledOutputs(true); });

    // Only the first input pair is visible on the graph by default
    for (int i = 0; i < kAppChannelCount; i++)
        m_channelVisible[i] = (i < 2);

    memset(&m_status, 0, sizeof(m_status));

    m_heldTimer = new QTimer(this);
    m_heldTimer->setSingleShot(true);
    m_heldTimer->setInterval(200);
    connect(m_heldTimer, &QTimer::timeout, this, &DSPiBridge::scheduleNotifications);

    m_saveTimer = new QTimer(this);
    m_saveTimer->setInterval(500);
    connect(m_saveTimer, &QTimer::timeout, this, [this]() {
        if (stateHeld() || !usable()) return;
        if (dspi_saving_poll(m_core)) savingUpdated();
        else updateSavePoll();
    });

    m_outputBlockTimer = new QTimer(this);
    m_outputBlockTimer->setInterval(50);
    connect(m_outputBlockTimer, &QTimer::timeout, this, [this]() {
        if (stateHeld()) return;
        const bool landed = !usable() || dspi_fetch_output_block(m_core);
        if (!landed && ++m_outputBlockPolls < 60) return;
        if (!landed) dspi_give_up_output_block(m_core);
        m_outputBlockTimer->stop();
        emit stateChanged();
        refreshPinMap(true);
        emit outputBlockSettled(landed);
    });

    connect(this, &DSPiBridge::stateChanged, this, [this]() {
        QStringList names;
        for (int ch = 0; ch < kAppChannelCount; ch++) names << channelName(ch);
        if (names == m_namesShown) return;
        m_namesShown = names;
        m_namesRevision++;
        emit namesChanged();
    });

    // Status timer (60ms)
    m_statusTimer = new QTimer(this);
    m_statusTimer->setInterval(60);
    connect(m_statusTimer, &QTimer::timeout, this, &DSPiBridge::pollStatus);
    m_statusTimer->start();

    // Hotplug timer (500ms)
    m_hotplugTimer = new QTimer(this);
    m_hotplugTimer->setInterval(500);
    connect(m_hotplugTimer, &QTimer::timeout, this, &DSPiBridge::pollHotplug);

    dspi_set_hotplug_callback(m_core, &DSPiBridge::hotplugCallback, this);
    m_hotplugTimer->start();

    m_notifyTimer = new QTimer(this);
    m_notifyTimer->setSingleShot(true);
    connect(m_notifyTimer, &QTimer::timeout, this, &DSPiBridge::processNotifications);
    m_lastNotify.start();
    dspi_set_notify_callback(m_core, &DSPiBridge::notifyCallback, this);
    dspi_set_refusal_callback(m_core, &DSPiBridge::refusalCallback, this);

    m_noticeTimer = new QTimer(this);
    m_noticeTimer->setSingleShot(true);
    connect(m_noticeTimer, &QTimer::timeout, this, [this]() { setNotice(QString(), QString(), 0, 1); });

    // A latency change is stored and applied on the device's main loop:
    // poll its status every 100 ms (up to 4 s) until it is no longer
    // pending, then re-read the option table (macOS setOutputLatency)
    m_latencyTimer = new QTimer(this);
    m_latencyTimer->setInterval(100);
    connect(m_latencyTimer, &QTimer::timeout, this, [this]() {
        if (!usable() || m_selectedSerial != m_latencySerial) { m_latencyTimer->stop(); return; }
        if (stateHeld()) return;
        if (slowLink()) {
            // Over a hub or Wi-Fi: on a worker, a tick skipped while one is out
            if (m_latencyRead.busy(m_loadGeneration)) return;
            m_latencyRead = { true, m_loadGeneration };
            FfiCore *core = m_core;
            const quint64 generation = m_loadGeneration;
            QThreadPool::globalInstance()->start([this, core, generation]() {
                dspi_set_thread_reads_capped(true);
                LatencyStatus st {};
                const bool read = dspi_fetch_latency_status(core, &st);
                dspi_set_thread_reads_capped(false);
                const bool pending = st.pending;
                QMetaObject::invokeMethod(this, [this, generation, read, pending]() {
                    if (generation != m_loadGeneration) return;
                    m_latencyRead.inFlight = false;
                    if (m_latencyTimer->isActive()) latencyPolled(read, pending);
                }, Qt::QueuedConnection);
            });
            return;
        }
        LatencyStatus st {};
        const bool read = dspi_fetch_latency_status(m_core, &st);
        latencyPolled(read, st.pending);
    });

    scanDevices();
}

// One latency status read after a set: done when it is no longer pending
// (or after 40 polls), then the option table is read again
void DSPiBridge::latencyPolled(bool read, bool pending)
{
    if (++m_latencyPolls < 40 && !(read && !pending)) return;
    m_latencyTimer->stop();
    dspi_fetch_output_latency(m_core);
    emit stateChanged();
}

DSPiBridge::~DSPiBridge()
{
    if (m_statusTimer) m_statusTimer->stop();
    if (m_hotplugTimer) m_hotplugTimer->stop();
    // Reads run on the pool (a remote board's meters, Stats, Control
    // Surfaces): every one ends before the core goes. Each is bounded by its
    // link's timeout; main() has already waited for them.
    QThreadPool::globalInstance()->waitForDone();
    if (m_loadJob) dspi_job_free(m_loadJob);
    if (m_core) dspi_core_free(m_core);
}

const DspState *DSPiBridge::state() const
{
    return dspi_get_state(m_core);
}

bool DSPiBridge::usable() const
{
    return connected() && state()->compat == COMPAT_OK;
}

// ── Channel mapping ──

int DSPiBridge::wire(int appCh) const
{
    auto *s = state();
    if (appCh < 0 || appCh >= kAppChannelCount) return -1;
    if (appCh < 2)
        return appCh < s->num_input_channels ? appCh : -1;
    if (appCh >= kAppExtraInputFirst) {
        int input = 2 + (appCh - kAppExtraInputFirst);
        return input < s->num_input_channels ? input : -1;
    }
    int output = appCh - 2;
    return output < s->num_output_channels ? s->num_input_channels + output : -1;
}

int DSPiBridge::appId(int wireCh) const
{
    auto *s = state();
    if (wireCh < 0 || wireCh >= s->num_channels) return -1;
    if (wireCh < s->num_input_channels)
        return wireCh < 2 ? wireCh : kAppExtraInputFirst + (wireCh - 2);
    return 2 + (wireCh - s->num_input_channels);
}

int DSPiBridge::outputOf(int appCh) const
{
    if (appCh < 2 || appCh >= kAppExtraInputFirst) return -1;
    int output = appCh - 2;
    return output < state()->num_output_channels ? output : -1;
}

int DSPiBridge::inputOf(int appCh) const
{
    int input = -1;
    if (appCh >= 0 && appCh < 2) input = appCh;
    else if (appCh >= kAppExtraInputFirst && appCh < kAppChannelCount)
        input = 2 + (appCh - kAppExtraInputFirst);
    return (input >= 0 && input < state()->num_input_channels) ? input : -1;
}

void DSPiBridge::markAllDirty()
{
    for (int i = 0; i < kAppChannelCount; i++) {
        m_magnitudeDirty[i] = true;
        m_magnitudeValid[i] = false;
    }
}

void DSPiBridge::markDirty(int appCh)
{
    if (appCh >= 0 && appCh < kAppChannelCount) {
        m_magnitudeDirty[appCh] = true;
        m_magnitudeValid[appCh] = false;
    }
}

// ── Hotplug ──

void DSPiBridge::hotplugCallback(uint8_t event, const char *serial, void *userData)
{
    auto *self = static_cast<DSPiBridge *>(userData);
    QString ser = QString::fromUtf8(serial);
    if (event == 0) {
        QMetaObject::invokeMethod(self, [self, ser]() {
            const QVariantMap st = self->wifiStatus();
            const QString awaited = st.value("awaited").toString();
            // The board waited for: read again, as it restarted
            const bool returning = ser == awaited && !self->m_isRemote;
            // Any other takes over a wireless device nobody picked, or one
            // that is out of reach
            const bool takesOver = self->onWireless() && ser != self->m_selectedSerial && !st.value("moving").toBool()
                                   && (st.value("auto").toBool() || !st.value("available").toBool());
            self->updateAvailable();
            emit self->deviceArrived(ser);
            // Opened and read here, whenever nothing is selected.
            // A board reached through a hub stays in use (the core reopened
            // a returning USB board for sharing only). The device in use over
            // the air, back on USB: the core reopens it there
            // (dspi_link_usb_changed) with its state kept
            if (returning || takesOver)
                self->selectDevice(ser);
            else if (awaited.isEmpty() && !self->m_isRemote && !self->onWireless() && st.value("connecting").isNull()
                     && !self->m_loading && (self->m_selectedSerial.isEmpty() || !self->deviceOpen()))
                self->selectDevice(ser);
            emit self->usbChanged();
        }, Qt::QueuedConnection);
    } else {
        QMetaObject::invokeMethod(self, [self, ser]() {
            const bool ours = self->m_selectedSerial == ser && !self->m_isRemote && !self->onWireless();
            if (ours) dspi_disconnect(self->m_core);
            self->updateAvailable();
            emit self->deviceDeparted(ser);
            // The core says here whether the board is expected back
            // (dspi_link_usb_changed)
            emit self->usbChanged();
            if (!ours) return;
            self->m_awaited = self->wifiStatus().value("awaited").toString();
            if (self->m_awaited == ser)
                emit self->statusChanged();
            else
                self->dropSelection();
        }, Qt::QueuedConnection);
    }
}

// The board in use is gone for good: another USB board, or nothing selected
void DSPiBridge::dropSelection()
{
    m_awaited.clear();
    m_connectionError.clear();
    if (!m_availableSerials.isEmpty()) {
        selectDevice(m_availableSerials.first());
        return;
    }
    m_selectedSerial.clear();
    m_linkKey.clear();
    loadPinMap();
    markAllDirty();
    emit stateChanged();
    emit statusChanged();
}

QVariantMap DSPiBridge::wifiStatus() const
{
    const QByteArray json = coreText([this](char *b, uint32_t n) { return dspi_wifi_status_json(m_core, b, n); });
    return QJsonDocument::fromJson(json).toVariant().toMap();
}

void DSPiBridge::setWifiStatus(const QVariantMap &status)
{
    const QString link = status.value("link").toString();
    const bool wifi = link == QLatin1String("wifi"), bluetooth = link == QLatin1String("ble");
    if (wifi != m_onWifi || bluetooth != m_onBluetooth) {
        m_onWifi = wifi;
        m_onBluetooth = bluetooth;
        m_statusInFlight = false;
        emit linkSelectionChanged();
    }
    const QString awaited = status.value("awaited").toString();
    if (m_awaited.isEmpty() || awaited == m_awaited) return;
    const QString gone = std::exchange(m_awaited, QString());
    // Not back in time, and nothing else was picked
    if (gone == m_selectedSerial && !onWireless() && !m_isRemote && !m_loading && !deviceOpen()) dropSelection();
}

QString DSPiBridge::deviceLink() const
{
    if (m_isRemote) return m_hubLink.isEmpty() ? QStringLiteral("usb") : m_hubLink;
    return m_onWifi ? QStringLiteral("wifi") : m_onBluetooth ? QStringLiteral("ble") : QStringLiteral("usb");
}

void DSPiBridge::refreshBluetoothConfig()
{
    if (!usable()) return;
    dspi_fetch_wireless_sources(m_core);
    emit stateChanged();
}

// ── Device notifications ──

// Called on the core's listener thread when notifications are queued
void DSPiBridge::notifyCallback(void *userData)
{
    auto *self = static_cast<DSPiBridge *>(userData);
    QMetaObject::invokeMethod(self, [self]() { self->scheduleNotifications(); }, Qt::QueuedConnection);
}

// Called on whichever thread the device refused a write on
void DSPiBridge::refusalCallback(void *userData)
{
    auto *self = static_cast<DSPiBridge *>(userData);
    QMetaObject::invokeMethod(self, [self]() { self->processRefusals(); }, Qt::QueuedConnection);
}

// Log each refusal, then re-read the device once: what it holds may differ
// from what the UI shows (as the macOS Console's resync after a refusal)
void DSPiBridge::processRefusals()
{
    char message[192], detail[192];
    QString lastMessage, lastDetail;
    while (dspi_next_refusal(m_core, message, sizeof(message), detail, sizeof(detail))) {
        qWarning().noquote() << "DSPi:" << message << "-" << detail;
        lastMessage = QString::fromUtf8(message);
        lastDetail = QString::fromUtf8(detail);
    }
    if (lastMessage.isEmpty()) return;
    // The newest refusal shows for 5 s in the status area (macOS
    // DeviceRefusalNotice.post); its hover text names the command
    showNotice(lastMessage, lastDetail, 5, 1);
    if (m_resyncPending) return;
    m_resyncPending = true;
    QTimer::singleShot(150, this, [this]() {
        m_resyncPending = false;
        if (usable() && !m_operations->waiting("resync"))
            m_operations->run({ { "op", "resync" } }, [this](const QJsonObject &result) { reloaded(result); });
    });
}

// ── Transient notice ──

void DSPiBridge::setNotice(const QString &text, const QString &detail, int ms, int lines)
{
    m_noticeTimer->stop();
    if (!text.isEmpty()) m_noticeTimer->start(ms);
    if (text == m_noticeText && detail == m_noticeDetail && lines == m_noticeLines) return;
    m_noticeText = text;
    m_noticeDetail = detail;
    m_noticeLines = lines;
    emit noticeChanged();
}

void DSPiBridge::showNotice(const QString &text, const QString &detail, int seconds, int lines)
{
    if (!m_noticeIcon.isEmpty()) { m_noticeIcon.clear(); emit noticeChanged(); }
    setNotice(text, detail, qMax(1, seconds) * 1000, qBound(1, lines, 2));
}

void DSPiBridge::showSuccess(const QString &text, int seconds)
{
    if (m_noticeIcon != QLatin1String("check")) { m_noticeIcon = QStringLiteral("check"); emit noticeChanged(); }
    setNotice(text, QString(), qMax(1, seconds) * 1000, 1);
}

void DSPiBridge::showLinkNotice(const QString &text)
{
    if (text.isEmpty()) return;
    // Informational: secondary, with the swap arrows (macOS link notice .info)
    if (m_noticeIcon != QLatin1String("swap")) { m_noticeIcon = QStringLiteral("swap"); emit noticeChanged(); }
    setNotice(text, QString(), 6000, 1);   // DeviceLinkStatus notice: 6 s
}

void DSPiBridge::showLockNotice(const QString &text)
{
    if (text.isEmpty()) return;
    if (m_noticeIcon != QLatin1String("lock")) { m_noticeIcon = QStringLiteral("lock"); emit noticeChanged(); }
    setNotice(text, QString(), 4000, 1);   // LOCK_NOTICE_SECONDS
}

// ── Names ──

QString DSPiBridge::nameString(const uint8_t *name)
{
    int n = 0;
    while (n < NAME_LEN && name[n]) n++;
    return QString::fromLatin1(reinterpret_cast<const char *>(name), n);
}

QString DSPiBridge::deviceName() const
{
    return deviceNameSupported() ? nameString(state()->device_name) : QString();
}

// The picker names each local board by the name last read from it this
// session (macOS knownDeviceNames)
void DSPiBridge::rememberDeviceName()
{
    if (m_selectedSerial.isEmpty() || !deviceNameSupported()) return;
    m_knownNames[m_selectedSerial] = deviceName();
}

QString DSPiBridge::deviceTitle(const QString &serial) const
{
    const QString name = m_knownNames.value(serial).toString();
    if (!name.isEmpty()) return name;
    return serial.length() >= 8 ? QString("DSPi (%1)").arg(serial.right(8)) : QStringLiteral("DSPi");
}

QStringList DSPiBridge::sourceNames() const
{
    QStringList l;
    for (int i = 0; i < SOURCE_NAME_SLOTS; i++)
        l.append(sourceNamesSupported() ? nameString(state()->source_names[i]) : QString());
    return l;
}

QString DSPiBridge::builtInSourceTitle(int source) const
{
    switch (source) {
    case 0: return "USB";
    case 1: return state()->spdif_rx_count > 1 ? "S/PDIF 1" : "S/PDIF";
    case 2: return "I2S";
    case 3: return "ADAT";
    case 4: case 5: case 6: return QString("S/PDIF %1").arg(source - 2);
    case 7: return "Bluetooth";
    case 8: return "AirPlay";
    case 9: return "VBAN";
    default: return QString("Source %1").arg(source);
    }
}

QString DSPiBridge::inputSourceTitle(int source) const
{
    if (sourceNamesSupported() && source >= 0 && source < SOURCE_NAME_SLOTS) {
        const QString n = nameString(state()->source_names[source]);
        if (!n.isEmpty()) return n;
    }
    return builtInSourceTitle(source);
}

// Every source the board has, for the Source Names rows (macOS
// allInputSources and InputSourceNameRow's detail)
QVariantList DSPiBridge::allInputSources() const
{
    auto *s = state();
    QVariantList list;
    // Firmware with INPUT.SOURCES says itself which it has; else as below
    auto exists = [s](int id, bool fallback) {
        return s->input_sources_supported ? ((s->input_sources_valid >> id) & 1) != 0 : fallback;
    };
    auto add = [&](int id, const QString &detail, const QString &icon) {
        QVariantMap m;
        m["id"] = id;
        m["builtIn"] = builtInSourceTitle(id);
        m["title"] = inputSourceTitle(id);
        m["detail"] = detail;
        m["icon"] = icon;
        list.append(m);
    };
    add(0, "Audio from the computer", "plug");
    // Every S/PDIF input the build has (macOS: multiSpdifSupported ?
    // spdifInputCount : 1), named whether or not it is in the block now;
    // until the pin map has read the build's limit, the inputs in the block.
    // I2S is listed unconditionally: every V42 build answers I2S_RX_PIN
    const int limit = m_pinMap.value(QStringLiteral("spdifLimit")).toInt();
    const int spdif = qBound(1, limit > 0 ? limit : int(s->spdif_rx_count), 4);
    for (int k = 0; k < 4; k++) {
        if (!exists(k == 0 ? 1 : 3 + k, k < spdif)) continue;
        const int pin = s->spdif_rx_pins[k];
        add(k == 0 ? 1 : 3 + k, pin != 0xFF ? QString("Receiver on GPIO %1").arg(pin) : QStringLiteral("S/PDIF receiver"), "input");
    }
    if (exists(2, true)) add(2, "External I2S device", "waveform");
    if (exists(3, s->platform_id == 1))
        add(3, s->adat_input_pin == 0xFF ? QStringLiteral("Lightpipe, no pin assigned")
                                         : QString("Lightpipe on GPIO %1").arg(s->adat_input_pin), "fibre");
    // A board with the Bluetooth input (macOS allInputSources)
    if (exists(7, s->bluetooth_supported)) add(7, "From paired devices", "bluetooth");
    return list;
}

QString DSPiBridge::sanitizeName(const QString &name) const
{
    QString out;
    for (QChar c : name) {
        if (c.unicode() >= 32 && c.unicode() < 127) out.append(c);
        if (out.length() >= NAME_LEN - 1) break;
    }
    return out;
}

void DSPiBridge::setDeviceName(const QString &name)
{
    if (!deviceNameSupported()) return;
    const QByteArray utf8 = sanitizeName(name).trimmed().toLatin1();
    emit aboutToEdit(HISTORY_DEVICE);
    dspi_set_device_name(m_core, utf8.constData());
    rememberDeviceName();
    emit stateChanged();
}

void DSPiBridge::setSourceName(int source, const QString &name)
{
    if (!sourceNamesSupported() || source < 0 || source >= SOURCE_NAME_SLOTS) return;
    const QByteArray utf8 = sanitizeName(name).trimmed().toLatin1();
    emit aboutToEdit(HISTORY_DEVICE);
    dspi_set_source_name(m_core, uint8_t(source), utf8.constData());
    emit stateChanged();
}

// ── Output latency ──

QVariantMap DSPiBridge::latency() const
{
    auto *s = state();
    QVariantMap m;
    m["supported"] = usable() && s->latency_supported;
    m["requestedId"] = int(s->latency.requested_id);
    m["effectiveId"] = int(s->latency.effective_id);
    m["effectiveUs"] = int(s->latency.effective_us);
    m["targetFrames"] = int(s->latency.target_frames);
    m["batchFrames"] = int(s->latency.batch_frames);
    m["pending"] = s->latency.pending;
    bool pwm = false;
    // Only the slots that run hold the latency back
    for (int i = 0; s->outputs_on && i < qMin<int>(s->output_slot_count, MAX_PHYSICAL_OUTPUTS); i++)
        pwm |= s->output_types[i] == OUTPUT_TYPE_PWM;
    m["anySlotPwm"] = pwm;
    QVariantList options;
    for (int i = 0; i < qMin<int>(s->latency_option_count, MAX_LATENCY_OPTIONS); i++) {
        const LatencyOption &o = s->latency_options[i];
        options.append(QVariantMap{ { "id", int(o.id) }, { "flags", int(o.flags) }, { "latencyUs", int(o.latency_us) },
                                    { "batchUs", int(o.batch_us) }, { "effectiveUs", int(o.effective_us) } });
    }
    m["options"] = options;
    return m;
}

// Re-read the latency status and table; a change redraws
void DSPiBridge::refreshOutputLatency()
{
    if (!usable() || m_latencyTimer->isActive()) return;
    const QVariantMap before = latency();
    dspi_fetch_output_latency(m_core);
    if (latency() != before) emit stateChanged();
}

void DSPiBridge::setOutputLatency(int id)
{
    if (!usable() || id < 1 || id > 255) return;
    // A refusal (an option below 3 ms while a slot is PWM) shows as the
    // notice; the poll then finds nothing pending and re-reads the table
    emit aboutToEdit(HISTORY_DEVICE);
    dspi_set_output_latency(m_core, uint8_t(id));
    m_latencySerial = m_selectedSerial;
    m_latencyPolls = 0;
    m_latencyTimer->start();
}

void DSPiBridge::scheduleNotifications()
{
    if (m_notifyTimer->isActive()) return;
    qint64 wait = 30 - m_lastNotify.elapsed();
    m_notifyTimer->start(wait > 0 ? int(wait) : 0);
}

// Apply what another source changed on the device (hardware controls, the OS
// volume, another host, a preset load); our own writes are not echoed back
void DSPiBridge::processNotifications()
{
    // The core wakes us once per batch: what waits here is drained when the
    // gate opens (endLoading, setDeviceFlowRunning, operationEnded)
    if (stateHeld()) { m_notifyDeferred = true; return; }
    m_notifyDeferred = false;
    m_lastNotify.restart();
    NotifyResult r = {};
    // What a backup or restore's own preset loads announced is stale: the run
    // kept the baseline itself, and taking a preset load among these as the
    // preset would mark the unsaved changes it put back as saved
    if (m_staleNotifications) {
        m_staleNotifications = false;
        dspi_process_stale_notifications(m_core, &r);
    } else {
        dspi_process_notifications(m_core, &r);
    }
    emit notificationsArrived();
    if ((r.flags & NOTIFY_RELOAD) && !m_operations->waiting("reload"))
        m_operations->run({ { "op", "reload" } }, [this](const QJsonObject &result) { reloaded(result); });
    if (r.flags & NOTIFY_SIGGEN) emit siggenNotified();
    // The S/PDIF format or decode state moved: the event carries four bytes,
    // the burst and stream fields are one read away (a probing receiver's
    // view settles within ~50 ms, macOS `onSpdifFormat`)
    if (r.flags & NOTIFY_SPDIF_FORMAT) {
        bitstreamFetched();
        QTimer::singleShot(50, this, [this]() { refreshBitstreamStatus(); });
    }
    const auto radio = r.flags & (NOTIFY_RADIO | NOTIFY_BT_STATE | NOTIFY_BT_NOW_PLAYING | NOTIFY_BT_AAC | NOTIFY_INPUT_SOURCES);
    if (radio) emit radioNotified(int(radio));
    // Partner values of a link wait for the local edit they follow
    if (r.flags & NOTIFY_HELD) m_heldTimer->start();
    if (r.flags & NOTIFY_OUTPUT_BLOCK) awaitOutputBlock();
    if (r.flags & NOTIFY_SAVING) savingUpdated();
    if (r.flags & (NOTIFY_CS_AUX | NOTIFY_IR_LEARN | NOTIFY_CS_AUTOMATION))
        emit csNotified(r.flags & NOTIFY_CS_AUX, r.flags & NOTIFY_IR_LEARN, r.flags & NOTIFY_CS_AUTOMATION);
    // A board or source name was stored (by anyone): its labels follow
    if (r.flags & NOTIFY_NAMES) rememberDeviceName();
    // The pin map: a whole-state invalidation re-reads it whatever the
    // generation says (and a preset load or bulk apply may have replaced
    // pins); otherwise only when the generation moved (macOS)
    if (r.flags & NOTIFY_PIN_RESYNC) {
        m_pinReport |= bool(r.flags & NOTIFY_PIN_RESTORED);
        refreshPinMap(true);
    } else if ((r.flags & NOTIFY_PIN_MAP) && m_pinMap.value("generation").toUInt() != r.pin_generation) {
        refreshPinMap(false);
    }
    if (!(r.flags & NOTIFY_STATE)) {
        if (r.flags & NOTIFY_NAMES) emit stateChanged();
        return;
    }

    if (r.flags & NOTIFY_REFRESHED) {
        markAllDirty();
    } else {
        for (int w = 0; w < MAX_CHANNELS; w++)
            if ((r.filter_channels >> w) & 1u) markDirty(appId(w));
    }
    if (r.flags & NOTIFY_INPUT_FORMAT) pollStatus();

    emit stateChanged();
    if (r.flags & NOTIFY_CURVES) emit magnitudesChanged();
}

// ── Timers ──

void DSPiBridge::pollStatus()
{
    if (deviceFlowRunning() || !usable()) return;
    bool anyLimiter = false;
    for (int o = 0; o < state()->num_output_channels; o++)
        anyLimiter |= state()->limiter_enabled[o];
    const bool limiterTick = anyLimiter && m_limiterWatchers > 0 && (++m_pollTick % 4) == 0;
    if (!anyLimiter) memset(m_limiterGR, 0, sizeof(m_limiterGR));

    // Never on the UI thread, also over USB: the board answers nothing while
    // it applies a control or writes flash. One at a time, and dropped if the
    // board changed meanwhile (macOS polls on its own queue)
    if (m_statusInFlight) return;
    m_statusInFlight = true;
    FfiCore *core = m_core;
    const quint64 generation = m_loadGeneration;
    QThreadPool::globalInstance()->start([this, core, generation, limiterTick]() {
        SystemStatus st {};
        const bool ok = dspi_fetch_status(core, &st);
        if (ok && st.clip_flags) dspi_clear_clips(core);
        std::array<float, MAX_OUTPUTS> gr {};
        const bool grOk = ok && limiterTick && dspi_fetch_limiter_meter(core, gr.data());
        QMetaObject::invokeMethod(this, [this, ok, st, grOk, gr, generation, limiterTick]() {
            if (generation != m_loadGeneration) return;
            m_statusInFlight = false;
            if (ok && usable()) applyStatus(st, grOk, gr.data(), limiterTick);
        }, Qt::QueuedConnection);
    });
}

// One meter reading: clips latched, limiter gain reduction, the decode
// state re-read when the live input count disagrees with it
void DSPiBridge::applyStatus(SystemStatus newStatus, bool limiterRead, const float *gr, bool limiterTick)
{
    Q_UNUSED(limiterTick);
    {
        // Clip flags are sticky on the device. Latch each clip here with a
        // timestamp and read-then-clear the device flags, so a clip marker
        // clears itself 10 s after the last clip (as on the macOS Console).
        qint64 now = QDateTime::currentMSecsSinceEpoch();
        if (newStatus.clip_flags) {
            for (int w = 0; w < MAX_CHANNELS; w++)
                if ((newStatus.clip_flags >> w) & 1u) m_lastClipMs[w] = now;
        }
        uint32_t latched = 0;
        for (int w = 0; w < MAX_CHANNELS; w++)
            if (m_lastClipMs[w] && now - m_lastClipMs[w] < 10000) latched |= (1u << w);
        newStatus.clip_flags = latched;

        bool changed = memcmp(&m_status, &newStatus, sizeof(SystemStatus)) != 0;
        m_status = newStatus;

        if (limiterRead && memcmp(gr, m_limiterGR, sizeof(m_limiterGR)) != 0) {
            memcpy(m_limiterGR, gr, sizeof(m_limiterGR));
            changed = true;
        }
        m_decodeTick = (m_decodeTick + 1) & 0x0F;
        if (m_decodeTick == 0 || m_hostSerial != m_selectedSerial) readHostInputs();
        const bool relayout = liveInputCount() != m_liveInputs;
        if (changed || relayout) emit statusChanged();
        // Inputs that just became active would otherwise stay off the graph
        if (relayout) {
            m_liveInputs = liveInputCount();
            emit defaultVisibilityReset();
        }

        // Decode state: SPDIF_FORMAT events drive it, but a lost event would
        // leave the 2/6 input layout stuck, so re-read whenever the live input
        // count disagrees; while decoding also at the slow cadence, as the
        // firmware pushes nothing when a stream's layout or dialnorm changes
        // (macOS `pollStatus`)
        const auto *s = state();
        bool spdif = s->input_source == 1 || (s->input_source >= 4 && s->input_source <= 6);
        if (s->decode_supported && spdif) {
            bool decoding = s->bitstream.flags & SPDIF_BS_FLAG_DECODE_ACTIVE;
            bool mismatch = (m_status.active_input_channels >= 6) != decoding;
            if ((mismatch && (m_decodeTick & 3) == 0) || (decoding && m_decodeTick == 0))
                refreshBitstreamStatus();
        }
    }
}

void DSPiBridge::pollHotplug()
{
    // The scan reads every board's serial number: not while one is writing its
    // flash, unless that takes so long that it may have been unplugged
    if (s_usbDisabled || deviceFlowRunning() || (m_operations->running() && !m_operations->slow())) return;
    dspi_poll_hotplug(m_core);
    // Retry the scan while disconnected: covers an initial scan that ran
    // before USB enumeration finished.
    if (!deviceOpen())
        scanDevices();
    updateInaccessible();
}

// ── Property getters ──

// Not before it is read: there is nothing to show of it yet
bool DSPiBridge::deviceOpen() const { return !m_loading && dspi_is_connected(m_core); }

bool DSPiBridge::connected() const {
    // As macOS: a legacy (1.1.6) board publishes only its protocol state,
    // never "connected"; the UI stays disconnected and the version banner
    // offers the update.
    if (!deviceOpen()) return false;
    DspiProtocolInfo info;
    dspi_protocol_info(m_core, &info);
    return info.kind == DSPI_PROTOCOL_PAGED;
}
QString DSPiBridge::selectedSerial() const { return m_selectedSerial; }
QStringList DSPiBridge::availableSerials() const { return m_availableSerials; }

QString DSPiBridge::platformName() const {
    return state()->platform_id == 1 ? "RP2350" : "RP2040";
}

int DSPiBridge::numInputChannels() const { return state()->num_input_channels; }
int DSPiBridge::numOutputChannels() const { return state()->num_output_channels; }

QString DSPiBridge::firmwareVersion() const {
    auto *s = state();
    if (!deviceOpen() || (s->fw_major == 0 && s->fw_minor == 0 && s->fw_patch == 0)) return "";
    QString v = QString("%1.%2.%3").arg(s->fw_major).arg(s->fw_minor).arg(s->fw_patch);
    if (s->fw_beta == FW_BETA_EARLY) v += " early beta";
    else if (s->fw_beta) v += QString("-beta%1").arg(s->fw_beta);
    return v;
}

int DSPiBridge::compat() const { return deviceOpen() ? state()->compat : COMPAT_UNKNOWN; }

QString DSPiBridge::compatMessage() const {
    switch (compat()) {
    case COMPAT_FIRMWARE_TOO_OLD:
        return QString("This DSPi runs firmware %1, which is too old for this Console. "
                       "Update it to firmware %2.").arg(firmwareVersion().isEmpty() ? "older than 1.1.6" : firmwareVersion(),
                                                        QCoreApplication::applicationVersion());
    case COMPAT_FIRMWARE_TOO_NEW:
        // A newer protocol major can't be asked for its version
        if (firmwareVersion().isEmpty())
            return "This DSPi runs newer firmware than this Console understands. Update the Console.";
        return QString("This DSPi runs firmware %1, which is newer than this Console understands. "
                       "Update the Console.").arg(firmwareVersion());
    default:
        return "";
    }
}

float DSPiBridge::maxDelayMs() const { return dspi_max_delay_ms(m_core); }

float DSPiBridge::preampDB() const { return state()->input_preamp_db[0]; }
bool DSPiBridge::bypass() const { return state()->bypass; }

float DSPiBridge::masterVolumeDB() const { return state()->master_volume_db; }
float DSPiBridge::userVolumeDB() const { return state()->user_volume_db; }
bool DSPiBridge::loudnessEnabled() const { return state()->loudness_enabled; }
float DSPiBridge::loudnessRefSPL() const { return state()->loudness_ref_spl; }
float DSPiBridge::loudnessIntensity() const { return state()->loudness_intensity; }
int DSPiBridge::loudnessOutputMask() const { return state()->loudness_output_mask; }
bool DSPiBridge::loudnessTreble() const { return state()->loudness_treble; }

bool DSPiBridge::crossfeedEnabled() const { return state()->crossfeed_enabled; }
int DSPiBridge::crossfeedPreset() const { return state()->crossfeed_preset; }
float DSPiBridge::crossfeedFreq() const { return state()->crossfeed_freq; }
float DSPiBridge::crossfeedFeed() const { return state()->crossfeed_feed; }
bool DSPiBridge::crossfeedITD() const { return state()->crossfeed_itd; }
int DSPiBridge::crossfeedOutputPairMask() const { return state()->crossfeed_output_pair_mask; }

int DSPiBridge::cpu0() const { return m_status.cpu0; }
int DSPiBridge::cpu1() const { return m_status.cpu1; }


int DSPiBridge::activePresetSlot() const { return state()->active_preset_slot; }
int DSPiBridge::presetOccupied() const { return state()->preset_occupied; }
int DSPiBridge::presetStartupMode() const { return state()->preset_startup_mode; }
int DSPiBridge::presetDefaultSlot() const { return state()->preset_default_slot; }

// ── Channel identity ──

bool DSPiBridge::channelExists(int ch) const { return wire(ch) >= 0; }

bool DSPiBridge::isInputChannel(int ch) const { return inputOf(ch) >= 0; }

int DSPiBridge::inputAppId(int input) const {
    if (input < 0 || input >= state()->num_input_channels) return -1;
    return input < 2 ? input : kAppExtraInputFirst + (input - 2);
}

float DSPiBridge::peakLevel(int ch) const {
    int w = wire(ch);
    return w >= 0 ? m_status.peaks[w] : 0.0f;
}

bool DSPiBridge::isClipping(int ch) const {
    int w = wire(ch);
    return w >= 0 && ((m_status.clip_flags >> w) & 1u);
}

QString DSPiBridge::channelName(int ch) const {
    int w = wire(ch);
    if (w < 0) return "";
    QString name = QString::fromUtf8(reinterpret_cast<const char *>(state()->channel_names[w]));
    int in = inputOf(ch);
    // The firmware's S/PDIF defaults alternate "SPDIF L" / "SPDIF R" across
    // every input, which reads wrong once a decoded 5.1 stream fills inputs
    // 1-6: relabel only those defaults, a name the user chose is kept
    // (macOS `inputChannelName`)
    if (in >= 0 && in < 6 && decodeActive() && (name.endsWith(" L") || name.endsWith(" R"))) {
        static const char *const labels[6] = { "L", "R", "C", "LFE", "Ls", "Rs" };
        const QString prefix = name.left(name.size() - 2);
        static const QRegularExpression numbered("^SPDIF [2-4]$");
        if (prefix == "SPDIF" || numbered.match(prefix).hasMatch())
            return prefix + " " + labels[in];
    }
    if (!name.isEmpty()) return name;
    if (in >= 0) return in < 2 ? (in == 0 ? "USB L" : "USB R") : QString("Input %1").arg(in + 1);
    int out = outputOf(ch);
    return QString("Output %1").arg(out + 1);
}

QString DSPiBridge::channelColor(int ch) const {
    int in = inputOf(ch);
    if (in >= 0) return QString::fromUtf8(kInputColors[in]);
    int out = outputOf(ch);
    if (out < 0) return "#FFFFFF";
    return QString::fromUtf8(kOutputColors[out % MAX_OUTPUTS]);
}

QString DSPiBridge::channelDescriptor(int ch) const {
    int in = inputOf(ch);
    if (in >= 0) return QString("IN%1").arg(in + 1);
    int out = outputOf(ch);
    return out >= 0 ? QString("OUT%1").arg(out + 1) : QString();
}

// ── PEQ bands ──

#define BAND_OR(ch, band, fallback)                                            \
    int w = wire(ch);                                                          \
    if (w < 0 || band < 0 || band >= BANDS_PER_CHANNEL) return fallback;       \
    const FilterParams &f = state()->filters[w][band];

int DSPiBridge::filterType(int ch, int band) const { BAND_OR(ch, band, 0) return f.filter_type; }
float DSPiBridge::filterFreq(int ch, int band) const { BAND_OR(ch, band, 1000.0f) return f.freq; }
float DSPiBridge::filterGain(int ch, int band) const { BAND_OR(ch, band, 0.0f) return f.gain; }
float DSPiBridge::filterQ(int ch, int band) const { BAND_OR(ch, band, 0.707f) return f.q; }
float DSPiBridge::filterQp(int ch, int band) const { BAND_OR(ch, band, 0.707f) return f.qp; }
bool DSPiBridge::filterBypass(int ch, int band) const { BAND_OR(ch, band, false) return f.bypass; }

#undef BAND_OR

// ── Crossover bands ──

#define XOVER_OR(ch, band, fallback)                                           \
    if (outputOf(ch) < 0 || band < 0 || band >= MAX_XOVER_BANDS) return fallback; \
    const FilterParams &f = state()->xover[wire(ch)][band];

int DSPiBridge::crossoverType(int ch, int band) const { XOVER_OR(ch, band, 0) return f.filter_type; }
float DSPiBridge::crossoverFreq(int ch, int band) const { XOVER_OR(ch, band, 1000.0f) return f.freq; }
bool DSPiBridge::crossoverBypass(int ch, int band) const { XOVER_OR(ch, band, false) return f.bypass; }

#undef XOVER_OR

// ── Inputs / outputs / matrix ──

float DSPiBridge::inputPreampDB(int input) const {
    if (input < 0 || input >= MAX_INPUTS) return 0.0f;
    return state()->input_preamp_db[input];
}

bool DSPiBridge::outputEnabled(int idx) const {
    if (idx < 0 || idx >= MAX_OUTPUTS) return false;
    return state()->output_enabled[idx];
}

bool DSPiBridge::outputMuted(int idx) const {
    if (idx < 0 || idx >= MAX_OUTPUTS) return false;
    return state()->output_muted[idx];
}

float DSPiBridge::outputGainDB(int idx) const {
    if (idx < 0 || idx >= MAX_OUTPUTS) return 0.0f;
    return state()->output_gain_db[idx];
}

float DSPiBridge::outputDelayMS(int idx) const {
    if (idx < 0 || idx >= MAX_OUTPUTS) return 0.0f;
    return state()->output_delay_ms[idx];
}

bool DSPiBridge::matrixRouting(int input, int output) const {
    if (input < 0 || input >= MAX_INPUTS || output < 0 || output >= MAX_OUTPUTS) return false;
    return state()->matrix_routing[input][output];
}

float DSPiBridge::matrixGain(int input, int output) const {
    if (input < 0 || input >= MAX_INPUTS || output < 0 || output >= MAX_OUTPUTS) return 0.0f;
    return state()->matrix_gain[input][output];
}

bool DSPiBridge::matrixInvert(int input, int output) const {
    if (input < 0 || input >= MAX_INPUTS || output < 0 || output >= MAX_OUTPUTS) return false;
    return state()->matrix_invert[input][output];
}

int DSPiBridge::numPinOutputs() const { return state()->num_pin_outputs; }

QString DSPiBridge::presetName(int slot) const {
    if (slot < 0 || slot >= MAX_PRESETS) return "";
    return QString::fromUtf8(reinterpret_cast<const char *>(state()->preset_names[slot]));
}

bool DSPiBridge::isPresetOccupied(int slot) const {
    if (slot < 0 || slot >= MAX_PRESETS) return false;
    return (state()->preset_occupied >> slot) & 1;
}

// ── Magnitude curves ──

void DSPiBridge::computeCurve(int appCh)
{
    if (channelEqBypassed(appCh)) {
        std::fill_n(m_magnitudeCache[appCh], MAGNITUDE_POINTS, 0.0);
        m_magnitudeDirty[appCh] = false;
        m_magnitudeValid[appCh] = true;
        return;
    }
    // PEQ bands plus, for an output, its crossover bands.
    FilterParams bands[BANDS_PER_CHANNEL + MAX_XOVER_BANDS];
    int n = 0;
    int w = wire(appCh);
    if (w >= 0) {
        auto *s = state();
        for (int b = 0; b < BANDS_PER_CHANNEL; b++) bands[n++] = s->filters[w][b];
        if (outputOf(appCh) >= 0)
            for (int b = 0; b < MAX_XOVER_BANDS; b++) bands[n++] = s->xover[w][b];
    }
    dspi_compute_magnitude_curve(bands, n, m_magnitudeCache[appCh]);
    m_magnitudeDirty[appCh] = false;
    m_magnitudeValid[appCh] = true;
}

bool DSPiBridge::channelEqBypassed(int ch) const {
    int w = wire(ch);
    return w >= 0 && dspi_channel_eq_bypassed(m_core, uint8_t(w));
}

// Bypass can change here, in a preset or from another client: the cached
// curves of the inputs it covers are recomputed when it did
void DSPiBridge::syncBypassCurves() {
    if (m_curvesBypassed == state()->bypass) return;
    m_curvesBypassed = state()->bypass;
    markDirty(0);
    markDirty(1);
}

void DSPiBridge::getPhaseCurve(int ch, bool unwrap, double *out) {
    if (channelEqBypassed(ch)) {
        std::fill_n(out, MAGNITUDE_POINTS, 0.0);
        return;
    }
    FilterParams bands[BANDS_PER_CHANNEL + MAX_XOVER_BANDS];
    int n = 0;
    int w = wire(ch);
    if (w >= 0) {
        auto *s = state();
        for (int b = 0; b < BANDS_PER_CHANNEL; b++) bands[n++] = s->filters[w][b];
        if (outputOf(ch) >= 0)
            for (int b = 0; b < MAX_XOVER_BANDS; b++) bands[n++] = s->xover[w][b];
    }
    dspi_compute_phase_curve(bands, n, unwrap, out);
}

bool DSPiBridge::channelBands(int ch, FilterParams *bands, FilterParams *xover, int *xoverCount) const {
    int w = wire(ch);
    *xoverCount = 0;
    if (w < 0) return false;
    auto *s = state();
    for (int b = 0; b < BANDS_PER_CHANNEL; b++) bands[b] = s->filters[w][b];
    if (outputOf(ch) >= 0) {
        for (int b = 0; b < MAX_XOVER_BANDS; b++) xover[b] = s->xover[w][b];
        *xoverCount = MAX_XOVER_BANDS;
    }
    return true;
}

// The level shift drawn on a channel's curve: an output's gain, an input's preamp
float DSPiBridge::channelGainOffset(int ch) const {
    int out = outputOf(ch);
    if (out >= 0) return state()->output_gain_db[out];
    int in = inputOf(ch);
    return in >= 0 ? state()->input_preamp_db[in] : 0.0f;
}

void DSPiBridge::sendBandLive(int ch, int band, const FilterParams &p) {
    if (band < 0 || band >= BANDS_PER_CHANNEL) return;
    noteLinkDrag(true);
    applyFilter(ch, band, p);
}

void DSPiBridge::commitBands(int ch, const QVector<int> &bands, const QVector<FilterParams> &params) {
    for (int i = 0; i < bands.size() && i < params.size(); i++)
        if (bands[i] >= 0 && bands[i] < BANDS_PER_CHANNEL) applyFilter(ch, bands[i], params[i]);
    noteLinkDrag(false);
    emit stateChanged();
    emit magnitudesChanged();
}

void DSPiBridge::getMagnitudeCurve(int ch, double *out) {
    if (ch < 0 || ch >= kAppChannelCount) return;
    syncBypassCurves();
    if (m_magnitudeDirty[ch] || !m_magnitudeValid[ch]) computeCurve(ch);
    memcpy(out, m_magnitudeCache[ch], sizeof(double) * MAGNITUDE_POINTS);
}

bool DSPiBridge::isMagnitudeDirty(int ch) const {
    if (ch < 0 || ch >= kAppChannelCount) return false;
    return m_magnitudeDirty[ch];
}

void DSPiBridge::clearMagnitudeDirty(int ch) {
    if (ch >= 0 && ch < kAppChannelCount) m_magnitudeDirty[ch] = false;
}

bool DSPiBridge::channelVisible(int ch) const {
    if (ch < 0 || ch >= kAppChannelCount) return false;
    return m_channelVisible[ch];
}

void DSPiBridge::setChannelVisible(int ch, bool visible) {
    if (ch < 0 || ch >= kAppChannelCount) return;
    if (m_channelVisible[ch] != visible) {
        m_channelVisible[ch] = visible;
        emit magnitudesChanged();
    }
}

// ── Setters ──

// sendOnly: a live update during a drag. The device and the core's state
// change, but stateChanged isn't emitted (it re-evaluates the whole UI);
// the release commits with a normal call.
void DSPiBridge::setInputPreamp(int input, float db, bool sendOnly, bool alone) {
    if (input < 0 || input >= state()->num_input_channels) return;
    if (!alone || !dspi_set_channel_gain_alone(m_core, uint8_t(input), db)) dspi_set_input_preamp(m_core, input, db);
    noteLinkDrag(sendOnly);
    if (sendOnly) emit previewChanged();   // the curves shift mid-drag
    else emit stateChanged();
}

void DSPiBridge::setBypass(bool en) {
    dspi_set_bypass(m_core, en);
    emit stateChanged();
}

void DSPiBridge::setMasterVolume(float db, bool sendOnly) {
    dspi_set_master_volume(m_core, db);
    if (!sendOnly) emit stateChanged();
}

void DSPiBridge::setUserVolume(float db, bool sendOnly) {
    dspi_set_user_volume(m_core, db);
    if (!sendOnly) emit stateChanged();
}

// Write one PEQ band. The device gives it to the channels linked with ch,
// and the core to their state.
void DSPiBridge::applyFilter(int ch, int band, const FilterParams &p) {
    int w = wire(ch);
    if (w < 0) return;
    dspi_set_filter(m_core, w, band, p);
    markLinkedDirty(ch);
}

// The curves of ch and of every channel linked with it are out of date
void DSPiBridge::markLinkedDirty(int ch) {
    markDirty(ch);
    const uint16_t partners = dspi_channel_link_partners(m_core, uint8_t(wire(ch)));
    for (int w = 0; w < MAX_CHANNELS; w++)
        if ((partners >> w) & 1u) markDirty(appId(w));
}

// Live values of a drag, then its commit: in between, what the device
// announces for linked channels is held back (macOS noteLinkDrag)
void DSPiBridge::noteLinkDrag(bool active) {
    if (!active && !m_linkDrag) return;
    m_linkDrag = active;
    dspi_note_link_drag(m_core, active);
}

void DSPiBridge::setFilter(int ch, int band, int type, float freq, float gain, float q) {
    int w = wire(ch);
    if (w < 0 || band < 0 || band >= BANDS_PER_CHANNEL) return;
    // Keep the band's bypass state and Linkwitz target Q across edits.
    FilterParams p = state()->filters[w][band];
    if (type != p.filter_type && type == FILTER_LINKWITZ_TRANSFORM) {
        // A new Linkwitz Transform starts with the target equal to the driver,
        // so it does nothing until fp or Qp changes.
        gain = freq;
        p.qp = q;
    }
    p.filter_type = static_cast<uint8_t>(type);
    p.freq = freq;
    p.gain = gain;
    p.q = q;
    applyFilter(ch, band, p);
    emit stateChanged();
    emit magnitudesChanged();
}

void DSPiBridge::retypeBand(int ch, int band, int type) {
    int w = wire(ch);
    if (w < 0 || band < 0 || band >= BANDS_PER_CHANNEL) return;
    const FilterParams &p = state()->filters[w][band];
    if (p.filter_type == type) return;
    applyFilter(ch, band, dspi_retype_band(p, uint8_t(type)));
    emit stateChanged();
    emit magnitudesChanged();
}

void DSPiBridge::setLinkwitzTransform(int ch, int band, float f0, float q0, float fp, float qp) {
    int w = wire(ch);
    if (w < 0 || band < 0 || band >= BANDS_PER_CHANNEL) return;
    FilterParams p = state()->filters[w][band];
    p.filter_type = FILTER_LINKWITZ_TRANSFORM;
    p.freq = f0;
    p.q = q0;
    p.gain = fp;
    p.qp = qp;
    applyFilter(ch, band, p);
    emit stateChanged();
    emit magnitudesChanged();
}

void DSPiBridge::setBandBypass(int ch, int band, bool bypass) {
    int w = wire(ch);
    if (w < 0 || band < 0 || band >= BANDS_PER_CHANNEL) return;
    dspi_set_band_bypass(m_core, w, band, bypass);
    markLinkedDirty(ch);
    emit stateChanged();
    emit magnitudesChanged();
}

void DSPiBridge::setCrossover(int ch, int band, int type, float freq) {
    if (outputOf(ch) < 0 || band < 0 || band >= MAX_XOVER_BANDS) return;
    int w = wire(ch);
    FilterParams p = state()->xover[w][band];
    p.filter_type = static_cast<uint8_t>(type);
    p.freq = freq;
    dspi_set_crossover(m_core, w, band, p);
    markLinkedDirty(ch);
    emit stateChanged();
    emit magnitudesChanged();
}

void DSPiBridge::setCrossoverBypass(int ch, int band, bool bypass) {
    if (outputOf(ch) < 0 || band < 0 || band >= MAX_XOVER_BANDS) return;
    dspi_set_band_bypass(m_core, wire(ch), XOVER_BAND_BASE + band, bypass);
    markLinkedDirty(ch);
    emit stateChanged();
    emit magnitudesChanged();
}

void DSPiBridge::setLoudness(bool en) {
    dspi_set_loudness(m_core, en);
    emit stateChanged();
}

void DSPiBridge::setLoudnessRef(float spl, bool sendOnly) {
    dspi_set_loudness_ref(m_core, spl);
    if (!sendOnly) emit stateChanged();
}

void DSPiBridge::setLoudnessIntensity(float pct, bool sendOnly) {
    dspi_set_loudness_intensity(m_core, pct);
    if (!sendOnly) emit stateChanged();
}

void DSPiBridge::setLoudnessTreble(bool en) {
    dspi_set_loudness_treble(m_core, en);
    emit stateChanged();
}

void DSPiBridge::setLoudnessOutputMask(int mask) {
    dspi_set_loudness_mask(m_core, static_cast<uint16_t>(mask));
    emit stateChanged();
}

void DSPiBridge::setCrossfeed(bool en) {
    dspi_set_crossfeed(m_core, en);
    emit stateChanged();
}

void DSPiBridge::setCrossfeedPreset(int p) {
    dspi_set_crossfeed_preset(m_core, p);
    emit stateChanged();
}

void DSPiBridge::setCrossfeedFreq(float freq, bool sendOnly) {
    dspi_set_crossfeed_freq(m_core, freq);
    if (!sendOnly) emit stateChanged();
}

void DSPiBridge::setCrossfeedFeed(float feed, bool sendOnly) {
    dspi_set_crossfeed_feed(m_core, feed);
    if (!sendOnly) emit stateChanged();
}

void DSPiBridge::setCrossfeedITD(bool en) {
    dspi_set_crossfeed_itd(m_core, en);
    emit stateChanged();
}

void DSPiBridge::setCrossfeedOutputPairMask(int mask) {
    dspi_set_crossfeed_outputs(m_core, static_cast<uint8_t>(mask));
    emit stateChanged();
}

void DSPiBridge::setMatrixRoute(int input, int output, bool enabled, float gain, bool invert) {
    if (input < 0 || input >= state()->num_input_channels) return;
    dspi_set_matrix_route(m_core, input, output, enabled, gain, invert);
    emit stateChanged();
}

bool DSPiBridge::setOutputEnable(int output, bool enabled) {
    int8_t result = dspi_set_output_enable(m_core, output, enabled);
    emit stateChanged();
    emit magnitudesChanged();
    return result == (enabled ? 1 : 0);
}

void DSPiBridge::writeOutputGain(int output, float db, bool alone) {
    if (!alone || !dspi_set_channel_gain_alone(m_core, uint8_t(wire(output + 2)), db)) dspi_set_output_gain(m_core, output, db);
}

void DSPiBridge::setOutputGain(int output, float db, bool alone) {
    writeOutputGain(output, db, alone);
    noteLinkDrag(false);
    emit stateChanged();
    emit magnitudesChanged();
}

void DSPiBridge::sendOutputGainToDevice(int output, float db, bool alone) {
    noteLinkDrag(true);
    writeOutputGain(output, db, alone);
    emit previewChanged();
}

void DSPiBridge::setOutputMute(int output, bool muted) {
    dspi_set_output_mute(m_core, output, muted);
    emit stateChanged();
}

void DSPiBridge::writeOutputDelay(int output, float ms, bool alone) {
    if (!alone || !dspi_set_output_delay_alone(m_core, uint8_t(output), ms)) dspi_set_output_delay(m_core, output, ms);
}

void DSPiBridge::setOutputDelay(int output, float ms, bool alone) {
    writeOutputDelay(output, ms, alone);
    noteLinkDrag(false);
    emit stateChanged();
}

void DSPiBridge::sendOutputDelayToDevice(int output, float ms, bool alone) {
    noteLinkDrag(true);
    writeOutputDelay(output, ms, alone);
}

int DSPiBridge::setOutputPin(int output, int pin) {
    emit aboutToEdit(HISTORY_WIRING);
    return hardwareEdited(dspi_set_output_pin(m_core, output, pin));
}

void DSPiBridge::setChannelName(int ch, const QString &name) {
    int w = wire(ch);
    if (w < 0) return;
    QByteArray utf8 = name.toUtf8();
    dspi_set_channel_name(m_core, w, utf8.constData());
    emit stateChanged();
}

QString DSPiBridge::operation() const { return m_operations->current(); }
double DSPiBridge::operationProgress() const { return m_operations->progress(); }
bool DSPiBridge::readsWait() const { return slowLink() || m_operations->running(); }
bool DSPiBridge::stateHeld() const { return deviceFlowRunning() || m_operations->running(); }

void DSPiBridge::answer(const QJSValue &callback, const QJSValueList &args) {
    if (!callback.isCallable()) return;
    QJSValue cb = callback;
    const QJSValue r = cb.call(args);
    if (r.isError()) qWarning() << "DSPi: callback failed:" << r.toString();
}

QJSValue DSPiBridge::scriptValue(const QVariantMap &map) {
    return m_engine ? m_engine->toScriptValue(map) : QJSValue();
}

void DSPiBridge::operationEnded() {
    savingUpdated();
    // What the device announced meanwhile
    if (m_notifyDeferred) processNotifications();
}

void DSPiBridge::reloaded(const QJsonObject &result) {
    if (result.value("ok").toBool()) refreshAll();
}

// The sound may be another one after any of these: a deleted active slot
// applies the defaults, a copy loads its source again
void DSPiBridge::runPresetOperation(const QJsonObject &op, const QJSValue &done) {
    m_operations->run(op, [this, done](const QJsonObject &r) {
        refreshAll();
        answer(done, { r.value("status").toInt(0xFF) });
    });
}

void DSPiBridge::savePreset(int slot, const QJSValue &done) {
    m_operations->run({ { "op", "savePreset" }, { "slot", slot } }, [this, done](const QJsonObject &r) {
        emit stateChanged();
        answer(done, { r.value("status").toInt(0xFF) });
    });
}

void DSPiBridge::loadPreset(int slot, const QJSValue &done) {
    runPresetOperation({ { "op", "loadPreset" }, { "slot", slot } }, done);
}

void DSPiBridge::deletePreset(int slot, const QJSValue &done) {
    runPresetOperation({ { "op", "deletePreset" }, { "slot", slot } }, done);
}

void DSPiBridge::copyPreset(int fromSlot, int toSlot, const QJSValue &done) {
    runPresetOperation({ { "op", "copyPreset" }, { "slot", fromSlot }, { "to", toSlot } }, done);
}

void DSPiBridge::setPresetName(int slot, const QString &name) {
    QByteArray utf8 = name.toUtf8();
    dspi_set_preset_name(m_core, slot, utf8.constData());
    emit stateChanged();
}

void DSPiBridge::setPresetStartup(int mode, int slot) {
    emit aboutToEdit(HISTORY_DEVICE);
    dspi_set_preset_startup(m_core, mode, slot);
    emit stateChanged();
}

void DSPiBridge::loadParams(const QJSValue &done) {
    runPresetOperation({ { "op", "loadParams" } }, done);
}

// The sound's defaults, not saved: the stored preset stays the baseline
void DSPiBridge::resetSound(const QJSValue &done) {
    runPresetOperation({ { "op", "resetSound" } }, done);
}

bool DSPiBridge::enterBootloader() {
    return dspi_enter_bootloader(m_core);
}

// ── Unsaved changes ──

void DSPiBridge::updatePresetDirty() {
    const bool dirty = usable() && dspi_preset_dirty(m_core);
    if (dirty == m_presetDirty) return;
    m_presetDirty = dirty;
    emit presetDirtyChanged();
}

QStringList DSPiBridge::presetChanges() const {
    const QByteArray buf = coreText([this](char *b, uint32_t n) { return dspi_preset_changes(m_core, b, n); });
    QStringList out;
    for (const QJsonValue &v : QJsonDocument::fromJson(buf).array()) out << v.toString();
    return out;
}

// ── Device management ──

void DSPiBridge::scanDevices() {
    if (s_usbDisabled) return;
    updateAvailable();
    pickUsbBoard();
}

void DSPiBridge::updateAvailable() {
    if (s_usbDisabled) return;
    DeviceInfo devices[8];
    uint32_t count = dspi_scan_devices(m_core, devices, 8);

    QStringList serials;
    for (uint32_t i = 0; i < count; i++) {
        serials.append(QString::fromUtf8(reinterpret_cast<const char *>(devices[i].serial),
                                         devices[i].serial_len));
    }
    if (serials != m_availableSerials) {
        m_availableSerials = serials;
        emit devicesChanged();
    }

    updateInaccessible();
}

// Nothing in use: a USB board, unless another device is on its way or one is
// expected back
void DSPiBridge::pickUsbBoard() {
    if (m_isRemote || m_loading || m_availableSerials.isEmpty() || deviceOpen()) return;
    const QVariantMap st = wifiStatus();
    const QString awaited = st.value("awaited").toString();
    if (!awaited.isEmpty()) {
        if (m_availableSerials.contains(awaited)) selectDevice(awaited);
        return;
    }
    // A lost wireless link is given up by the core first. At launch the
    // wireless side is not up yet, and says nothing
    if (!st.value("connecting").isNull() || (!st.isEmpty() && st.value("link").toString() != QLatin1String("usb"))) return;
    const QString serial = m_availableSerials.first();
    openBoard(serial, serial == m_unopened);
}

void DSPiBridge::updateInaccessible() {
    const int n = int(dspi_inaccessible_devices(m_core));
    if (n == m_inaccessible) return;
    m_inaccessible = n;
    emit inaccessibleDevicesChanged();
}

void DSPiBridge::installUdevRule() {
    // The rule the packages install, written to a file root can read
    QFile rule(":/70-dspi.rules");
    auto *tmp = new QTemporaryFile(QDir::tempPath() + "/dspi-udev-XXXXXX.rules", this);
    if (!rule.open(QIODevice::ReadOnly) || !tmp->open()) {
        delete tmp;
        emit udevRuleInstalled(false, "The rule could not be prepared.");
        return;
    }
    tmp->write(rule.readAll());
    tmp->flush();
    tmp->setPermissions(QFileDevice::ReadOwner | QFileDevice::WriteOwner | QFileDevice::ReadGroup | QFileDevice::ReadOther);

    auto *proc = new QProcess(this);
    connect(proc, &QProcess::errorOccurred, this, [this, proc, tmp](QProcess::ProcessError e) {
        if (e != QProcess::FailedToStart) return;
        emit udevRuleInstalled(false, "pkexec, which asks for the administrator password, isn't available.");
        proc->deleteLater();
        tmp->deleteLater();
    });
    connect(proc, QOverload<int, QProcess::ExitStatus>::of(&QProcess::finished), this,
            [this, proc, tmp](int code, QProcess::ExitStatus status) {
        const bool ok = status == QProcess::NormalExit && code == 0;
        QString message;
        if (!ok) {
            if (code == 126) message = "The password prompt was dismissed.";   // pkexec: not authorised
            else if (code == 127) message = "Authorisation failed.";
            else message = QString::fromLocal8Bit(proc->readAllStandardError()).trimmed();
            if (message.isEmpty()) message = "The rule could not be installed.";
        }
        emit udevRuleInstalled(ok, message);
        proc->deleteLater();
        tmp->deleteLater();
    });
    const QString script = QStringLiteral(
        "install -D -m 644 \"$1\" /etc/udev/rules.d/70-dspi.rules"
        " && udevadm control --reload-rules"
        " && udevadm trigger --subsystem-match=usb --attr-match=idProduct=feaa");
    proc->start("pkexec", { "/bin/sh", "-c", script, "sh", tmp->fileName() });
}

void DSPiBridge::selectDevice(const QString &serial) { openBoard(serial, false); }

// Opening a board and reading it take a tenth of a second, and seconds while
// it boots: on a worker, as macOS does. The last board's values go at once.
// `quiet`: another try of the poll's, whose failure is already shown.
void DSPiBridge::openBoard(const QString &serial, bool quiet)
{
    if (s_usbDisabled) return;
    const QByteArray op = QJsonDocument(QJsonObject { { "op", "connect" }, { "serial", serial } }).toJson(QJsonDocument::Compact);
    FfiJob *job = dspi_job_start(m_core, op.constData());
    if (!job) return;
    // A USB board: whatever the hub or wireless route was, it is gone
    const bool moved = m_isRemote || onWireless();
    m_awaited.clear();
    m_isRemote = m_onWifi = m_onBluetooth = false;
    m_hubLink.clear();
    m_remoteHubName.clear();
    m_routeLabel = QStringLiteral("via USB (Direct)");
    m_linkKey = QStringLiteral("local:") + serial;
    const QString error = quiet ? m_connectionError : QString();
    beginLoad(serial, true);
    m_quietRetry = quiet;
    m_connectionError = error;
    if (!quiet) showNothingYet();
    if (moved) emit linkSelectionChanged();
    emit usbChanged();
    runLoad(job, true, false);
}

void DSPiBridge::adoptLinkSelection(const QVariantMap &sel, const QString &routeLabel, bool reattached)
{
    const bool remote = sel.value("remote").toBool();
    const QString serial = sel.value("serial").toString();
    const QString key = serial.isEmpty() ? QString()
                      : (remote ? sel.value("hub_id").toString() : QStringLiteral("local")) + ':' + serial;
    // A wireless route has no session of its own: it is connected once the
    // core's slot holds it
    const bool airRoute = !remote && !sel.value("link").toString().isEmpty();
    const QString hubLink = remote ? sel.value("link").toString() : QString();
    const bool stateReset = dspi_state_epoch(m_core) != m_stateEpoch;
    // The list says "connected" of a hub's board only. A USB board kept open
    // while the UI was on its Wi-Fi is back in the slot at once, its state empty
    const bool connected = remote ? sel.value("connected").toBool() : (airRoute || stateReset) && dspi_is_connected(m_core);
    // A USB board picked in the list is opened here
    const QString wanted = QString::fromUtf8(coreText([this](char *b, uint32_t n) { return dspi_wanted_device(m_core, b, n); }, 128));
    if (!wanted.isEmpty()) { selectDevice(wanted); return; }
    // The list may not know yet of the board being opened
    if (key.isEmpty() && m_loading && !m_isRemote && !onWireless()) return;
    const bool changed = remote != m_isRemote || m_remoteHubName != sel.value("hub_name").toString()
                         || m_routeLabel != routeLabel || m_hubLink != hubLink;
    m_isRemote = remote;
    m_hubLink = hubLink;
    m_remoteHubName = remote ? sel.value("hub_name").toString() : QString();
    m_routeLabel = routeLabel;
    if (changed) emit linkSelectionChanged();

    if (key.isEmpty()) {
        // Nothing in the slot (a cancelled pairing with no board to go back to)
        if (!m_linkKey.isEmpty()) {
            m_linkKey.clear();
            m_selectedSerial.clear();
            m_loadOk = false;
            m_loadGeneration++;
            m_operations->drop();
            loadPinMap();
            markAllDirty();
            emit stateChanged();
            emit statusChanged();
            emit devicesChanged();
        }
        return;
    }
    // Already loaded: only a board that came back online after a failed
    // read is read again (a USB pick here was loaded by selectDevice). A
    // remote board the core attached again (the same route picked again)
    // starts from an empty state, so it is read again too.
    // The core emptied its state (another board or route was picked, not a
    // move between links, which keeps it): read it again
    if (key == m_linkKey && (!stateReset || !connected) && (m_loadOk || m_loading || !connected) && !(reattached && remote)) {
        emit statusChanged();
        return;
    }
    m_awaited.clear();
    m_linkKey = key;
    m_connectionError.clear();
    loadSelectedDevice(serial, !remote || connected, remote || airRoute);
    if (remote && !connected) {
        // Connecting (or the hub is away): the state arrives with the
        // session, through the next DEVICES event
        m_connectionError.clear();
    }
}

void DSPiBridge::loadSelectedDevice(const QString &serial, bool read, bool overNetwork) {
    beginLoad(serial, read);
    if (!read) { finishLoad(serial, false, false); return; }
    showNothingYet();
    runLoad(dspi_job_start(m_core, "{\"op\":\"fetch\"}"), false, overNetwork || slowLink());
}

// `worker`: `runLoad` follows
void DSPiBridge::beginLoad(const QString &serial, bool worker)
{
    m_connectionError.clear();
    m_unopened.clear();
    m_loadGeneration++;
    m_statusInFlight = false;
    m_operations->drop();
    endLoading();

    m_selectedSerial = serial;
    memset(&m_status, 0, sizeof(m_status));
    memset(m_limiterGR, 0, sizeof(m_limiterGR));
    memset(m_lastClipMs, 0, sizeof(m_lastClipMs));
    m_heldTimer->stop();
    m_outputBlockTimer->stop();
    m_linkDrag = false;
    m_loadOk = false;
    m_loading = worker;
    m_quietRetry = false;
    m_stateEpoch = dspi_state_epoch(m_core);
}

// Between two boards: nothing of the last one stays on screen
void DSPiBridge::showNothingYet()
{
    loadPinMap();
    markAllDirty();
    emit savingChanged();
    emit stateChanged();
    emit statusChanged();
    emit magnitudesChanged();
    emit devicesChanged();
}

// The periodic reads and the notifications wait meanwhile rather than queue
// on the device (macOS 0adb7f1). A newer load drops this one's result.
// `opening`: a `connect` job, else a `fetch`.
void DSPiBridge::runLoad(FfiJob *job, bool opening, bool overNetwork)
{
    m_loadJob = job;
    const quint64 generation = m_loadGeneration;
    QThreadPool::globalInstance()->start([this, job, opening, generation, overNetwork]() {
        // Over a hub or Wi-Fi each read waits a second at most, as on the UI thread
        dspi_set_thread_reads_capped(overNetwork);
        dspi_job_run(job);
        dspi_set_thread_reads_capped(false);
        QMetaObject::invokeMethod(this, [this, job, opening, generation]() { loaded(job, opening, generation); }, Qt::QueuedConnection);
    });
}

void DSPiBridge::loaded(FfiJob *job, bool opening, quint64 generation)
{
    const bool latest = generation == m_loadGeneration;
    if (m_loadJob == job) m_loadJob = nullptr;
    if (!latest) {
        // A USB board that opened while a remote one was picked is shared now
        if (opening) dspi_job_finish(m_core, job);
        // Freeing it may close a connection, which waits for its reader
        QThreadPool::globalInstance()->start([job]() { dspi_job_free(job); });
        if (opening) emit usbChanged();
        return;
    }
    const QJsonObject r = DeviceOperations::finish(m_core, job);
    const QString serial = m_selectedSerial;
    const bool quiet = m_quietRetry;
    m_loading = m_quietRetry = false;
    if (opening && r.contains("gone")) {
        // A remote board took over; the list says which in a moment
        emit statusChanged();
    } else if (opening && !r.value("open").toBool(true)) {
        // Not opened, or gone again
        m_stateEpoch = dspi_state_epoch(m_core);
        m_unopened = serial;
        const QString error = r.value("left").toBool() ? QStringLiteral("The DSPi was disconnected.")
            : QString("Could not open DSPi %1. Check that its udev rule is installed and that no other "
                      "program is using it. Right-click the device name to retry.").arg(serial.right(8));
        if (!quiet || error != m_connectionError) {
            m_connectionError = error;
            emit statusChanged();
        }
    } else {
        finishLoad(serial, r.value("ok").toBool() && !r.contains("gone") && !r.contains("relinked"), true);
    }
    if (!m_isRemote && !onWireless()) emit usbChanged();
    // What arrived meanwhile is handled now
    if (m_notifyDeferred) scheduleNotifications();
    m_operations->resume();
}

void DSPiBridge::finishLoad(const QString &serial, bool ok, bool attempted) {
    m_loadOk = ok;
    m_stateEpoch = dspi_state_epoch(m_core);
    if (!m_loadOk) {
        if (attempted) qWarning() << "DSPi: could not read device state for" << serial;
        if (!m_isRemote)
            m_connectionError = "Connected, but the device's settings could not be read. Right-click the device name to retry.";
    }
    else if (state()->compat != COMPAT_OK)
        qWarning() << "DSPi:" << compatMessage();
    else {
        dspi_capture_baseline(m_core);
        adoptStoredLinks();
    }
    rememberDeviceName();
    emit savingChanged();
    updateSavePoll();
    // Generation, GPIO set and owners; the per-function sweep waits for a pin
    // view to open. Boot validates the stored pins and may have replaced some.
    m_pinRetrySoon = m_pinRetryLater = 0;
    if (usable()) {
        loadPinMap();                 // the last board's goes at once
        m_pinReport = true;
        refreshPinMap(true);
    }
    if (usable()) dspi_rta_start(m_core);     // probes for the spectrum analyser
    markAllDirty();

    // Show the live inputs and every enabled output on the graph
    m_layoutDecoding = false;
    noteEnabledOutputs(false);
    applyDefaultVisibility();

    emit stateChanged();
    emit statusChanged();
    emit magnitudesChanged();
    emit devicesChanged();
}

void DSPiBridge::disconnectDevice() {
    dspi_disconnect(m_core);
    m_selectedSerial.clear();
    m_linkKey.clear();
    m_loadOk = false;
    m_loadGeneration++;
    m_operations->drop();
    endLoading();
    if (m_isRemote) { m_isRemote = false; m_remoteHubName.clear(); emit linkSelectionChanged(); }
    emit usbChanged();
    loadPinMap();
    markAllDirty();
    emit stateChanged();
    emit statusChanged();
}

void DSPiBridge::rescan() {
    if (s_usbDisabled) return;
    const QString previous = m_selectedSerial;
    if (deviceOpen() || m_loading) disconnectDevice();
    DeviceInfo devices[8];
    const uint32_t count = dspi_scan_devices(m_core, devices, 8);
    QStringList serials;
    for (uint32_t i = 0; i < count; i++)
        serials.append(QString::fromUtf8(reinterpret_cast<const char *>(devices[i].serial), devices[i].serial_len));
    m_availableSerials = serials;
    emit devicesChanged();
    updateInaccessible();
    if (serials.contains(previous)) selectDevice(previous);
    else if (!serials.isEmpty()) selectDevice(serials.first());
}

void DSPiBridge::reconnect() {
    if (!m_selectedSerial.isEmpty()) {
        QString serial = m_selectedSerial;
        disconnectDevice();
        selectDevice(serial);
    }
}

// ── Channel links ──

// The input strips to show, by the source in use (macOS
// effectiveInputChannels). The device's own count falls back to stereo
// whenever the USB stream is closed, so it is only the last resort.
int DSPiBridge::liveInputCount() const {
    int n = 2;                                             // Bluetooth, AirPlay, VBAN
    switch (state()->input_source) {
    case 0: n = m_hostInputs > 0 ? m_hostInputs : m_status.active_input_channels; break;
    case 1: case 4: case 5: case 6: n = decodeActive() ? 6 : 2; break;
    case 2: n = state()->i2s_input_channels; break;
    case 3: n = 8; break;
    }
    return qMin<int>(state()->num_input_channels, qMax(2, n));
}

void DSPiBridge::readHostInputs() {
    const QString serial = m_isRemote || onWireless() ? QString() : m_selectedSerial;
    if (serial != m_hostSerial) {
        m_hostSerial = serial;
        m_hostStream.clear();
        m_hostInputs = serial.isEmpty() ? 0 : QSettings().value("hostInputs/" + serial).toInt();
    }
    if (serial.isEmpty() || state()->num_input_channels <= 2) return;
    QFile f(m_hostStream);
    if (m_hostStream.isEmpty() || !f.open(QIODevice::ReadOnly)) {
        m_hostStream = HostAudioFormat::streamFile(serial);
        f.setFileName(m_hostStream);
        if (m_hostStream.isEmpty() || !f.open(QIODevice::ReadOnly)) return;
    }
    const int n = HostAudioFormat::playing(QString::fromUtf8(f.readAll()));
    if (n == 0 || n == m_hostInputs) return;
    m_hostInputs = n;
    QSettings().setValue("hostInputs/" + serial, n);
}

// Consoles before firmware 1.1.7-beta4 kept the pair links on the computer.
// The device keeps them now: it takes them over once.
void DSPiBridge::adoptStoredLinks() {
    QSettings settings;
    const QString key = "inputLinks/" + m_selectedSerial;
    if (m_selectedSerial.isEmpty() || !settings.contains(key)) return;
    if (dspi_adopt_input_pair_links(m_core, uint8_t(settings.value(key).toUInt()))) settings.remove(key);
}

// ── Saving ──

QVariantMap DSPiBridge::saving() const {
    SavingState s = {};
    if (usable()) dspi_saving_get(m_core, &s);
    auto text = [this](uint32_t (*read)(const FfiCore *, char *, uint32_t)) {
        return QString::fromUtf8(coreText([this, read](char *b, uint32_t n) { return read(m_core, b, n); }, 512));
    };
    return { { "supported", s.supported }, { "status", int(s.status) }, { "seconds", int(s.seconds) },
             { "lastResult", int(s.last_result) }, { "policyMode", int(s.policy_mode) },
             { "policySeconds", int(s.policy_seconds) }, { "undoKind", int(s.undo_kind) },
             { "undoSlot", int(s.undo_slot) }, { "ledMode", int(s.led_mode) },
             { "changesPredate", s.changes_predate }, { "temporaryByAutomation", s.temporary_by_automation },
             { "automaticText", s.supported ? text(dspi_saving_automatic_text) : QString() },
             { "temporaryText", s.supported ? text(dspi_saving_temporary_text) : QString() },
             { "temporary", bool(s.flags & SAVE_TEMPORARY) }, { "temporaryLimiters", int(s.temporary_limiters) },
             { "temporaryOther", int(s.temporary_other) },
             { "presetWiring", bool(s.flags & SAVE_PRESET_WIRING) } };
}

void DSPiBridge::savingUpdated() {
    emit savingChanged();
    updatePresetDirty();
    updateSavePoll();
}

void DSPiBridge::setWatchSaving(bool on) {
    if (on == m_watchSaving) return;
    m_watchSaving = on;
    emit watchSavingChanged();
    updateSavePoll();
}

// The seconds to a save are only read while something shows them, and only
// while there are any
void DSPiBridge::updateSavePoll() {
    const bool on = m_watchSaving && usable() && dspi_saving_counts_down(m_core);
    if (on == m_saveTimer->isActive()) return;
    if (on) m_saveTimer->start(); else m_saveTimer->stop();
}

// ── Output block ──

// A new slot count or switch is accepted first and made a moment later: ask
// until the device runs it (macOS: 50 ms, 3 s at most)
void DSPiBridge::awaitOutputBlock() {
    m_outputBlockPolls = 0;
    m_outputBlockTimer->start();
}

void DSPiBridge::setDeviceFlowRunning(bool on)
{
    if (on == m_deviceFlowRunning) return;
    m_deviceFlowRunning = on;
    // What the device announced meanwhile is handled now, as stale (the run's
    // own preset loads), before anything announced after the run joins it
    if (!on && m_notifyDeferred) {
        m_staleNotifications = true;
        processNotifications();
    }
    if (!on) m_operations->resume();
}

// A load ends early (superseded, or the device left): notifications
// held back meanwhile are handled, or none would come until the next batch
void DSPiBridge::endLoading()
{
    if (!m_loading) return;
    m_loading = false;
    if (m_notifyDeferred) scheduleNotifications();
    m_operations->resume();
}

void DSPiBridge::refreshAll() {
    markAllDirty();
    emit stateChanged();
    emit magnitudesChanged();
}

// ── Whole-list band operations ──

void DSPiBridge::clearPeq(int ch) {
    FilterParams off = {};
    off.filter_type = FILTER_FLAT;
    off.freq = 1000.0f;
    off.q = 0.707f;
    off.qp = 0.707f;
    for (int band = 0; band < BANDS_PER_CHANNEL; band++) applyFilter(ch, band, off);
    emit stateChanged();
    emit magnitudesChanged();
}

void DSPiBridge::clearAllBands(int ch, bool crossover) {
    if (!crossover) { clearPeq(ch); return; }
    if (outputOf(ch) < 0) return;
    FilterParams off = {};
    off.filter_type = FILTER_FLAT;
    off.freq = 1000.0f;
    off.q = 0.707f;
    off.qp = 0.707f;
    for (int band = 0; band < MAX_XOVER_BANDS; band++) dspi_set_crossover(m_core, wire(ch), band, off);
    markLinkedDirty(ch);
    emit stateChanged();
    emit magnitudesChanged();
}

bool DSPiBridge::canSetAllBypass(int ch, bool bypass, bool crossover) const {
    int w = wire(ch);
    if (w < 0 || (crossover && outputOf(ch) < 0)) return false;
    int n = crossover ? MAX_XOVER_BANDS : BANDS_PER_CHANNEL;
    for (int band = 0; band < n; band++) {
        const FilterParams &f = crossover ? state()->xover[w][band] : state()->filters[w][band];
        if (f.filter_type != FILTER_FLAT && f.bypass != bypass) return true;
    }
    return false;
}

void DSPiBridge::setAllBandsBypass(int ch, bool bypass, bool crossover) {
    int w = wire(ch);
    if (w < 0 || (crossover && outputOf(ch) < 0)) return;
    int n = crossover ? MAX_XOVER_BANDS : BANDS_PER_CHANNEL;
    for (int band = 0; band < n; band++) {
        const FilterParams &f = crossover ? state()->xover[w][band] : state()->filters[w][band];
        if (f.filter_type == FILTER_FLAT || f.bypass == bypass) continue;
        if (crossover) {
            dspi_set_band_bypass(m_core, w, XOVER_BAND_BASE + band, bypass);
        } else {
            dspi_set_band_bypass(m_core, w, band, bypass);
        }
    }
    markLinkedDirty(ch);
    emit stateChanged();
    emit magnitudesChanged();
}

// ── Output limiter ──

static bool validOut(const DspState *s, int out) { return out >= 0 && out < s->num_output_channels; }

bool DSPiBridge::limiterEnabled(int out) const { return validOut(state(), out) && state()->limiter_enabled[out]; }
float DSPiBridge::limiterThreshold(int out) const { return validOut(state(), out) ? state()->limiter_threshold_db[out] : -1.0f; }
float DSPiBridge::limiterRelease(int out) const { return validOut(state(), out) ? state()->limiter_release_ms[out] : 100.0f; }
int DSPiBridge::limiterLinkGroup(int out) const { return validOut(state(), out) ? state()->limiter_link_group[out] : 0; }
float DSPiBridge::limiterReduction(int out) const { return validOut(state(), out) ? m_limiterGR[out] : 0.0f; }

void DSPiBridge::setLimiterEnabled(int out, bool en) {
    if (!validOut(state(), out)) return;
    dspi_set_limiter_param(m_core, out, LIMITER_PARAM_ENABLED, en ? 1.0f : 0.0f);
    emit stateChanged();
}

void DSPiBridge::setLimiterThreshold(int out, float db, bool sendOnly) {
    if (!validOut(state(), out)) return;
    dspi_set_limiter_param(m_core, out, LIMITER_PARAM_THRESHOLD_DB, db);
    if (!sendOnly) emit stateChanged();
}

void DSPiBridge::setLimiterRelease(int out, float ms, bool sendOnly) {
    if (!validOut(state(), out)) return;
    dspi_set_limiter_param(m_core, out, LIMITER_PARAM_RELEASE_MS, ms);
    if (!sendOnly) emit stateChanged();
}

void DSPiBridge::setLimiterLinkGroup(int out, int group) {
    if (!validOut(state(), out)) return;
    dspi_set_limiter_param(m_core, out, LIMITER_PARAM_LINK_GROUP, group);
    emit stateChanged();
}

void DSPiBridge::copyLimiterToAll(int out) {
    if (!validOut(state(), out)) return;
    auto *s = state();
    float en = s->limiter_enabled[out] ? 1.0f : 0.0f;
    float th = s->limiter_threshold_db[out], rel = s->limiter_release_ms[out];
    dspi_set_limiter_param(m_core, LIMITER_ALL_OUTPUTS, LIMITER_PARAM_THRESHOLD_DB, th);
    dspi_set_limiter_param(m_core, LIMITER_ALL_OUTPUTS, LIMITER_PARAM_RELEASE_MS, rel);
    dspi_set_limiter_param(m_core, LIMITER_ALL_OUTPUTS, LIMITER_PARAM_ENABLED, en);
    emit stateChanged();
}

void DSPiBridge::linkAllLimiterPairs() {
    // Outputs 1+2 in group 1, 3+4 in group 2, ...
    int n = state()->num_output_channels;
    for (int o = 0; o < n; o++) {
        int group = qMin(4, o / 2 + 1);
        dspi_set_limiter_param(m_core, o, LIMITER_PARAM_LINK_GROUP, group);
    }
    emit stateChanged();
}

void DSPiBridge::unlinkAllLimiters() {
    dspi_set_limiter_param(m_core, LIMITER_ALL_OUTPUTS, LIMITER_PARAM_LINK_GROUP, 0);
    emit stateChanged();
}

void DSPiBridge::disableAllLimiters() {
    dspi_set_limiter_param(m_core, LIMITER_ALL_OUTPUTS, LIMITER_PARAM_ENABLED, 0);
    emit stateChanged();
}

// ── Channel clipboard ──

void DSPiBridge::copyChannel(int ch) {
    int w = wire(ch);
    if (w < 0) return;
    auto *s = state();
    m_clip.valid = true;
    m_clip.output = outputOf(ch) >= 0;
    memcpy(m_clip.filters, s->filters[w], sizeof(m_clip.filters));
    memcpy(m_clip.xover, s->xover[w], sizeof(m_clip.xover));
    if (m_clip.output) {
        int out = outputOf(ch);
        m_clip.gain = s->output_gain_db[out];
        m_clip.delay = s->output_delay_ms[out];
        m_clip.mute = s->output_muted[out];
    }
}

bool DSPiBridge::canPaste() const { return m_clip.valid; }

void DSPiBridge::pasteChannel(int ch) {
    if (!m_clip.valid || wire(ch) < 0) return;
    // Always all 10 PEQ bands (a linked input updates its partner too).
    for (int band = 0; band < BANDS_PER_CHANNEL; band++) applyFilter(ch, band, m_clip.filters[band]);
    int out = outputOf(ch);
    if (m_clip.output && out >= 0) {
        for (int band = 0; band < MAX_XOVER_BANDS; band++)
            dspi_set_crossover(m_core, wire(ch), band, m_clip.xover[band]);
        dspi_set_output_gain(m_core, out, m_clip.gain);
        dspi_set_output_delay(m_core, out, m_clip.delay);
        dspi_set_output_mute(m_core, out, m_clip.mute);
    }
    markLinkedDirty(ch);
    emit stateChanged();
    emit magnitudesChanged();
}

// ── Input source / feature toggles ──

int DSPiBridge::inputSource() const { return state()->input_source; }

QVariantList DSPiBridge::inputSources() const {
    // Firmware InputSource: 0 USB, 1 S/PDIF 1, 2 I2S, 3 ADAT, 4-6 S/PDIF 2-4.
    // As macOS inputSourceOptions: every source the board has, in menu order,
    // that the device would accept now (its input block is on, S/PDIF within
    // the count, ADAT with a pin); the live source stays listed. Firmware
    // with INPUT.SOURCES says itself which exist and which it accepts.
    auto *s = state();
    auto exists = [s](int id, bool fallback) {
        return s->input_sources_supported ? ((s->input_sources_valid >> id) & 1) != 0 : fallback;
    };
    // Named with the user's source names where set (macOS inputSourceTitle)
    QVariantList list;
    auto add = [&](int id) {
        if (id != s->input_source && !dspi_input_source_selectable(m_core, id)) return;
        QVariantMap m; m["id"] = id; m["name"] = inputSourceTitle(id); m["builtIn"] = builtInSourceTitle(id); list.append(m);
    };
    add(0);
    add(1);
    for (int k = 1; k < 4; k++) add(3 + k);
    add(2);
    if (exists(3, s->platform_id == 1)) add(3);
    if (exists(7, s->bluetooth_supported)) add(7);
    if (exists(8, false)) add(8);
    if (exists(9, false)) add(9);
    return list;
}

bool DSPiBridge::levellerEnabled() const { return state()->leveller_enabled; }
bool DSPiBridge::psybassEnabled() const { return state()->psybass_enabled; }

void DSPiBridge::setInputSource(int source) {
    // The radio's inputs are a checked write (macOS): refused while the input
    // is off, which the core then reads again
    if (!dspi_set_input_source(m_core, source) && source >= 7 && usable() && !dspi_input_source_selectable(m_core, source))
        showNotice(QStringLiteral("%1 input is off. Turn it on in Settings > Inputs.").arg(builtInSourceTitle(source)), QString(), 8, 2);
    emit stateChanged();
}

void DSPiBridge::setLevellerEnabled(bool en) {
    dspi_set_leveller_enabled(m_core, en);
    emit stateChanged();
}

void DSPiBridge::setPsybassEnabled(bool en) {
    dspi_set_psybass_enabled(m_core, en);
    emit stateChanged();
}

// ── Matrix helpers ──

void DSPiBridge::directRouting() {
    // As macOS applyDirectRouting: input i to output i at 0 dB for the inputs
    // carrying audio, every other crosspoint of those inputs cleared to 0 dB
    // non-inverted, and only the crosspoints that change are written
    auto *s = state();
    int nIn = liveInputCount(), nOut = s->num_output_channels;
    int n = qMin(nIn, nOut);
    for (int i = 0; i < nIn; i++)
        for (int o = 0; o < nOut; o++) {
            bool on = (i == o && i < n);
            if (s->matrix_routing[i][o] != on || s->matrix_gain[i][o] != 0.0f || s->matrix_invert[i][o])
                dspi_set_matrix_route(m_core, i, o, on, 0.0f, false);
        }
    for (int o = 0; o < n; o++)
        if (!s->output_enabled[o]) dspi_set_output_enable(m_core, o, true);
    emit stateChanged();
    emit magnitudesChanged();
}

void DSPiBridge::clearRouting() {
    auto *s = state();
    for (int i = 0; i < s->num_input_channels; i++)
        for (int o = 0; o < s->num_output_channels; o++)
            if (s->matrix_routing[i][o])
                dspi_set_matrix_route(m_core, i, o, false, s->matrix_gain[i][o], s->matrix_invert[i][o]);
    emit stateChanged();
}

// ── Volume leveller / psychoacoustic bass ──

#define LIVE(call) do { call; if (!sendOnly) emit stateChanged(); } while (0)

void DSPiBridge::setLevellerAmount(float pct, bool sendOnly) { LIVE(dspi_set_leveller_amount(m_core, pct)); }
void DSPiBridge::setLevellerMaxGain(float db, bool sendOnly) { LIVE(dspi_set_leveller_max_gain(m_core, db)); }
void DSPiBridge::setLevellerGate(float db, bool sendOnly) { LIVE(dspi_set_leveller_gate(m_core, db)); }
void DSPiBridge::setPsybassParam(int param, float value, bool sendOnly) { LIVE(dspi_set_psybass_param(m_core, param, value)); }
void DSPiBridge::setUpmixProfileParam(int profile, int id, float value, bool sendOnly) {
    if (!upmixSupported()) return;
    LIVE(dspi_set_upmix_profile_param(m_core, profile, id, value));
}
void DSPiBridge::setSpatialParam(int id, float value, bool sendOnly) {
    if (!spatialSupported()) return;
    LIVE(dspi_set_spatial_param(m_core, id, value));
}
void DSPiBridge::setSubharmParam(int id, float value, bool sendOnly) { LIVE(dspi_set_subharm_param(m_core, id, value)); }
void DSPiBridge::setTubeParam(int idx, float value, bool sendOnly) { LIVE(dspi_set_tube_param(m_core, idx, value)); }

#undef LIVE

void DSPiBridge::setLevellerSpeed(int speed) {
    dspi_set_leveller_speed(m_core, speed);
    emit stateChanged();
}

void DSPiBridge::setLevellerLookahead(bool en) {
    dspi_set_leveller_lookahead(m_core, en);
    emit stateChanged();
}

void DSPiBridge::setLevellerMasks(int detector, int apply) {
    dspi_set_leveller_masks(m_core, detector, apply);
    emit stateChanged();
}

void DSPiBridge::setSubharmSolo(bool solo) {
    dspi_set_subharm_solo(m_core, solo);
    emit stateChanged();
}

QVariantList DSPiBridge::floatList(const float *v, int n) {
    QVariantList list;
    list.reserve(n);
    for (int i = 0; i < n; i++) list.append(v[i]);
    return list;
}

static QVariantMap upmixStatusMap(const UpmixStatus &st) {
    QVariantMap m;
    m["active"] = st.active;
    m["parkedReason"] = st.parked_reason;
    m["correlation"] = st.correlation;
    m["centerGain"] = st.center_gain;
    m["lsGain"] = st.ls_gain;
    m["rsGain"] = st.rs_gain;
    m["activeProfile"] = int(st.active_profile);
    m["genClip"] = st.gen_clip;
    QVariantList peaks;
    for (int i = 0; i < 7; i++) peaks.append(st.gen_peak[i]);
    m["genPeak"] = peaks;
    return m;
}

// The Upmixer window's telemetry (its 60 ms timer). On USB a read at once;
// over a hub or Wi-Fi the last result, with the next read on a worker, one at
// a time (macOS reads it on its poll queue): a slow link never holds the UI
QVariantMap DSPiBridge::fetchUpmixStatus() {
    if (!upmixSupported()) return QVariantMap();
    if (readsWait()) {
        if (!m_upmixRead.busy(m_loadGeneration)) {
            m_upmixRead = { true, m_loadGeneration };
            FfiCore *core = m_core;
            const quint64 generation = m_loadGeneration;
            QThreadPool::globalInstance()->start([this, core, generation]() {
                dspi_set_thread_reads_capped(true);
                UpmixStatus st = {};
                const bool ok = dspi_fetch_upmix_status(core, &st);
                dspi_set_thread_reads_capped(false);
                QMetaObject::invokeMethod(this, [this, generation, ok, st]() {
                    if (generation != m_loadGeneration) return;
                    m_upmixRead.inFlight = false;
                    m_upmixStatus = ok ? upmixStatusMap(st) : QVariantMap();
                }, Qt::QueuedConnection);
            });
        }
        if (m_upmixRead.generation != m_loadGeneration) return QVariantMap();
        return m_upmixStatus;
    }
    UpmixStatus st = {};
    if (!dspi_fetch_upmix_status(m_core, &st)) return QVariantMap();
    return upmixStatusMap(st);
}

// ── Upmixer v2 ──

QVariantList DSPiBridge::upmixProfiles() const {
    QVariantList list;
    if (!upmixSupported()) return list;
    for (int p = 0; p < 2; p++) {
        UpmixProfileInfo info = {};
        if (!dspi_upmix_profile(m_core, p, &info)) return QVariantList();
        QVariantList routes;
        for (int g = 0; g < 7; g++)
            routes.append(QVariantMap{ { "mask", int(info.route_mask[g]) }, { "trimDb", info.route_trim_db[g] },
                                       { "invert", info.route_invert[g] } });
        list.append(QVariantMap{ { "params", floatList(info.params, 18) }, { "routes", routes } });
    }
    return list;
}

void DSPiBridge::setUpmixRoute(int profile, int gen, int mask, float trimDb, bool invert) {
    if (!upmixSupported()) return;
    dspi_set_upmix_route(m_core, profile, gen, quint16(mask), trimDb, invert);
    emit stateChanged();
}

void DSPiBridge::applyUpmixProfile(int profile, const QVariantMap &p) {
    if (!upmixSupported()) return;
    UpmixProfileInfo info = {};
    const QVariantList params = p.value("params").toList();
    const QVariantList routes = p.value("routes").toList();
    if (params.size() < 18 || routes.size() < 7) return;
    for (int i = 0; i < 18; i++) info.params[i] = params[i].toFloat();
    for (int g = 0; g < 7; g++) {
        const QVariantMap r = routes[g].toMap();
        info.route_mask[g] = quint16(r.value("mask").toInt());
        info.route_trim_db[g] = r.value("trimDb").toFloat();
        info.route_invert[g] = r.value("invert").toBool();
    }
    dspi_apply_upmix_profile(m_core, profile, &info);
    emit stateChanged();
}

// Re-read on opening the window; the app redraws only if the device had
// something different
void DSPiBridge::refreshUpmixConfig() {
    if (!upmixSupported()) return;
    const QVariantList before = upmixProfiles();
    if (dspi_fetch_upmix_config(m_core) && upmixProfiles() != before) emit stateChanged();
}

void DSPiBridge::refreshSpatialConfig() {
    if (!spatialSupported()) return;
    const QVariantList before = spatialParams();
    if (dspi_fetch_spatial_config(m_core) && spatialParams() != before) emit stateChanged();
}

// ── Stereo spatializer ──

QVariantList DSPiBridge::spatialParams() const {
    QVariantList list;
    for (int id = SPATIAL_PARAM_ENABLED; id <= SPATIAL_PARAM_TRIM; id++) list.append(dspi_spatial_param(m_core, id));
    return list;
}

int DSPiBridge::spatialPairCount() const { return usable() ? dspi_spatial_pair_count(m_core) : 0; }

void DSPiBridge::applySpatialConfig(bool enabled, int mode, int pairs, const QVariantList &floats) {
    if (!spatialSupported() || floats.size() < SPATIAL_PARAM_COUNT) return;
    float f[SPATIAL_PARAM_COUNT];
    for (int k = 0; k < SPATIAL_PARAM_COUNT; k++) f[k] = floats[k].toFloat();
    dspi_apply_spatial_config(m_core, enabled, quint8(mode), quint8(pairs), f);
    emit stateChanged();
}

// ── AC-3 / DTS decoding ──

namespace {
QString codecName(const SpdifBitstreamStatus &b) {
    switch (b.format) {
    case SPDIF_FORMAT_AC3: return "AC-3";
    case SPDIF_FORMAT_DTS: return "DTS";
    case SPDIF_FORMAT_OTHER: return "Bitstream";
    default: return "PCM";
    }
}

// "5.1", "2.0", "3/1 + LFE" from liba52's acmod (DTS maps to the same codes);
// empty before the first decoded frame (macOS `layoutString`)
QString layoutString(const SpdifBitstreamStatus &b) {
    if (!(b.flags & SPDIF_BS_FLAG_DECODE_ACTIVE)) return QString();
    bool lfe = b.acmod_flags & 0x10;
    QString base;
    switch (b.acmod_flags & 0x0F) {
    case 0: base = "Dual Mono"; break;
    case 1: base = "1.0"; break;
    case 2: base = "2.0"; break;
    case 3: base = "3/0"; break;
    case 4: base = "2/1"; break;
    case 5: base = "3/1"; break;
    case 6: base = "2/2"; break;
    case 7: return lfe ? "5.1" : "5.0";
    case 10: base = "2.0 Matrix Surround"; break;
    default: return QString();
    }
    if (!lfe) return base;
    switch (b.acmod_flags & 0x0F) {
    case 1: return "1.1";
    case 2: return "2.1";
    default: return base + " + LFE";
    }
}

// Why a stream is silent, or empty when nothing is muted (macOS `muteReason`)
QString muteReason(const SpdifBitstreamStatus &b, bool decodeEnabled, bool canDecode) {
    if (!b.muted) return QString();
    QString codec = codecName(b);
    bool decodable = b.format == SPDIF_FORMAT_AC3
                     || (b.format == SPDIF_FORMAT_DTS && b.data_type != 12 && b.data_type != 13);
    if (decodable && !canDecode) return codec + " is detected and muted. Decoding needs an RP2350 device.";
    if (decodable && !decodeEnabled) return codec + " is muted because decoding is switched off.";
    if (b.format == SPDIF_FORMAT_DTS)
        return "This DTS stream is a type the device does not decode (only DTS core with 512-sample frames is), so it plays as silence.";
    if (b.format == SPDIF_FORMAT_OTHER)
        return "An encoded stream the device does not decode is muted so it never plays as noise.";
    return codec + " is muted.";
}
}

QVariantMap DSPiBridge::decode() const {
    QVariantMap m;
    const auto *s = state();
    bool supported = usable() && s->decode_supported;
    m["supported"] = supported;
    // RP2040 detects and mutes; only RP2350 decodes
    bool capable = supported && s->platform_id == 1;
    m["capable"] = capable;
    // A value out of range takes the default (on, full, apply)
    auto field = [&](int k, int hi, int def) {
        int v = s->decode_config[k];
        return v <= hi ? v : def;
    };
    bool enabled = field(0, 1, 1) == 1;
    int drc = field(1, 2, DECODE_DRC_FULL), dialnorm = field(2, 1, DECODE_DIALNORM_APPLY);
    m["enabled"] = enabled;
    m["drc"] = drc;
    m["dialnorm"] = dialnorm;
    m["decoding"] = decodeActive();
    const SpdifBitstreamStatus b = s->bitstream;
    bool have = usable() && s->bitstream_supported;
    bool isDecoding = have && (b.flags & SPDIF_BS_FLAG_DECODE_ACTIVE);
    bool isBitstream = have && (b.format != SPDIF_FORMAT_PCM || b.muted);
    m["bitstreamSupported"] = have;
    m["isDecoding"] = isDecoding;
    m["isBitstream"] = isBitstream;
    m["muted"] = have && b.muted;
    QString codec = codecName(b), layout = layoutString(b);
    m["codec"] = codec;
    m["layout"] = layout;
    // Short badge: "PCM", "AC-3 5.1", "DTS (muted)"
    QString badge = !have ? "PCM" : isDecoding ? (layout.isEmpty() ? codec : codec + " " + layout)
                  : b.muted ? codec + " (muted)" : codec;
    m["badge"] = badge;
    m["dataType"] = int(b.data_type);
    m["burstPeriod"] = int(b.burst_period);
    m["burstCount"] = qulonglong(b.burst_count);
    m["pcError"] = bool(b.flags & SPDIF_BS_FLAG_PC_ERROR);
    m["cpuPct"] = int(b.decode_cpu_pct);
    m["lateBlocks"] = int(b.late_blocks);
    // The caption under the badge: what is decoding, or why it is silent
    QString detail;
    if (isDecoding) {
        detail = "Decoding " + codec + (layout.isEmpty() ? "" : " " + layout) + " into inputs 1-6.";
        if (dialnorm == DECODE_DIALNORM_APPLY && b.dialnorm > 0) {
            int db = b.format == SPDIF_FORMAT_AC3 ? 31 - int(b.dialnorm) : int(b.dialnorm);
            if (db > 0) detail += QString(" Dialogue normalisation: -%1 dB.").arg(db);
        }
    } else if (have && !muteReason(b, enabled, capable).isEmpty()) {
        detail = muteReason(b, enabled, capable);
    } else if (!(s->input_enable_mask & INPUT_ENABLE_SPDIF)) {
        detail = "The S/PDIF input is switched off.";
    } else {
        detail = "No encoded stream on the S/PDIF input.";
    }
    m["detail"] = detail;
    return m;
}

void DSPiBridge::setDecodeConfig(bool enabled, int drc, int dialnorm) {
    if (!usable() || !state()->decode_supported) return;
    emit aboutToEdit(HISTORY_WIRING);
    if (!dspi_set_decode_config(m_core, enabled, quint8(qBound(0, drc, 2)), quint8(qBound(0, dialnorm, 1)))) {
        emit stateChanged();
        return;
    }
    emit stateChanged();
}

void DSPiBridge::refreshBitstreamStatus() {
    FfiCore *core = m_core;
    readOnWorker("bitstream", [core]() -> QVariant {
        SpdifBitstreamStatus st = {};
        return dspi_fetch_bitstream_status(core, &st) ? QByteArray(reinterpret_cast<const char *>(&st), sizeof st) : QByteArray();
    }, [this](const QVariant &v) {
        const QByteArray bytes = v.toByteArray();
        SpdifBitstreamStatus st;
        if (bytes.size() == int(sizeof st)) memcpy(&st, bytes.constData(), sizeof st);
        dspi_adopt_bitstream_status(m_core, bytes.isEmpty() ? nullptr : &st);
        bitstreamFetched();
    });
}

// The burst counters move with every read while a stream plays; the app
// re-evaluates only when what the pages show (format, mute, decode state,
// stream layout and dialnorm) changed
void DSPiBridge::bitstreamFetched() {
    const SpdifBitstreamStatus &b = state()->bitstream;
    QByteArray shown(8, 0);
    shown[0] = char(b.format); shown[1] = char(b.data_type); shown[2] = char(b.muted); shown[3] = char(b.flags);
    shown[4] = char(b.dialnorm); shown[5] = char(b.acmod_flags); shown[6] = char(state()->bitstream_supported);
    if (shown == m_bitstreamShown) return;
    m_bitstreamShown = shown;
    // Decoding sets a 4 ms floor on the output latency
    if (decodeActive() != m_wasDecoding) {
        m_wasDecoding = decodeActive();
        refreshOutputLatency();
    }
    const bool flag = b.flags & SPDIF_BS_FLAG_DECODE_ACTIVE;
    if (flag != m_layoutDecoding) {
        m_layoutDecoding = flag;
        const auto *st = state();
        if (st->input_source == 1 || (st->input_source >= 4 && st->input_source <= 6)) emit defaultVisibilityReset();
    }
    emit stateChanged();
}

void DSPiBridge::applyDefaultVisibility()
{
    // Every live input: the host's USB format, I2S or ADAT channels, or the
    // six a decoded stream fills
    m_liveInputs = liveInputCount();
    const int inputs = qMin(int(state()->num_input_channels), qMax(m_liveInputs, decodeActive() ? 6 : 2));
    bool changed = false;
    for (int ch = 0; ch < kAppChannelCount; ch++) {
        const int in = inputOf(ch), out = outputOf(ch);
        const bool on = (in >= 0 && in < inputs) || (out >= 0 && state()->output_enabled[out]);
        changed |= m_channelVisible[ch] != on;
        m_channelVisible[ch] = on;
    }
    if (changed) emit magnitudesChanged();
}

// Outputs switched on or off since the last look, by anyone: their dashboard
// curves and open pages follow (outputEnableChanged)
void DSPiBridge::noteEnabledOutputs(bool announce)
{
    if (!usable()) return;
    uint32_t now = 0;
    for (int o = 0; o < state()->num_output_channels && o < MAX_OUTPUTS; o++)
        if (state()->output_enabled[o]) now |= 1u << o;
    const uint32_t moved = now ^ m_enabledOutputs;
    m_enabledOutputs = now;
    if (!announce) return;
    for (int o = 0; o < MAX_OUTPUTS; o++)
        if ((moved >> o) & 1u) emit outputEnableChanged(o, (now >> o) & 1u);
}

void DSPiBridge::fetchSubharmHeadroom(const QJSValue &done) {
    FfiCore *core = m_core;
    readOnWorker("subharmHeadroom", [core]() -> QVariant {
        float db = 0;
        return dspi_fetch_subharm_headroom(core, &db) ? db : 0.0f;
    }, [this, done](const QVariant &v) { answer(done, { v.toDouble() }); });
}

// The synth window's meter (its 100 ms timer): as fetchUpmixStatus
QVariantList DSPiBridge::fetchSubharmMeter() {
    if (!usable()) return QVariantList();
    const int n = state()->num_output_channels;
    if (readsWait()) {
        if (!m_subharmRead.busy(m_loadGeneration)) {
            m_subharmRead = { true, m_loadGeneration };
            FfiCore *core = m_core;
            const quint64 generation = m_loadGeneration;
            QThreadPool::globalInstance()->start([this, core, generation, n]() {
                dspi_set_thread_reads_capped(true);
                std::array<float, MAX_OUTPUTS> m {};
                const bool ok = dspi_fetch_subharm_meter(core, m.data());
                dspi_set_thread_reads_capped(false);
                QMetaObject::invokeMethod(this, [this, generation, ok, m, n]() {
                    if (generation != m_loadGeneration) return;
                    m_subharmRead.inFlight = false;
                    m_subharmMeter = ok ? floatList(m.data(), n) : QVariantList();
                }, Qt::QueuedConnection);
            });
        }
        if (m_subharmRead.generation != m_loadGeneration) return QVariantList();
        return m_subharmMeter;
    }
    float m[MAX_OUTPUTS] = {};
    if (!dspi_fetch_subharm_meter(m_core, m)) return QVariantList();
    return floatList(m, n);
}

void DSPiBridge::setPsybassOutputMask(int mask) {
    dspi_set_psybass_mask(m_core, mask);
    emit stateChanged();
}

// ── Channel names ──

void DSPiBridge::resetChannelNames() {
    auto *s = state();
    int nIn = s->num_input_channels, nOut = s->num_output_channels;
    for (int i = 0; i < nIn; i++) {
        // Stereo USB input: USB L / USB R; multichannel: USB 1..8
        QString name = nIn == 2 ? (i == 0 ? "USB L" : "USB R") : QString("USB %1").arg(i + 1);
        dspi_set_channel_name(m_core, i, name.toUtf8().constData());
    }
    // The default name follows the slot type, as the firmware's does
    static const char *kTypeNames[] = { "SPDIF", "I2S", "PWM" };
    for (int o = 0; o < nOut; o++) {
        const int slot = o / 2;
        const int type = slot < MAX_PHYSICAL_OUTPUTS ? s->output_types[slot] : 0;
        QString name = QString("%1 %2 %3").arg(kTypeNames[type <= 2 ? type : 0]).arg(slot + 1).arg(o % 2 ? "R" : "L");
        dspi_set_channel_name(m_core, nIn + o, name.toUtf8().constData());
    }
    emit stateChanged();
}

// ── Hardware IO ──

int DSPiBridge::hardwareEdited(int status) {
    emit stateChanged();
    // Whatever the outcome the pins may have moved (or the refusal changed
    // nothing, and the re-read costs one GET)
    refreshPinMap(false);
    return status;
}

bool DSPiBridge::outputSlotStopped(int slot) const {
    return slot > 0 && !(state()->outputs_on_live && slot < state()->output_slot_count_live);
}

// Several settings were written behind the setters here (undo, a preset's own
// wiring): show them, and follow those the device makes a moment later
void DSPiBridge::settingsWritten() {
    if (state()->latency.pending || state()->latency.requested_id != state()->latency.effective_id) {
        m_latencySerial = m_selectedSerial;
        m_latencyPolls = 0;
        m_latencyTimer->start();
    }
    if (state()->outputs_on != state()->outputs_on_live || state()->output_slot_count != state()->output_slot_count_live)
        awaitOutputBlock();
    rememberDeviceName();
    emit stateChanged();
    refreshPinMap(true);
}

// ── Pin map ──

void DSPiBridge::loadPinMap() {
    QVariantMap m;
    if (deviceOpen()) {
        const QByteArray buf = coreText([this](char *b, uint32_t n) { return dspi_pin_map_json(m_core, b, n); }, 16 * 1024);
        m = QJsonDocument::fromJson(buf).object().toVariantMap();
    }
    if (m == m_pinMap) return;
    m_pinMap = m;
    emit pinMapChanged();
}

void DSPiBridge::refreshPinMap(bool force) {
    if (!usable()) {
        loadPinMap();
        return;
    }
    // On a worker: a sweep for an open pin page is a request per function,
    // and the device answers late while it stores something
    if (m_pinRead.busy(m_loadGeneration)) { m_pinAgain = qMax(m_pinAgain, force ? 2 : 1); return; }
    m_pinRead = { true, m_loadGeneration };
    m_pinAgain = 0;
    FfiCore *core = m_core;
    const quint64 generation = m_loadGeneration;
    QThreadPool::globalInstance()->start([this, core, generation, force]() {
        dspi_set_thread_reads_capped(true);
        const uint32_t result = dspi_pin_map_refresh(core, force);
        dspi_set_thread_reads_capped(false);
        QMetaObject::invokeMethod(this, [this, generation, result]() {
            if (generation != m_loadGeneration) return;
            m_pinRead.inFlight = false;
            pinMapRead(result);
            if (m_pinAgain) refreshPinMap(m_pinAgain == 2);
        }, Qt::QueuedConnection);
    });
}

void DSPiBridge::pinMapRead(uint32_t r) {
    if (r & PINMAP_CHANGED) loadPinMap();
    if (m_pinReport && !(r & PINMAP_RETRY_LATER)) {
        m_pinReport = false;
        reportPinSubstitutions();
    }
    // A BUSY answer (a Control Surfaces revert holds two sets of bindings)
    // retries shortly; a lock or timeout later, keeping the old data (macOS)
    if (r & PINMAP_RETRY_SOON) {
        if (!m_pinRetryPending && ++m_pinRetrySoon <= 20) {
            m_pinRetryPending = true;
            QTimer::singleShot(250, this, [this]() { m_pinRetryPending = false; refreshPinMap(true); });
        }
    } else if (r & PINMAP_RETRY_LATER) {
        if (!m_pinRetryPending && ++m_pinRetryLater <= 5) {
            m_pinRetryPending = true;
            QTimer::singleShot(2000, this, [this]() { m_pinRetryPending = false; refreshPinMap(true); });
        }
    } else {
        m_pinRetrySoon = m_pinRetryLater = 0;
    }
}

void DSPiBridge::watchPinMap(bool on) {
    dspi_pin_map_watch(m_core, on);
    if (on) scheduleWatchRefresh();
}

void DSPiBridge::watchCsPins(int slot, bool on) {
    if (slot < 0 || slot > 255) return;
    dspi_pin_map_watch_cs(m_core, uint8_t(slot), on);
    if (on) scheduleWatchRefresh();
}

// Every picker on a page watches: one refresh once they have all registered
void DSPiBridge::scheduleWatchRefresh() {
    if (m_pinWatchRefresh) return;
    m_pinWatchRefresh = true;
    QTimer::singleShot(0, this, [this]() { m_pinWatchRefresh = false; refreshPinMap(false); });
}

void DSPiBridge::reportPinSubstitutions() {
    char buf[512];
    if (dspi_pin_substitutions(m_core, buf, sizeof buf))
        showNotice(QString::fromUtf8(buf), "The device replaced these functions' pins, or switched them off, because a "
                   "stored pin was taken or invalid. Check them in Settings.", 12);
}

QVariantList DSPiBridge::pinChoices(const QString &key, int function, int index, int role, int group, int current,
                                    int mode, bool shareable) const {
    const QByteArray k = key.toUtf8();
    const QByteArray rows = coreText([&](char *b, uint32_t n) {
        return dspi_pin_choices(m_core, k.constData(), int8_t(qBound(-1, mode, 1)), uint8_t(function), uint8_t(index),
                                uint8_t(role), int8_t(qBound(-1, group, 1)), uint8_t(qBound(0, current, 255)), shareable, b, n);
    }, 8192);
    return QJsonDocument::fromJson(rows).array().toVariantList();
}

QString DSPiBridge::pinOwner(int pin, int function, int index) const {
    char buf[256];
    if (pin < 0 || pin > 63) return {};
    return dspi_pin_owner(m_core, uint8_t(pin), uint8_t(function), uint8_t(index), buf, sizeof buf)
        ? QString::fromUtf8(buf) : QString();
}

QString DSPiBridge::pinStartWarning(const QString &key, int function, int index, int pin) const {
    char buf[256];
    if (pin < 0 || pin > 254) return {};
    const QByteArray k = key.toUtf8();
    return dspi_pin_start_warning(m_core, k.constData(), uint8_t(function), uint8_t(index), uint8_t(pin), buf, sizeof buf)
        ? QString::fromUtf8(buf) : QString();
}

QString DSPiBridge::pinStoredNote(int pin, int function, int index) const {
    char buf[256];
    if (pin < 0 || pin > 63) return {};
    return dspi_pin_stored_note(m_core, uint8_t(pin), uint8_t(function), uint8_t(index), buf, sizeof buf)
        ? QString::fromUtf8(buf) : QString();
}

QString DSPiBridge::pinConflict(int function, int index, const QVariantList &pins) const {
    if (!usable()) return {};
    QVector<uint8_t> list;
    for (const QVariant &v : pins)
        if (v.toInt() >= 0 && v.toInt() < 64) list.append(uint8_t(v.toInt()));
    char buf[512];
    return dspi_pin_conflict(m_core, uint8_t(function), uint8_t(index), list.constData(), uint32_t(list.size()),
                             buf, sizeof buf) ? QString::fromUtf8(buf) : QString();
}

void DSPiBridge::moveOutputPins(const QVariantList &pins, bool resetRight, const QJSValue &done) {
    QJsonArray list;
    for (const QVariant &v : pins) list.append(qBound(0, v.toInt(), 255));
    m_operations->run({ { "op", "moveOutputPins" }, { "pins", list }, { "resetRight", resetRight } }, [this, done](const QJsonObject &r) {
        // Unsaved only if something actually moved
        hardwareEdited(r.value("moved").toBool() ? PIN_CONFIG_SUCCESS : PIN_CONFIG_INVALID_PIN);
        QVariantMap out = r.toVariantMap();
        if (!r.contains("problems")) out = { { "problems", QStringList { "Device not connected" } }, { "notes", QStringList() } };
        answer(done, { scriptValue(out) });
    }, [this]() { emit aboutToEdit(HISTORY_WIRING); });
}

int DSPiBridge::setSpdifRxCount(int count) { emit aboutToEdit(HISTORY_WIRING); return hardwareEdited(dspi_set_spdif_rx_count(m_core, count)); }

void DSPiBridge::setPwmLevel(int slot, int level) {
    emit aboutToEdit(HISTORY_WIRING);
    hardwareEdited(dspi_set_pwm_level(m_core, slot, level) ? PIN_CONFIG_SUCCESS : 0xFF);
}

QVariantMap DSPiBridge::hardware() const {
    auto *s = state();
    auto list = [](const uint8_t *v, int n) { QVariantList l; for (int i = 0; i < n; i++) l.append(int(v[i])); return l; };
    QVariantMap m;
    m["rp2350"] = s->platform_id == 1;
    m["numPinOutputs"] = int(s->num_pin_outputs);
    m["outputPins"] = list(s->output_pins, s->num_pin_outputs);
    m["outputTypes"] = list(s->output_types, s->num_pin_outputs);
    m["outputPinsR"] = list(s->output_pins_r, s->num_pin_outputs);
    m["pwmLevels"] = list(s->pwm_levels, s->num_pin_outputs);
    // The main outputs: what was asked for, and what runs. An output in use
    // holds its pins; the rest only store their settings.
    QVariantList inUse, running;
    for (int i = 0; i < s->num_pin_outputs; i++) {
        const bool wanted = s->outputs_on && i < s->output_slot_count, live = s->outputs_on_live && i < s->output_slot_count_live;
        inUse.append(wanted || live);
        running.append(live);
    }
    m["outputsInUse"] = inUse;
    m["outputsRunning"] = running;
    m["hasOutputSwitch"] = usable() && dspi_has_output_switch(m_core);
    m["outputsOn"] = s->outputs_on;
    m["outputCount"] = int(s->output_slot_count);
    m["outputsSwitching"] = s->outputs_on != s->outputs_on_live;
    m["outputCountChanging"] = s->output_slot_count != s->output_slot_count_live;
    m["startupVolumeMode"] = int(s->startup_volume_mode);
    m["startupVolume"] = s->startup_volume_db;
    m["bckPin"] = int(s->i2s_bck_pin);
    m["bckPinSlave"] = int(s->i2s_bck_pin_slave);
    m["clockPinMode"] = int(s->i2s_clock_pin_mode);
    m["mckEnabled"] = s->mck_enabled;
    m["mckPin"] = int(s->mck_pin);
    m["mckMultiplier"] = int(s->mck_multiplier);
    m["adatOutEnabled"] = s->adat_out_enabled;
    m["adatOutPin"] = int(s->adat_out_pin);
    m["spdifRxPins"] = list(s->spdif_rx_pins, 4);
    m["spdifMask"] = int(s->spdif_inputs_enabled);
    m["spdifEnabled"] = (s->input_enable_mask & INPUT_ENABLE_SPDIF) != 0;
    m["spdifCount"] = int(s->spdif_rx_count);
    m["i2sEnabled"] = (s->input_enable_mask & INPUT_ENABLE_I2S) != 0;
    m["i2sRxPins"] = list(s->i2s_rx_pins, 4);
    m["i2sChannels"] = int(s->i2s_input_channels);
    m["inputRate"] = int(s->i2s_input_rate);
    m["i2sClockMode"] = int(s->i2s_clock_mode);
    m["adatInEnabled"] = s->adat_input_enabled;
    m["adatInPin"] = int(s->adat_input_pin);
    m["adatInClockMode"] = int(s->adat_input_clock_mode);
    m["inputSource"] = int(s->input_source);
    m["lgEnabled"] = s->lg_sound_sync_enabled;
    m["dacMuteSupported"] = s->dac_mute_supported;
    m["dacMuteEnabled"] = s->dac_mute_enabled;
    m["dacMuteActiveLow"] = s->dac_mute_active_low;
    m["dacMutePin"] = int(s->dac_mute_pin);
    m["dacMuteHoldMs"] = int(s->dac_mute_hold_ms);
    m["dacMuteReleaseMs"] = int(s->dac_mute_release_ms);
    m["ctrlSupported"] = s->ctrl_iface_supported;
    m["uartEnabled"] = s->uart.enabled;
    m["uartTx"] = int(s->uart.tx_pin);
    m["uartRx"] = int(s->uart.rx_pin);
    m["uartNotify"] = s->uart.notify;
    m["uartBaud"] = int(s->uart.baud);
    m["uartLive"] = s->ctrl_status.uart_live;
    m["uartStatus"] = int(s->ctrl_status.uart_last_status);
    m["i2cEnabled"] = s->i2c.enabled;
    m["i2cSda"] = int(s->i2c.sda_pin);
    m["i2cScl"] = int(s->i2c.scl_pin);
    m["i2cAddress"] = int(s->i2c.address);
    m["i2cLive"] = s->ctrl_status.i2c_live;
    m["i2cStatus"] = int(s->ctrl_status.i2c_last_status);
    m["ctrlProtocol"] = int(s->ctrl_status.protocol_version);
    return m;
}

int DSPiBridge::setOutputType(int slot, int kind) { emit aboutToEdit(HISTORY_WIRING); return hardwareEdited(dspi_set_output_type(m_core, slot, kind)); }
int DSPiBridge::setI2sBckPin(int role, int pin) { emit aboutToEdit(HISTORY_WIRING); return hardwareEdited(dspi_set_i2s_bck_pin(m_core, role, pin)); }
int DSPiBridge::setI2sClockPinMode(int mode) { emit aboutToEdit(HISTORY_WIRING); return hardwareEdited(dspi_set_i2s_clock_pin_mode(m_core, mode)); }
int DSPiBridge::setMckEnabled(bool enabled) { emit aboutToEdit(HISTORY_WIRING); return hardwareEdited(dspi_set_mck_enabled(m_core, enabled)); }
int DSPiBridge::setMckPin(int pin) { emit aboutToEdit(HISTORY_WIRING); return hardwareEdited(dspi_set_mck_pin(m_core, pin)); }
int DSPiBridge::setMckMultiplier(int mult) { emit aboutToEdit(HISTORY_WIRING); return hardwareEdited(dspi_set_mck_multiplier(m_core, mult)); }
int DSPiBridge::setAdatOutEnabled(bool enabled) { emit aboutToEdit(HISTORY_WIRING); return hardwareEdited(dspi_set_adat_out_enabled(m_core, enabled)); }
int DSPiBridge::setAdatOutPin(int pin) { emit aboutToEdit(HISTORY_WIRING); return hardwareEdited(dspi_set_adat_out_pin(m_core, pin)); }
int DSPiBridge::setSpdifRxPin(int index, int pin) { emit aboutToEdit(HISTORY_WIRING); return hardwareEdited(dspi_set_spdif_rx_pin(m_core, index, pin)); }
int DSPiBridge::setI2sRxPin(int pair, int pin) { emit aboutToEdit(HISTORY_WIRING); return hardwareEdited(dspi_set_i2s_rx_pin(m_core, pair, pin)); }
int DSPiBridge::setI2sInputChannels(int channels) { emit aboutToEdit(HISTORY_WIRING); return hardwareEdited(dspi_set_i2s_input_channels(m_core, channels)); }
int DSPiBridge::setAdatInputEnabled(bool enabled) { emit aboutToEdit(HISTORY_WIRING); return hardwareEdited(dspi_set_adat_input_enabled(m_core, enabled)); }
int DSPiBridge::setSpdifRxEnabled(bool enabled) { emit aboutToEdit(HISTORY_WIRING); return hardwareEdited(dspi_set_spdif_rx_enable(m_core, enabled)); }
int DSPiBridge::setI2sInputEnabled(bool enabled) { emit aboutToEdit(HISTORY_WIRING); return hardwareEdited(dspi_set_i2s_input_enable(m_core, enabled)); }
int DSPiBridge::setAdatInputPin(int pin) { emit aboutToEdit(HISTORY_WIRING); return hardwareEdited(dspi_set_adat_input_pin(m_core, pin)); }
int DSPiBridge::setAdatInputClockMode(int mode) { emit aboutToEdit(HISTORY_WIRING); return hardwareEdited(dspi_set_adat_input_clock_mode(m_core, mode)); }

void DSPiBridge::setInputRate(int index) {
    emit aboutToEdit(HISTORY_WIRING);
    if (dspi_set_input_rate(m_core, index)) hardwareEdited(PIN_CONFIG_SUCCESS);
}

void DSPiBridge::setI2sClockMode(int mode) {
    emit aboutToEdit(HISTORY_WIRING);
    if (dspi_set_i2s_clock_mode(m_core, mode)) hardwareEdited(PIN_CONFIG_SUCCESS);
}

void DSPiBridge::setLgSoundSync(bool enabled) {
    emit aboutToEdit(HISTORY_DEVICE);
    dspi_set_lg_sound_sync(m_core, enabled);
    emit stateChanged();
}

void DSPiBridge::setDacMute(bool enabled, bool activeLow, int pin, int holdMs, int releaseMs) {
    emit aboutToEdit(HISTORY_DEVICE);
    if (!dspi_set_dac_mute(m_core, enabled, activeLow, pin, holdMs, releaseMs)) {
        refreshPinMap(false);
        emit dacMuteApplied(false);
        return;
    }
    emit stateChanged();
    // The device validates and applies it in its main loop; read back what it
    // kept, once the last of several quick edits is in
    const int edit = ++m_dacMuteEdit;
    QTimer::singleShot(150, this, [=]() {
        if (edit != m_dacMuteEdit) return;
        dspi_fetch_dac_mute(m_core);
        auto *s = state();
        bool kept = s->dac_mute_enabled == enabled && (!enabled || (s->dac_mute_pin == pin
                    && s->dac_mute_active_low == activeLow && s->dac_mute_hold_ms == holdMs
                    && s->dac_mute_release_ms == releaseMs));
        // The pin is claimed on the device's main loop, so an enable on a held
        // pin reads back disabled (or on the old pin): say who holds it
        // (macOS confirmDacHwMuteConfig)
        if (enabled && (!s->dac_mute_enabled || s->dac_mute_pin != pin)) {
            const QString who = pinConflict(9 /* DAC mute */, 0, { pin });
            showNotice(s->dac_mute_enabled ? "DAC mute kept its old pin" : "DAC mute was not enabled",
                       who.isEmpty() ? QString("GPIO %1 could not be claimed").arg(pin) : who);
        }
        emit stateChanged();
        refreshPinMap(false);
        emit dacMuteApplied(kept);
    });
}

int DSPiBridge::testDacMute() { return dspi_test_dac_mute(m_core); }

void DSPiBridge::setUart(bool enabled, int txPin, int rxPin, bool notify, int baud) {
    UartConfig c = { enabled, uint8_t(txPin), uint8_t(rxPin), notify, uint32_t(baud) };
    // A bad baud or pin is refused at once, with its PIN_CONFIG_* reason
    if (uint8_t refused = dspi_set_uart(m_core, c)) { emit ctrlIfaceApplied(0, refused); return; }
    QTimer::singleShot(250, this, [this]() {
        dspi_fetch_ctrl_ifaces(m_core);
        emit stateChanged();
        refreshPinMap(false);
        emit ctrlIfaceApplied(0, state()->ctrl_status.uart_last_status);
    });
}

void DSPiBridge::setI2c(bool enabled, int sdaPin, int sclPin, int address) {
    I2cConfig c = { enabled, uint8_t(sdaPin), uint8_t(sclPin), uint8_t(address) };
    if (uint8_t refused = dspi_set_i2c(m_core, c)) { emit ctrlIfaceApplied(1, refused); return; }
    QTimer::singleShot(250, this, [this]() {
        dspi_fetch_ctrl_ifaces(m_core);
        emit stateChanged();
        refreshPinMap(false);
        emit ctrlIfaceApplied(1, state()->ctrl_status.i2c_last_status);
    });
}

void DSPiBridge::refreshCtrlIfaces() {
    if (!usable()) return;
    dspi_fetch_ctrl_ifaces(m_core);
    emit stateChanged();
}

void DSPiBridge::readOnWorker(const QString &kind, std::function<QVariant()> fetch, std::function<void(const QVariant &)> then) {
    if (!usable()) return;
    WorkerRead &r = m_workerReads[kind];
    if (r.read.busy(m_loadGeneration)) { r.again = true; return; }
    r = { { true, m_loadGeneration }, false };
    const quint64 generation = m_loadGeneration;
    QThreadPool::globalInstance()->start([this, kind, generation, fetch, then]() {
        dspi_set_thread_reads_capped(true);
        const QVariant value = fetch();
        dspi_set_thread_reads_capped(false);
        QMetaObject::invokeMethod(this, [this, kind, generation, fetch, then, value]() {
            if (generation != m_loadGeneration) return;
            WorkerRead &r = m_workerReads[kind];
            r.read.inFlight = false;
            if (r.again) readOnWorker(kind, fetch, then);
            then(value);
        }, Qt::QueuedConnection);
    });
}

void DSPiBridge::fetchInputLock(int which, const QJSValue &done) {
    FfiCore *core = m_core;
    readOnWorker(which == 0 ? "i2sLock" : "adatLock", [core, which]() -> QVariant {
        InputLockStatus st = {};
        if (!dspi_fetch_input_lock(core, uint8_t(which), &st)) return QVariantMap();
        return QVariantMap { { "state", int(st.state) }, { "clockMode", int(st.clock_mode) }, { "detectedRate", int(st.detected_rate) },
                             { "measuredHz", int(st.measured_hz) }, { "rateOk", st.rate_ok } };
    }, [this, done](const QVariant &v) { answer(done, { scriptValue(v.toMap()) }); });
}

void DSPiBridge::fetchAdatOutStatus(const QJSValue &done) {
    FfiCore *core = m_core;
    readOnWorker("adatOut", [core]() -> QVariant {
        AdatOutStatus st = {};
        if (!dspi_fetch_adat_out_status(core, &st)) return QVariantMap();
        return QVariantMap { { "enabled", st.enabled }, { "active", st.active }, { "pin", int(st.pin) }, { "rateOk", st.rate_ok },
                             { "resyncCount", int(st.resync_count) }, { "slipCount", int(st.slip_count) } };
    }, [this, done](const QVariant &v) { answer(done, { scriptValue(v.toMap()) }); });
}

void DSPiBridge::refreshRunningRate() {
    if (!usable() || m_rateRead.busy(m_loadGeneration)) return;
    m_rateRead = { true, m_loadGeneration };
    FfiCore *core = m_core;
    const quint64 generation = m_loadGeneration;
    QThreadPool::globalInstance()->start([this, core, generation]() {
        dspi_set_thread_reads_capped(true);
        const int hz = int(dspi_fetch_input_rate(core));
        dspi_set_thread_reads_capped(false);
        QMetaObject::invokeMethod(this, [this, generation, hz]() {
            if (generation != m_loadGeneration) return;
            m_rateRead.inFlight = false;
            if (hz == m_runningRate) return;
            m_runningRate = hz;
            emit runningRateChanged();
        }, Qt::QueuedConnection);
    });
}
