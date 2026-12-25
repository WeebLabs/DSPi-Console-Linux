#ifndef CONFIGFILES_H
#define CONFIGFILES_H

#include <QJSValue>
#include <QObject>
#include <QUrl>
#include <QVariantMap>

class DSPiBridge;

// Device configuration files (.dspipreset, shared with the macOS and Windows
// Consoles) and filter text files (REW / AutoEQ compatible): reading and
// writing the files, and handing their text to the core. Results are maps
// for the QML dialogs: {ok, error, ...}.
class ConfigFiles : public QObject
{
    Q_OBJECT
public:
    explicit ConfigFiles(DSPiBridge *bridge, QObject *parent = nullptr);

    // {ok, error, message}
    Q_INVOKABLE QVariantMap exportConfiguration(const QUrl &file);
    // {ok, error, name, platform, firmware, saved, crossPlatform}
    Q_INVOKABLE QVariantMap inspectConfiguration(const QUrl &file);
    // Runs on a worker (`bridge.operation`); done({ok, error, lines, clean})
    Q_INVOKABLE void importConfiguration(const QUrl &file, bool volumes, bool hardware, const QJSValue &done = QJSValue());

    Q_INVOKABLE QVariantMap exportFilters(const QUrl &file);
    // {ok, error, kind ("native" / "rew"), channels: [{wire, label, bands, checked}], filters, preamp}
    Q_INVOKABLE QVariantMap inspectFilters(const QUrl &file);
    // The file last inspected, to the chosen channels (wire indices):
    // done({ok, error, lines})
    Q_INVOKABLE void importFilters(const QVariantList &wires, const QJSValue &done = QJSValue());

private:
    bool readFile(const QUrl &file, QByteArray &out, QString &error);
    bool writeFile(const QUrl &file, const QByteArray &data, QString &error);

    DSPiBridge *m_bridge;
    QByteArray m_filterText;     // the file the channel picker is showing
    QByteArray m_configText;     // the configuration being imported
};

#endif // CONFIGFILES_H
