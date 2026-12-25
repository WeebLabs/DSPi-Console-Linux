#include "CsController.h"
#include "DSPiBridge.h"

#include <QJSEngine>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QPointer>
#include <QThreadPool>

extern "C" {
#include "dspi_core.h"
}

CsController::CsController(DSPiBridge *bridge, QObject *parent)
    : QObject(parent), m_bridge(bridge)
{
    // Polls skip a tick while the last one is still on its way
    m_displayPoll.setInterval(1000);
    connect(&m_displayPoll, &QTimer::timeout, this, [this]() {
        if (!m_bridge->deviceFlowRunning() && !queued("displayStatus")) apply({ { "op", "displayStatus" } });
    });
    // Run counts, the queue and a bound arm switch change without a notification
    m_runsPoll.setInterval(1000);
    connect(&m_runsPoll, &QTimer::timeout, this, &CsController::readRuns);
    // A running automation pushes no progress, so follow it until it ends (with
    // a ceiling: steps can carry minute-long delays); finishJob stops it
    m_runPoll.setInterval(250);
    connect(&m_runPoll, &QTimer::timeout, this, [this]() {
        if (++m_runPolls >= 120) m_runPoll.stop();
        readRuns();
    });

    // The catalogue needs no device
    m_catalog = call(QByteArrayLiteral("{\"op\":\"catalog\"}"), 64 * 1024);

    connect(m_bridge, &DSPiBridge::devicesChanged, this, &CsController::onDeviceChanged);
    connect(m_bridge, &DSPiBridge::csNotified, this, &CsController::onNotified);
    onDeviceChanged();
}

void CsController::setWatchDisplay(bool on) {
    if (on == m_displayPoll.isActive()) return;
    if (on && supported()) m_displayPoll.start(); else m_displayPoll.stop();
    emit watchDisplayChanged();
}

void CsController::setWatchRuns(bool on) {
    if (on == m_runsPoll.isActive()) return;
    if (on && supported()) { readRuns(); m_runsPoll.start(); } else m_runsPoll.stop();
    emit watchRunsChanged();
}

void CsController::readRuns() {
    if (!m_bridge->deviceFlowRunning() && !queued("autoStatus")) apply({ { "op", "autoStatus" } });
}

void CsController::setBluetoothAvailable(bool on) {
    if (on == m_bluetoothAvailable) return;
    m_bluetoothAvailable = on;
    emit bluetoothAvailableChanged();
}

// A new device (or none): read its configuration once the window has drawn
void CsController::onDeviceChanged() {
    const bool usable = m_bridge->connected() && m_bridge->compat() == COMPAT_OK;
    const QString serial = usable ? m_bridge->selectedSerial() : QString();
    if (serial == m_serial) return;
    m_serial = serial;
    // What was queued for the last board is dropped; one still running is
    // ignored when it ends
    m_generation++;
    m_queue.clear();
    m_runPoll.stop();
    setWatchRuns(false);
    m_displayPoll.stop();
    m_model.clear();
    m_snapshot.clear();
    m_displayState.clear();
    m_auxLive.clear();
    m_runs.clear();
    m_revision++;
    emit changed();
    emit displayStateChanged();
    emit auxLiveChanged();
    emit runsChanged();
    emit reloaded();
    if (!usable) return;
    QTimer::singleShot(0, this, [this, serial]() {
        if (serial == m_serial) refresh();
    });
}

void CsController::refresh() {
    if (!m_bridge->connected() || queued("refresh")) return;
    apply({ { "op", "refresh" } });
}

// The device announces no change another console makes to its controls: the
// page reads them again when it opens, as macOS does
void CsController::reread() {
    if (!supported() || !m_bridge->connected() || queued("refresh")) return;
    Job job;
    job.ops = { QVariantMap { { "op", "refresh" } } };
    job.follow = true;
    enqueue(job);
}

void CsController::resync() {
    reload();
    emit reloaded();
}

void CsController::shutdown() {
    m_shutDown = true;
    m_generation++;
    m_queue.clear();
    m_current = Job();
    m_displayPoll.stop();
    m_runsPoll.stop();
    m_runPoll.stop();
}

// Re-read the core's snapshot; tell the pages only if something changed
void CsController::reload() {
    QByteArray buf(64 * 1024, '\0');
    uint32_t needed = dspi_cs_snapshot(m_bridge->core(), buf.data(), uint32_t(buf.size()));
    if (needed > uint32_t(buf.size())) {
        buf.resize(int(needed));
        needed = dspi_cs_snapshot(m_bridge->core(), buf.data(), uint32_t(buf.size()));
    }
    buf.truncate(int(qMax<uint32_t>(1, needed) - 1));
    QJsonObject obj = QJsonDocument::fromJson(buf).object();
    QJsonObject display = obj.value("display").toObject();
    const QVariantMap state = display.take("status").toObject().toVariantMap();
    // What is still on its way there counts: a page read back after one edit
    // must not undo the newer one waiting behind it
    auto overlay = [&display](const Job &j) {
        for (const QVariant &v : j.ops) {
            const QJsonObject op = QJsonObject::fromVariantMap(v.toMap());
            const QString kind = op.value("op").toString();
            if (kind == "displayConfig") {
                display["config"] = op.value("config");
            } else if (kind == "displayPage") {
                QJsonArray pages = display.value("pages").toArray();
                const int i = op.value("index").toInt();
                if (i >= 0 && i < pages.size()) {
                    pages[i] = op.value("page");
                    display["pages"] = pages;
                }
            }
        }
    };
    if (!display.isEmpty()) {
        if (m_inFlight && m_currentGeneration == m_generation) overlay(m_current);
        for (const Job &j : m_queue) overlay(j);
        obj["display"] = display;
    }
    if (state != m_displayState) {
        m_displayState = state;
        emit displayStateChanged();
    }
    const QVariantMap aux { { "state", obj.take("auxState").toVariant() }, { "level", obj.take("auxLevel").toVariant() } };
    if (aux != m_auxLive) {
        m_auxLive = aux;
        emit auxLiveChanged();
    }
    const QVariantMap runs = obj.take("runs").toObject().toVariantMap();
    if (runs != m_runs) {
        m_runs = runs;
        emit runsChanged();
    }
    const QByteArray snapshot = QJsonDocument(obj).toJson(QJsonDocument::Compact);
    if (snapshot == m_snapshot) return;
    m_snapshot = snapshot;
    m_model = obj.toVariantMap();
    m_revision++;
    emit changed();
}

QVariantMap CsController::call(const QByteArray &json, int replySize) {
    QByteArray buf(replySize, '\0');
    uint32_t needed = dspi_cs_apply(m_bridge->core(), json.constData(), buf.data(), uint32_t(buf.size()));
    if (needed > uint32_t(buf.size())) return { { "ok", false }, { "error", "Reply too long." } };
    buf.truncate(int(qMax<uint32_t>(1, needed) - 1));
    return QJsonDocument::fromJson(buf).object().toVariantMap();
}

static int statusOf(const QVariantMap &r) {
    if (r.contains("status")) return r.value("status").toInt();
    return r.value("ok").toBool() ? 0 : 0xFF;
}

void CsController::apply(const QVariantMap &op, const QJSValue &callback) {
    applySequence({ op }, callback);
}

void CsController::applySequence(const QVariantList &ops, const QJSValue &callback) {
    if (ops.isEmpty()) return;
    Job job;
    job.ops = ops;
    job.callback = callback;
    enqueue(job);
}

void CsController::sendOnly(const QVariantMap &op) {
    Job job;
    job.ops = { op };
    job.quiet = true;
    enqueue(job);
}

// A kind already waiting its turn (not the one running)
bool CsController::queued(const QString &kind) const {
    for (const Job &j : m_queue)
        if (j.ops.size() == 1 && j.ops.first().toMap().value("op").toString() == kind) return true;
    return m_inFlight && m_currentGeneration == m_generation && m_current.ops.size() == 1
        && m_current.ops.first().toMap().value("op").toString() == kind;
}

void CsController::enqueue(Job job) {
    if (m_shutDown) return;
    // Nothing goes to the device while a backup or restore drives it, or
    // with no board
    if (!m_bridge->connected() || m_bridge->deviceFlowRunning()) {
        deliver(job.callback, { { "ok", false }, { "status", m_bridge->connected() ? 0x1B : 0xFF } });
        return;
    }
    // Latest wins for live edits: a display config, one display page, one
    // aux level (macOS `queueDisplayCfg` / `queueDisplayPage`)
    if (job.ops.size() == 1) {
        const QVariantMap op = job.ops.first().toMap();
        const QString kind = op.value("op").toString();
        if (kind == "displayConfig" || kind == "displayPage" || kind == "auxLevel") {
            for (Job &j : m_queue) {
                if (j.ops.size() != 1) continue;
                const QVariantMap o = j.ops.first().toMap();
                if (o.value("op").toString() == kind && o.value("index") == op.value("index")) {
                    j.ops = job.ops;
                    j.quiet = job.quiet;
                    if (job.callback.isCallable() || !j.callback.isCallable()) j.callback = job.callback;
                    showDisplayEdits();
                    return;
                }
            }
        }
    }
    m_queue.append(job);
    pump();
    showDisplayEdits();
}

static bool isDisplayEdit(const QVariantMap &op) {
    const QString kind = op.value("op").toString();
    return kind == "displayConfig" || kind == "displayPage";
}

// The pages show a display edit at once: the next one builds on it, before
// the device has answered
void CsController::showDisplayEdits() {
    for (const Job &j : m_queue)
        if (j.ops.size() == 1 && isDisplayEdit(j.ops.first().toMap())) { reload(); return; }
    if (m_inFlight && m_current.ops.size() == 1 && isDisplayEdit(m_current.ops.first().toMap())) reload();
}

// What Undo goes back over; the rest reads, or switches an output
static bool isEdit(const QVariantMap &op) {
    static const QStringList kinds { "binding", "name", "ir", "macro", "automation", "displayConfig", "displayPage" };
    return kinds.contains(op.value("op").toString());
}

// The next queued job, on a pool worker: the core's lock is taken only to
// copy the state in and out (dspi_cs_apply)
void CsController::pump() {
    if (m_inFlight || m_queue.isEmpty() || m_shutDown) return;
    m_current = m_queue.takeFirst();
    for (const QVariant &v : m_current.ops)
        if (isEdit(v.toMap())) { emit aboutToEdit(); break; }
    m_inFlight = true;
    emit busyChanged();
    QList<QByteArray> ops;
    for (const QVariant &v : m_current.ops)
        ops.append(QJsonDocument(QJsonObject::fromVariantMap(v.toMap())).toJson(QJsonDocument::Compact));
    FfiCore *core = m_bridge->core();
    const quint64 generation = m_generation;
    m_currentGeneration = generation;
    QPointer<CsController> self(this);
    QThreadPool::globalInstance()->start([self, core, ops, generation]() {
        QVariantList results;
        for (const QByteArray &json : ops) {
            QByteArray buf(4096, '\0');
            uint32_t needed = dspi_cs_apply(core, json.constData(), buf.data(), uint32_t(buf.size()));
            QVariantMap r;
            if (needed > uint32_t(buf.size())) {
                r = { { "ok", false }, { "error", "Reply too long." } };
            } else {
                buf.truncate(int(qMax<uint32_t>(1, needed) - 1));
                r = QJsonDocument::fromJson(buf).object().toVariantMap();
            }
            results.append(r);
            if (statusOf(r) != 0) break;
        }
        // The controller outlives the pool's work: main() waits for the
        // pool before it unwinds
        QMetaObject::invokeMethod(self.data(), [self, generation, results]() {
            if (self) self->finishJob(generation, results);
        }, Qt::QueuedConnection);
    });
}

void CsController::finishJob(quint64 generation, const QVariantList &results) {
    m_inFlight = false;
    const Job job = m_current;
    m_current = Job();
    if (generation != m_generation || m_shutDown) {
        pump();
        if (!m_inFlight) emit busyChanged();
        return;
    }
    if (!job.quiet) reload();
    QVariantMap last;
    for (int i = 0; i < results.size(); i++) {
        const QVariantMap op = job.ops.value(i).toMap();
        const QVariantMap r = results.at(i).toMap();
        last = r;
        const QString kind = op.value("op").toString();
        // A binding change moves pins; forced, since a Control Surfaces busy
        // state is not part of the pin generation (macOS)
        if (kind == "binding")
            m_bridge->refreshPinMap(true);
        if (kind == "macroFire" && r.value("ok").toBool()) {
            m_runPolls = 0;
            m_runPoll.start();
        }
        if (kind == "autoStatus" && m_runPoll.isActive() && m_runs.value("running").toInt() == 0xFF)
            m_runPoll.stop();
        if (kind == "refresh") {
            if (job.follow) {
                // The pages follow what changed; edits in progress stay
            } else if (r.value("ok").toBool()) {
                emit reloaded();
            } else {
                // Trouble on the link rather than missing support: read
                // again on the next change
                m_serial.clear();
            }
        }
    }
    deliver(job.callback, last);
    pump();
    if (!m_inFlight) emit busyChanged();
}

void CsController::deliver(const QJSValue &callback, const QVariantMap &result) {
    if (!callback.isCallable() || !m_engine) return;
    QJSValue cb = callback;
    cb.call({ m_engine->toScriptValue(result) });
}

void CsController::onNotified(bool aux, bool learn, bool automation) {
    if (automation) readRuns();
    if (aux) reload();
    if (learn) {
        reload();
        const QVariantMap l = m_model.value("learn").toMap();
        if (!l.isEmpty())
            emit learnFinished(l.value("state").toInt(), l.value("protocol").toInt(), l.value("code").toDouble());
    }
}

QString CsController::statusMessage(int code) const {
    switch (code) {
    case 0x00: return QString();
    case 0x01: return "A pin is out of range, or an encoder's two pins are equal";
    case 0x02: return "A pin is already claimed by another peripheral or binding";
    case 0x11: return "Unsupported component type";
    case 0x12: return "Unsupported function";
    case 0x13: return "That action isn't allowed for this component and function";
    case 0x14: return "A value, step, range, or flag is out of bounds";
    case 0x15: return "A potentiometer must use an ADC-capable pin";
    case 0x10: return "Invalid slot";
    case 0x16: return "Still applying, please retry";
    case 0x17: return "The selected channel or band isn't valid for this function";
    case 0x18: return "That press gesture isn't allowed here";
    case 0x19: return "This PWM pin conflicts with another dimmable LED or output";
    case 0x1A: return "Another button already uses this GPIO and gesture";
    case 0x1B: return "The device was busy; please try again";
    case 0x1D: return "Another slot already holds the IR receiver (one per device)";
    case 0x1E: return "Add an IR receiver before learning a remote button";
    case 0x20: return "The automation or its number of actions isn't valid";
    case 0x21: return "An action of the automation isn't valid";
    case 0x22: return "Another slot already holds the display (one per device)";
    case 0x23: return "SDA and SCL must be an even/odd GPIO pair on the same I2C bus";
    case 0x24: return "That I2C bus belongs to the I2C control interface";
    case 0x25: return "That display page isn't valid";
    case 0x26: return "The target isn't an auxiliary output, or a level control needs a dimmable one";
    case 0x27: return "A trigger or condition isn't valid on this device";
    case 0x28: return "Not run: its conditions are not met right now";
    case 0xFE: return "One of its actions can only be used over USB. Connect the DSPi by USB and try again";
    default:   return "Failed to apply the change";
    }
}
