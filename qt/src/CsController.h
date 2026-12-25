#ifndef CSCONTROLLER_H
#define CSCONTROLLER_H

#include <QByteArray>
#include <QJSValue>
#include <QList>
#include <QObject>
#include <QTimer>
#include <QVariantMap>

class QJSEngine;

class DSPiBridge;

// Control Surfaces: the device's wired controls, IR remote, display, aux
// outputs and automations. The configuration is read once per
// device and kept by the core; every operation goes through apply() and the
// core re-reads what it changed. `model` is the core's snapshot (see
// core/src/cs.rs); `changed` is emitted only when it actually differs.
//
// Device operations run on a pool worker, one at a time in order, with the
// core's lock released (a full read is ~180 round trips: seconds over Wi-Fi
// or a hub; macOS does them off the main thread). A result reaches its
// callback on the GUI thread; a board change drops what is queued. Display
// edits (a wheel commits per detent) and aux level drags are coalesced,
// latest wins (macOS `queueDisplayCfg`).
class CsController : public QObject
{
    Q_OBJECT
    Q_PROPERTY(QVariantMap model READ model NOTIFY changed)
    Q_PROPERTY(bool supported READ supported NOTIFY changed)
    // What the firmware has, for showing pages (cheap to bind to, unlike `model`)
    Q_PROPERTY(bool loaded READ loaded NOTIFY changed)
    Q_PROPERTY(bool hasAutomations READ hasAutomations NOTIFY changed)
    Q_PROPERTY(bool hasAux READ hasAux NOTIFY changed)
    // Bumped on every model change: a dependency token for bindings that
    // only need to re-run (reading `model` converts the whole map)
    Q_PROPERTY(int revision READ revision NOTIFY changed)
    // The display's live state (link, page on screen, I2C errors): polled
    // while its card is open, so kept apart from `model`
    Q_PROPERTY(QVariantMap displayState READ displayState NOTIFY displayStateChanged)
    // Aux outputs' live switch and level ({state: [16], level: [16] in 8.8 %}),
    // which a control on the device can move continuously
    Q_PROPERTY(QVariantMap auxLive READ auxLive NOTIFY auxLiveChanged)
    // What the automations are doing: {armed, running (0xFF none), step,
    // pending and tripped masks, macroStatus, triggerStatus, runs (counts)}.
    // Polled, so kept apart from `model` too
    Q_PROPERTY(QVariantMap runs READ runs NOTIFY runsChanged)
    // The Automations page shows an enabled trigger: poll `runs` once a second
    Q_PROPERTY(bool watchRuns READ watchRuns WRITE setWatchRuns NOTIFY watchRunsChanged)
    // A display card is open: poll the panel's state once a second
    Q_PROPERTY(bool watchDisplay READ watchDisplay WRITE setWatchDisplay NOTIFY watchDisplayChanged)
    // The noun catalogue (core/src/cs/catalog.rs): names, picker families,
    // fixed enum labels, the Bluetooth nouns and the text scroll choices.
    // Static, read once.
    Q_PROPERTY(QVariantMap catalog READ catalog CONSTANT)
    // Whether the Bluetooth nouns may be offered. True follows the device's
    // noun descriptors alone, as macOS does: a build without the radio
    // describes them with no actions, so the pickers leave them out. The
    // radio presence check (RADIO.PRESENCE) sets it false on a radio build
    // whose board has no radio.
    Q_PROPERTY(bool bluetoothAvailable READ bluetoothAvailable WRITE setBluetoothAvailable NOTIFY bluetoothAvailableChanged)

public:
    explicit CsController(DSPiBridge *bridge, QObject *parent = nullptr);

    QVariantMap model() const { return m_model; }
    QVariantMap displayState() const { return m_displayState; }
    QVariantMap auxLive() const { return m_auxLive; }
    QVariantMap runs() const { return m_runs; }
    bool supported() const { return m_model.value("supported").toBool(); }
    bool loaded() const { return !m_model.isEmpty(); }
    bool hasAutomations() const { return supported() && m_model.value("maxMacros").toInt() > 0; }
    bool hasAux() const { return supported() && m_model.value("types").toList().size() > 10; }
    int revision() const { return m_revision; }
    bool watchDisplay() const { return m_displayPoll.isActive(); }
    void setWatchDisplay(bool on);
    bool watchRuns() const { return m_runsPoll.isActive(); }
    void setWatchRuns(bool on);
    QVariantMap catalog() const { return m_catalog; }
    bool bluetoothAvailable() const { return m_bluetoothAvailable; }
    void setBluetoothAvailable(bool on);

    // One operation ({op, index, ...}), queued; `callback(result)` gets
    // {ok, status, error, ...} once it has run and the model is updated
    Q_INVOKABLE void apply(const QVariantMap &op, const QJSValue &callback = QJSValue());
    // Several in order, stopping at the first that fails; the callback gets
    // the last result run
    Q_INVOKABLE void applySequence(const QVariantList &ops, const QJSValue &callback = QJSValue());
    // An aux level while its slider is dragged: sent, but the model and the
    // pages aren't refreshed until the release commits with apply()
    Q_INVOKABLE void sendOnly(const QVariantMap &op);
    Q_INVOKABLE void refresh();
    // Read again beside the pages' own edits, which stay
    Q_INVOKABLE void reread();
    // A device restore rewrote the configuration (the core re-read it): the
    // pages drop their drafts
    void resync();
    // For the callbacks' results; set once the engine exists
    void setEngine(QJSEngine *engine) { m_engine = engine; }
    // Quit: nothing queued runs, and no callback outlives the engine
    void shutdown();
    // Whether an operation is queued or running
    bool busy() const { return m_inFlight || !m_queue.isEmpty(); }

    // A PIN_CONFIG_* / CS status code as the macOS Console words it ("" = done)
    Q_INVOKABLE QString statusMessage(int code) const;

signals:
    void changed();
    void busyChanged();
    // An edit is about to be sent: undo notes what the device holds first
    void aboutToEdit();
    void watchDisplayChanged();
    void displayStateChanged();
    void auxLiveChanged();
    void runsChanged();
    void watchRunsChanged();
    void bluetoothAvailableChanged();
    // IR learning ended: state 2 = captured, 3 = timed out
    void learnFinished(int state, int protocol, double code);
    // The configuration was read afresh, or another device came: pages drop
    // their drafts
    void reloaded();

private:
    struct Job {
        QVariantList ops;
        QJSValue callback;
        bool quiet = false;     // sendOnly: the model is not refreshed
        bool follow = false;    // reread: the pages keep their drafts
    };
    void onDeviceChanged();
    void onNotified(bool aux, bool learn, bool automation);
    void readRuns();
    QVariantMap call(const QByteArray &json, int replySize = 4096);
    void reload();
    void enqueue(Job job);
    void pump();
    void finishJob(quint64 generation, const QVariantList &results);
    void deliver(const QJSValue &callback, const QVariantMap &result);
    bool queued(const QString &kind) const;
    void showDisplayEdits();

    DSPiBridge *m_bridge;
    QString m_serial;
    QVariantMap m_model;
    QByteArray m_snapshot;          // the model's JSON, to skip no-op updates
    QVariantMap m_displayState;
    QVariantMap m_auxLive;
    QVariantMap m_runs;
    QVariantMap m_catalog;
    bool m_bluetoothAvailable = true;
    QTimer m_displayPoll;
    QTimer m_runsPoll;
    QTimer m_runPoll;                // follows a run started here
    int m_runPolls = 0;
    int m_revision = 0;
    QJSEngine *m_engine = nullptr;
    QList<Job> m_queue;
    Job m_current;
    bool m_inFlight = false;
    bool m_shutDown = false;
    quint64 m_generation = 0;       // moves on with the board
    quint64 m_currentGeneration = 0; // the running job's
};

#endif // CSCONTROLLER_H
