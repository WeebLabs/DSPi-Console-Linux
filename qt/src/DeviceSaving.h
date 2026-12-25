#ifndef DEVICESAVING_H
#define DEVICESAVING_H

#include <QJSValue>
#include <QObject>
#include <QString>
#include <QTimer>
#include <QVariantList>

class CsController;
class DSPiBridge;

// What the user can do about how the device stores its settings: save now,
// when it saves by itself, keep or discard temporary changes, what a preset
// brings back, the main outputs' switch and count, erasing, and undo for the
// Settings window. The state itself is `bridge.saving` and
// `bridge.hardware`; nothing here signals more often than a click.
class DeviceSaving : public QObject
{
    Q_OBJECT
    // Undo in Settings (macOS SettingsHistory): there is a step to go back to
    Q_PROPERTY(bool hasUndo READ hasUndo NOTIFY undoChanged)
    Q_PROPERTY(bool canUndo READ canUndo NOTIFY undoChanged)
    Q_PROPERTY(bool undoing READ undoing NOTIFY undoChanged)
    // "inputs, outputs and pins", "controls" or "device settings"
    Q_PROPERTY(QString undoSubject READ undoSubject NOTIFY undoChanged)
    // What the active preset brings back besides its sound (PRESET_RECALL_*),
    // the last choice at once
    Q_PROPERTY(int recall READ recall NOTIFY recallChanged)

public:
    DeviceSaving(DSPiBridge *bridge, CsController *controls, QObject *parent = nullptr);

    bool hasUndo() const { return m_undoKind >= 0; }
    bool canUndo() const;
    bool undoing() const { return m_undoing; }
    QString undoSubject() const;
    int recall() const;

    Q_INVOKABLE void saveNow();
    // SAVE_POLICY_*: 0 after `seconds`, 1 when the audio stops
    Q_INVOKABLE void setPolicy(int mode, int seconds);
    // The master volume at power on: mode 0 the last used, 1 `db`
    Q_INVOKABLE void setStartupVolume(int mode, qreal db);
    // Store what a control or an automation changed, or go back
    Q_INVOKABLE void resolveTemporary(bool keep);
    // One PRESET_RECALL_* bit
    Q_INVOKABLE void setRecall(int bit, bool on);

    // Take back the last preset save or clear, as offered. done(UNDO_*)
    Q_INVOKABLE void undoPreset(int kind, int slot, const QJSValue &done = QJSValue());
    // ERASE_* bits; the device restarts. The reason when it refused, else empty
    Q_INVOKABLE QString erase(int parts);

    // The main outputs. PIN_CONFIG_* status; an accepted change is made a
    // moment later (`outputsSettled`)
    Q_INVOKABLE int setOutputsEnabled(bool on);
    Q_INVOKABLE int setOutputCount(int count);
    // Why running `count` outputs would be refused: [{slot, text, named}]
    Q_INVOKABLE QVariantList outputStartProblems(bool on, int count) const;
    // The message for a refused change, naming pins and their holders
    Q_INVOKABLE QString outputRefusalText(int status, bool on, int count, bool enabling) const;
    // {text, silent}: why nothing plays while the main outputs are off
    Q_INVOKABLE QVariantMap nothingPlays(int sampleRate) const;

    Q_INVOKABLE void undo();
    // A restore or an erase replaced everything the steps describe
    Q_INVOKABLE void forgetUndo();
    // Quit: nothing outlives the core
    void shutdown();

signals:
    void undoChanged();
    void recallChanged();
    // An accepted switch or count change runs now, or never came
    void outputsSettled(bool landed);

private:
    void record(int kind);
    void refreshUndo();
    void followDevice();
    void sendRecall();
    void finishUndo(const QString &problems);

    DSPiBridge *m_bridge;
    CsController *m_controls;
    QTimer m_dropTimer;
    int m_undoKind = -1;
    bool m_undoing = false;
    // Whose values the steps hold: the board, and the preset whose own
    // wiring is in use (-1: the device's)
    QString m_serial;
    int m_wiringOwner = -1;
    bool m_greeted = false;         // this connection's notices were shown
    int m_recallWanted = -1;
    bool m_recallSending = false;
    bool m_shutDown = false;
};

#endif // DEVICESAVING_H
