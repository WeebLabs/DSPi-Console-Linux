#include "BackupController.h"
#include "DSPiBridge.h"

#include <QCoreApplication>
#include <QDate>
#include <QDateTime>
#include <QFile>
#include <QFileInfo>
#include <QJsonDocument>
#include <QJsonObject>
#include <QSaveFile>
#include <functional>

// A core call that fills a buffer and returns the size it needs (0: none).
// The text can change between two calls while a run goes on, so the buffer
// has room to spare and is grown until the answer fits.
static QByteArray coreJson(const std::function<uint32_t(char *, uint32_t)> &call)
{
    QByteArray buf(64 * 1024, '\0');
    for (int attempt = 0; attempt < 4; attempt++) {
        const uint32_t needed = call(buf.data(), uint32_t(buf.size()));
        if (needed == 0) return {};
        if (needed <= uint32_t(buf.size())) {
            buf.truncate(int(needed) - 1);
            return buf;
        }
        buf.resize(int(needed) + 4096);
    }
    return {};
}

static QVariantMap jsonMap(const QByteArray &json)
{
    return QJsonDocument::fromJson(json).object().toVariantMap();
}

BackupController::BackupController(DSPiBridge *bridge, QObject *parent)
    : QObject(parent), m_bridge(bridge)
{
    // Progress only while a run goes on (the progress dialog shows it)
    m_poll.setInterval(100);
    connect(&m_poll, &QTimer::timeout, this, &BackupController::poll);
}

void BackupController::setDialogsOpen(bool open)
{
    if (m_dialogsOpen == open) return;
    m_dialogsOpen = open;
    emit runningChanged();
}

void BackupController::setRunning(bool running, const QString &kind)
{
    m_running = running;
    m_kind = kind;
    m_bridge->setDeviceFlowRunning(running);
    emit runningChanged();
}

QString BackupController::suggestedFileName() const
{
    QString label;
    if (m_bridge->deviceNameSupported() && !m_bridge->deviceName().trimmed().isEmpty()) {
        label = m_bridge->deviceName().trimmed();
    } else {
        const QString serial = m_bridge->selectedSerial().trimmed();
        if (!serial.isEmpty()) label = serial.length() > 8 ? serial.right(8) : serial;
    }
    const QString date = QDate::currentDate().toString("yyyy-MM-dd");
    QString name = label.isEmpty() ? QString("DSPi Backup %1").arg(date) : QString("DSPi Backup %1 %2").arg(label, date);

    // Characters a file name can't hold, and control characters, become spaces
    for (QChar &c : name) {
        if (c == '/' || c == '\\' || c == ':' || c == '*' || c == '?' || c == '"' || c == '<' || c == '>'
            || c == '|' || c.category() == QChar::Other_Control)
            c = ' ';
    }
    name = name.simplified();
    while (name.endsWith('.') || name.endsWith(' ')) name.chop(1);
    return name.isEmpty() ? QStringLiteral("DSPi Backup") : name;
}

bool BackupController::startBackup(const QUrl &file)
{
    if (m_running || !m_bridge->connected()) return false;
    const QByteArray version = QCoreApplication::applicationVersion().toUtf8();
    if (!dspi_backup_start_capture(m_bridge->core(), version.constData(), m_bridge->inputLinks())) return false;
    m_target = file;
    m_fraction = 0;
    m_status = QStringLiteral("Starting\u2026");
    m_cancelling = false;
    emit progressChanged();
    setRunning(true, QStringLiteral("backup"));
    m_poll.start();
    return true;
}

QVariantMap BackupController::inspect(const QUrl &file)
{
    m_restoreText.clear();
    QFile f(file.toLocalFile());
    if (!f.open(QIODevice::ReadOnly))
        return { { "ok", false }, { "error", "Failed to read file: " + f.errorString() } };
    const QByteArray text = f.readAll();
    QVariantMap m = jsonMap(coreJson([&](char *buf, uint32_t len) {
        return dspi_backup_inspect_json(m_bridge->core(), text.constData(), buf, len);
    }));
    if (!m.value("ok").toBool()) {
        m["error"] = "Failed to read file: " + m.value("message", "Not a valid device backup.").toString();
        return m;
    }
    m_restoreText = text;

    // "Backup of Living Room, RP2350, firmware 1.1.7 beta 3, 2026-12-10 14:02."
    const QVariantMap meta = m.value("meta").toMap();
    QStringList provenance;
    const QString name = meta.value("deviceName").toString().trimmed();
    const QString tail = m.value("serialTail").toString();
    if (!name.isEmpty()) provenance << name;
    else if (!tail.isEmpty()) provenance << QString("DSPi (%1)").arg(tail);
    const QString platform = meta.value("platform").toString().trimmed();
    if (!platform.isEmpty()) provenance << platform;
    const QString firmware = meta.value("firmwareVersion").toString().trimmed();
    if (!firmware.isEmpty()) provenance << "firmware " + firmware;
    QDateTime saved = QDateTime::fromString(meta.value("savedUtc").toString(), Qt::ISODateWithMs);
    if (!saved.isValid()) saved = QDateTime::fromString(meta.value("savedUtc").toString(), Qt::ISODate);
    if (saved.isValid() && saved.date().year() > 1) provenance << saved.toLocalTime().toString("yyyy-MM-dd HH:mm");
    m["provenance"] = provenance.isEmpty() ? QStringLiteral("A device backup.")
                                           : "Backup of " + provenance.join(", ") + ".";

    // A backup from newer firmware or another board still restores; say so
    // up front (only when both sides are known)
    QStringList reasons;
    if (m.value("firmwareNewer").toBool())
        reasons << QString("was made on firmware %1, newer than the %2 this device runs")
                       .arg(firmware, m.value("deviceFirmware").toString());
    if (m.value("platformDiffers").toBool())
        reasons << QString("came from an %1 board and this one is an %2").arg(platform, m.value("devicePlatform").toString());
    m["warning"] = reasons.isEmpty() ? QString()
                                     : "This backup " + reasons.join(", and ")
                                           + ". Settings the connected device does not have will be skipped and listed afterwards.";
    return m;
}

bool BackupController::startRestore(int options)
{
    if (m_running || !m_bridge->connected() || m_restoreText.isEmpty()) return false;
    if (!dspi_backup_start_restore(m_bridge->core(), m_restoreText.constData(), uint32_t(options))) return false;
    m_fraction = 0;
    m_status = QStringLiteral("Starting\u2026");
    m_cancelling = false;
    emit progressChanged();
    setRunning(true, QStringLiteral("restore"));
    m_poll.start();
    return true;
}

void BackupController::cancel()
{
    if (!m_running) return;
    dspi_backup_cancel(m_bridge->core());
    if (!m_cancelling) {
        m_cancelling = true;
        emit progressChanged();
    }
}

void BackupController::poll()
{
    const QVariantMap p = jsonMap(coreJson([&](char *buf, uint32_t len) {
        return dspi_backup_progress_json(m_bridge->core(), buf, len);
    }));
    const double fraction = p.value("fraction").toDouble();
    const QString status = p.value("status").toString();
    if (fraction != m_fraction || status != m_status) {
        m_fraction = fraction;
        m_status = status;
        emit progressChanged();
    }
    if (!dspi_backup_running(m_bridge->core())) finish();
}

void BackupController::finish()
{
    m_poll.stop();
    QVariantMap r = jsonMap(coreJson([&](char *buf, uint32_t len) {
        return dspi_backup_result_json(m_bridge->core(), buf, len);
    }));
    if (r.isEmpty())
        r = { { "kind", m_kind }, { "ok", false }, { "crashed", true }, { "message", "the run ended without a result" } };

    if (m_kind == QLatin1String("backup")) {
        // Only a finished backup is written: complete, or complete with the
        // device not put back as it was (still worth keeping)
        const QString document = r.value("document").toString();
        if (!document.isEmpty() && !m_target.isEmpty()) {
            QSaveFile f(m_target.toLocalFile());
            const QByteArray data = document.toUtf8();
            if (!f.open(QIODevice::WriteOnly) || f.write(data) != data.size() || !f.commit())
                r["writeError"] = f.errorString();
            else
                r["fileName"] = QFileInfo(m_target.toLocalFile()).fileName();
        }
        r.remove("document");
    }
    m_target.clear();
    m_restoreText.clear();
    // The input-pair links the restored documents carry (app state; Windows
    // sets them per applied document)
    if (m_kind == QLatin1String("restore") && r.contains("inputLinks") && !r.value("inputLinks").isNull())
        m_bridge->restoreInputLinks(uint8_t(r.value("inputLinks").toUInt()));
    // The device was walked through its presets or rewritten: show what it
    // holds now
    m_bridge->refreshAll();
    setRunning(false, m_kind);
    emit finished(r);
}

void BackupController::shutdown()
{
    m_poll.stop();
    dspi_backup_shutdown(m_bridge->core());
}
