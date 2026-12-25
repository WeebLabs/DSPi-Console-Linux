#include "DeviceSaving.h"
#include "CsController.h"
#include "DSPiBridge.h"
#include "DeviceOperations.h"

#include <QJsonArray>
#include <QJsonDocument>
#include <QPointer>
#include <QThreadPool>

extern "C" {
#include "dspi_core.h"
}

DeviceSaving::DeviceSaving(DSPiBridge *bridge, CsController *controls, QObject *parent)
    : QObject(parent), m_bridge(bridge), m_controls(controls)
{
    // An edit the device refused leaves nothing to go back to
    m_dropTimer.setSingleShot(true);
    m_dropTimer.setInterval(2000);
    connect(&m_dropTimer, &QTimer::timeout, this, [this]() {
        if (m_undoing) return;
        // Its edits may not have landed yet
        if (!m_bridge->operation().isEmpty()) { m_dropTimer.start(); return; }
        dspi_history_drop_unchanged(m_bridge->core());
        refreshUndo();
    });
    // Direct: the steps are noted before the edits land
    connect(m_bridge, &DSPiBridge::aboutToEdit, this, &DeviceSaving::record);
    connect(m_controls, &CsController::aboutToEdit, this, [this]() { record(HISTORY_CONTROLS); });
    connect(m_controls, &CsController::busyChanged, this, &DeviceSaving::undoChanged);
    connect(m_bridge, &DSPiBridge::operationChanged, this, &DeviceSaving::undoChanged);
    connect(m_bridge, &DSPiBridge::savingChanged, this, &DeviceSaving::followDevice);
    connect(m_bridge, &DSPiBridge::stateChanged, this, &DeviceSaving::followDevice);
    connect(m_bridge, &DSPiBridge::statusChanged, this, [this]() {
        if (!m_bridge->connected()) m_greeted = false;
        emit undoChanged();
    });
    connect(m_bridge, &DSPiBridge::outputBlockSettled, this, &DeviceSaving::outputsSettled);
}

void DeviceSaving::shutdown()
{
    m_shutDown = true;
    m_dropTimer.stop();
}

// ── Saving ──

void DeviceSaving::saveNow()
{
    dspi_save_now(m_bridge->core());
}

void DeviceSaving::setPolicy(int mode, int seconds)
{
    record(HISTORY_DEVICE);
    dspi_set_save_policy(m_bridge->core(), uint8_t(qBound(0, mode, 1)), uint8_t(qBound(1, seconds, 60)));
    emit m_bridge->savingChanged();
}

void DeviceSaving::setStartupVolume(int mode, qreal db)
{
    record(HISTORY_DEVICE);
    dspi_set_startup_volume(m_bridge->core(), uint8_t(qBound(0, mode, 1)), float(db));
    emit m_bridge->stateChanged();
}

void DeviceSaving::resolveTemporary(bool keep)
{
    dspi_resolve_temporary(m_bridge->core(), keep);
}

// ── What a preset brings back ──

int DeviceSaving::recall() const
{
    return m_recallWanted >= 0 ? m_recallWanted : int(m_bridge->state()->preset_recall);
}

void DeviceSaving::setRecall(int bit, bool on)
{
    const int now = recall(), want = on ? now | bit : now & ~bit;
    if (want == now) return;
    m_recallWanted = want;
    emit recallChanged();
    sendRecall();
}

// One write at a time, the last choice wins. When the wiring changes hands
// the device needs 0.6 s and is read again
void DeviceSaving::sendRecall()
{
    if (m_recallSending || m_shutDown) return;
    m_recallSending = true;
    const int want = m_recallWanted;
    const bool wiring = (want ^ m_bridge->state()->preset_recall) & PRESET_RECALL_WIRING;
    m_bridge->operations()->run({ { "op", "presetRecall" }, { "recall", want } }, [this, want, wiring](const QJsonObject &) {
        m_recallSending = false;
        if (m_recallWanted != want && m_bridge->connected()) { sendRecall(); return; }
        m_recallWanted = -1;
        if (wiring) m_bridge->settingsWritten(); else emit m_bridge->stateChanged();
        emit recallChanged();
    });
}

void DeviceSaving::undoPreset(int kind, int slot, const QJSValue &done)
{
    m_bridge->operations()->run({ { "op", "undoPreset" }, { "kind", kind }, { "slot", slot } }, [this, done](const QJsonObject &r) {
        m_bridge->refreshAll();
        m_bridge->settingsWritten();
        m_bridge->answer(done, { r.value("status").toInt(UNDO_FAILED) });
    });
}

QString DeviceSaving::erase(int parts)
{
    char reason[160] = {};
    if (!dspi_erase_device(m_bridge->core(), uint8_t(parts), reason, sizeof reason))
        return reason[0] ? QString::fromUtf8(reason) : QStringLiteral("reason unknown");
    forgetUndo();
    m_bridge->showSuccess("Erased. The device is restarting.", 6);
    return QString();
}

// ── The main outputs ──

int DeviceSaving::setOutputsEnabled(bool on)
{
    record(HISTORY_WIRING);
    const int status = dspi_set_outputs_enabled(m_bridge->core(), on);
    m_bridge->settingsWritten();
    return status;
}

int DeviceSaving::setOutputCount(int count)
{
    record(HISTORY_WIRING);
    const int status = dspi_set_output_slot_count(m_bridge->core(), uint8_t(qBound(0, count, 255)));
    m_bridge->settingsWritten();
    return status;
}

QVariantList DeviceSaving::outputStartProblems(bool on, int count) const
{
    if (!m_bridge->connected()) return {};
    QByteArray buf(4096, '\0');
    const uint32_t needed = dspi_output_start_problems(m_bridge->core(), on, uint8_t(qBound(0, count, 255)), buf.data(), uint32_t(buf.size()));
    if (needed > uint32_t(buf.size())) return {};
    buf.truncate(int(qMax<uint32_t>(1, needed) - 1));
    return QJsonDocument::fromJson(buf).array().toVariantList();
}

QString DeviceSaving::outputRefusalText(int status, bool on, int count, bool enabling) const
{
    QByteArray buf(4096, '\0');
    dspi_output_refusal_text(m_bridge->core(), uint8_t(status), on, uint8_t(qBound(0, count, 255)), enabling, buf.data(), uint32_t(buf.size()));
    return QString::fromUtf8(buf.constData());
}

QVariantMap DeviceSaving::nothingPlays(int sampleRate) const
{
    char buf[256] = {};
    bool silent = false;
    if (m_bridge->connected())
        dspi_no_main_output_text(m_bridge->core(), uint32_t(qMax(0, sampleRate)), &silent, buf, sizeof buf);
    return { { "text", QString::fromUtf8(buf) }, { "silent", silent } };
}

// ── Undo ──

QString DeviceSaving::undoSubject() const
{
    switch (m_undoKind) {
    case HISTORY_WIRING: return "inputs, outputs and pins";
    case HISTORY_CONTROLS: return "controls";
    case HISTORY_DEVICE: return "device settings";
    default: return QString();
    }
}

// Controls share one status channel on the device, so undo waits for theirs
bool DeviceSaving::canUndo() const
{
    return hasUndo() && !m_undoing && !m_controls->busy() && m_bridge->connected() && !m_bridge->deviceFlowRunning()
           && m_bridge->operation().isEmpty();
}

void DeviceSaving::record(int kind)
{
    if (m_undoing) return;
    dspi_history_record(m_bridge->core(), uint8_t(kind));
    m_dropTimer.start();
    refreshUndo();
}

void DeviceSaving::refreshUndo()
{
    const int kind = dspi_history_last(m_bridge->core());
    if (kind == m_undoKind) return;
    m_undoKind = kind;
    emit undoChanged();
}

void DeviceSaving::forgetUndo()
{
    dspi_history_forget(m_bridge->core(), false);
    refreshUndo();
}

// The steps hold one board's values, and wiring steps those of the device or
// of one preset: an earlier value must not reach another owner. Also shows
// what the board has to say about itself once per connection.
void DeviceSaving::followDevice()
{
    if (m_undoing || !m_bridge->connected() || m_bridge->deviceFlowRunning()) return;
    if (m_bridge->selectedSerial() != m_serial) {
        if (!m_serial.isEmpty()) forgetUndo();
        m_serial = m_bridge->selectedSerial();
        m_greeted = false;
        m_wiringOwner = -2;
    }
    SavingState s = {};
    dspi_saving_get(m_bridge->core(), &s);
    if (!s.supported) return;
    const int owner = s.flags & SAVE_PRESET_WIRING ? int(m_bridge->state()->active_preset_slot) : -1;
    if (owner != m_wiringOwner) {
        if (m_wiringOwner != -2) {
            dspi_history_forget(m_bridge->core(), true);
            refreshUndo();
        }
        m_wiringOwner = owner;
    }
    if (m_greeted) return;
    m_greeted = true;
    // After whatever else connecting has to report
    QTimer::singleShot(0, this, [this, flags = s.flags]() {
        if (flags & SAVE_ROLLED_BACK)
            m_bridge->showNotice("The last settings change was undone because the device stopped working right after it", QString(), 20, 2);
        else if (flags & SAVE_LIST_REBUILT)
            m_bridge->showNotice("The device rebuilt its preset list. Check the preset names and the startup preset.", QString(), 20, 2);
    });
}

// The earlier values are written again
void DeviceSaving::undo()
{
    if (!canUndo() || m_shutDown) return;
    m_undoing = true;
    m_dropTimer.stop();
    emit undoChanged();
    m_bridge->operations()->run({ { "op", "undo" } }, [this](const QJsonObject &r) {
        // The pages start again from what the device holds
        if (r.value("kind").toInt(-1) == HISTORY_CONTROLS) m_controls->resync();
        QStringList problems;
        for (const QJsonValue &v : r.value("problems").toArray()) problems << v.toString();
        finishUndo(problems.join('\n'));
    });
}

void DeviceSaving::finishUndo(const QString &problems)
{
    m_undoing = false;
    m_undoKind = dspi_history_last(m_bridge->core());
    emit undoChanged();
    if (!m_bridge->connected()) return;
    m_bridge->settingsWritten();
    emit m_bridge->savingChanged();
    if (!problems.isEmpty()) m_bridge->showNotice("Undo could not put everything back", problems);
}
