#pragma once

#include <QElapsedTimer>
#include <QJsonObject>
#include <QObject>
#include <QString>
#include <QTimer>
#include <functional>
#include <vector>

struct FfiCore;
struct FfiJob;
class DSPiBridge;

// The operations that keep the device busy for a while (preset saves and
// loads, imports, pin moves, undo), one after the other in the order asked,
// each on a worker while the window goes on drawing. The core works on a copy
// (core/src/jobs.rs); its result replaces the state here, on the UI thread.
//
// While one runs the bridge holds notifications and its own polls of the
// state back, and controls that would conflict bind to `bridge.operation`.
class DeviceOperations : public QObject {
    Q_OBJECT
public:
    // The result; {gone: true} when the board left before or while it ran
    using Done = std::function<void(const QJsonObject &)>;

    explicit DeviceOperations(DSPiBridge *bridge);

    // `before` runs when its turn comes, just before the state is copied
    void run(const QJsonObject &op, Done done, std::function<void()> before = {});
    bool waiting(const QString &kind) const;   // queued, not running
    // The one running, or next: "" when idle
    QString current() const;
    bool running() const { return m_running; }
    // Longer than an operation over USB takes
    bool slow() const { return m_running && m_since.elapsed() > 2000; }
    double progress() const { return m_progress; }
    // Another device: what waits was asked for the last one
    void drop();
    // Quit: the one running ends, and what waits is done (a save asked for
    // just before closing the window is a save)
    void shutdown();
    // A backup or a load that held the queue back is over
    void resume() { pump(); }
    // Take a job's result over and free it
    static QJsonObject finish(FfiCore *core, FfiJob *job);

signals:
    void currentChanged();
    void progressChanged();

private:
    struct Operation {
        QJsonObject op;
        Done done;
        std::function<void()> before;
    };
    void pump();
    void send(FfiJob *job);
    void finished(FfiJob *job);
    void announce();

    DSPiBridge *m_bridge;
    std::vector<Operation> m_queue;
    Operation m_now;
    bool m_running = false;
    bool m_shutDown = false;
    QString m_announced;
    double m_progress = 0;
    FfiJob *m_job = nullptr;
    QTimer m_progressTimer;
    QElapsedTimer m_since;
};
