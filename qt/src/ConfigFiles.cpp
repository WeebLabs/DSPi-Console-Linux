#include "ConfigFiles.h"
#include "DSPiBridge.h"
#include "DeviceOperations.h"

#include <QCoreApplication>
#include <QDateTime>
#include <QFile>
#include <QFileInfo>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QSaveFile>
#include <functional>

// Call a core function that fills a text buffer and returns the size it
// needs, growing the buffer once if the first one was too small
static QByteArray coreText(const std::function<uint32_t(char *, uint32_t)> &call) {
    QByteArray buf(64 * 1024, '\0');
    uint32_t needed = call(buf.data(), uint32_t(buf.size()));
    if (needed > uint32_t(buf.size())) {
        buf.resize(int(needed));
        needed = call(buf.data(), uint32_t(buf.size()));
    }
    buf.truncate(int(qMax<uint32_t>(1, needed) - 1));
    return buf;
}

static QVariantMap jsonMap(const QByteArray &json) {
    return QJsonDocument::fromJson(json).object().toVariantMap();
}

ConfigFiles::ConfigFiles(DSPiBridge *bridge, QObject *parent) : QObject(parent), m_bridge(bridge) {}

bool ConfigFiles::readFile(const QUrl &file, QByteArray &out, QString &error) {
    QFile f(file.toLocalFile());
    if (!f.open(QIODevice::ReadOnly)) {
        error = "The file could not be opened: " + f.errorString() + ".";
        return false;
    }
    out = f.readAll();
    return true;
}

bool ConfigFiles::writeFile(const QUrl &file, const QByteArray &data, QString &error) {
    QSaveFile f(file.toLocalFile());
    if (!f.open(QIODevice::WriteOnly) || f.write(data) != data.size() || !f.commit()) {
        error = "The file could not be written: " + f.errorString() + ".";
        return false;
    }
    return true;
}

// ── Device configuration ──

QVariantMap ConfigFiles::exportConfiguration(const QUrl &file) {
    if (!m_bridge->connected()) return { { "ok", false }, { "error", "No device connected." } };
    const QByteArray name = QFileInfo(file.toLocalFile()).completeBaseName().toUtf8();
    const QByteArray version = QCoreApplication::applicationVersion().toUtf8();
    QByteArray text = coreText([&](char *buf, uint32_t len) {
        return dspi_config_export(m_bridge->core(), name.constData(), version.constData(), buf, len);
    });
    QString error;
    if (!writeFile(file, text, error)) return { { "ok", false }, { "error", error } };

    // What went into it
    const QJsonObject doc = QJsonDocument::fromJson(text).object();
    int channels = 0, bands = 0, xover = 0, points = 0;
    for (const QJsonValue &c : doc["channels"].toArray()) {
        channels++;
        for (const QJsonValue &b : c["eq"].toArray()) bands += b["type"].toInt() != 0;
        for (const QJsonValue &b : c["crossover"].toArray()) xover += b["type"].toInt() != 0;
    }
    for (const QJsonValue &x : doc["matrix"].toArray()) points += x["enabled"].toBool();
    return { { "ok", true },
             { "message", QString("%1 channels, %2 active EQ bands, %3 crossover bands, %4 crosspoints.")
                              .arg(channels).arg(bands).arg(xover).arg(points) } };
}

QVariantMap ConfigFiles::inspectConfiguration(const QUrl &file) {
    QString error;
    if (!readFile(file, m_configText, error)) return { { "ok", false }, { "error", error } };
    QVariantMap m = jsonMap(coreText([&](char *buf, uint32_t len) {
        return dspi_config_inspect(m_configText.constData(), buf, len);
    }));
    if (!m.value("ok").toBool()) return m;
    QDateTime saved = QDateTime::fromString(m.value("savedUtc").toString(), Qt::ISODateWithMs);
    if (!saved.isValid()) saved = QDateTime::fromString(m.value("savedUtc").toString(), Qt::ISODate);
    m["saved"] = saved.isValid() ? saved.toLocalTime().toString("yyyy-MM-dd HH:mm") : QString();
    const QString platform = m.value("platform").toString();
    m["crossPlatform"] = !platform.isEmpty() && platform != m_bridge->platformName();
    return m;
}

// The device left before or during the import
static QVariantMap importResult(const QJsonObject &r) {
    if (r.contains("ok") && !r.contains("gone")) return r.toVariantMap();
    return { { "ok", false }, { "error", "The device was disconnected before the import finished." } };
}

void ConfigFiles::importConfiguration(const QUrl &file, bool volumes, bool hardware, const QJSValue &done) {
    QString error;
    if (!m_bridge->connected()) error = "No device connected.";
    else if (m_configText.isEmpty()) readFile(file, m_configText, error);
    if (!error.isEmpty()) {
        m_bridge->answer(done, { m_bridge->scriptValue({ { "ok", false }, { "error", error } }) });
        return;
    }
    const QJsonObject op { { "op", "importConfig" }, { "text", QString::fromUtf8(m_configText) },
                           { "options", (volumes ? 1 : 0) | (hardware ? 2 : 0) } };
    m_configText.clear();
    m_bridge->operations()->run(op, [this, done](const QJsonObject &r) {
        m_bridge->refreshAll();
        m_bridge->settingsWritten();
        m_bridge->answer(done, { m_bridge->scriptValue(importResult(r)) });
    }, [this, hardware]() {
        // One step back for the settings a file carries
        if (hardware) { emit m_bridge->aboutToEdit(HISTORY_DEVICE); emit m_bridge->aboutToEdit(HISTORY_WIRING); }
    });
}

// ── Filter files ──

QVariantMap ConfigFiles::exportFilters(const QUrl &file) {
    if (!m_bridge->connected()) return { { "ok", false }, { "error", "No device connected." } };
    const uint8_t inputs = uint8_t(m_bridge->liveInputCount());
    QByteArray text = coreText([&](char *buf, uint32_t len) {
        return dspi_filters_export(m_bridge->core(), inputs, buf, len);
    });
    QString error;
    if (!writeFile(file, text, error)) return { { "ok", false }, { "error", error } };
    return { { "ok", true } };
}

QVariantMap ConfigFiles::inspectFilters(const QUrl &file) {
    QString error;
    if (!readFile(file, m_filterText, error)) return { { "ok", false }, { "error", error } };
    const uint8_t inputs = uint8_t(m_bridge->liveInputCount());
    QVariantMap m = jsonMap(coreText([&](char *buf, uint32_t len) {
        return dspi_filters_inspect(m_bridge->core(), m_filterText.constData(), inputs, buf, len);
    }));
    m["ok"] = !m.value("channels").toList().isEmpty();
    if (!m["ok"].toBool())
        m["error"] = "No filters this device can use were found in the file.";
    return m;
}

void ConfigFiles::importFilters(const QVariantList &wires, const QJSValue &done) {
    if (!m_bridge->connected()) {
        m_bridge->answer(done, { m_bridge->scriptValue({ { "ok", false }, { "error", "No device connected." } }) });
        return;
    }
    QJsonArray chosen;
    for (const QVariant &w : wires) chosen.append(w.toInt());
    m_bridge->operations()->run({ { "op", "importFilters" }, { "text", QString::fromUtf8(m_filterText) }, { "wires", chosen } },
                                [this, done](const QJsonObject &r) {
        m_bridge->refreshAll();
        m_bridge->answer(done, { m_bridge->scriptValue(importResult(r)) });
    });
}
