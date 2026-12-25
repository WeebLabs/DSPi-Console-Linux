#ifndef STATSCONTROLLER_H
#define STATSCONTROLLER_H

#include <QObject>
#include <QTimer>
#include <QVariantMap>
#include <QQuickPaintedItem>
#include <QPointer>
#include <QColor>
#include <array>
#include <functional>

extern "C" {
#include "dspi_core.h"
}

class DSPiBridge;
struct StatsSlowRead;

// System Statistics: device counters every 2 s and buffer fill levels every
// 60 ms (with a 15 s history for the traces), polled only while the window
// is open. infoChanged and buffersChanged fire only when a value changed.
class StatsController : public QObject
{
    Q_OBJECT
    Q_PROPERTY(bool watching READ watching WRITE setWatching NOTIFY watchingChanged)
    Q_PROPERTY(QVariantMap info READ info NOTIFY infoChanged)
    Q_PROPERTY(QVariantMap buffers READ buffers NOTIFY buffersChanged)
    Q_PROPERTY(int reconnects READ reconnects NOTIFY infoChanged)

public:
    // Trace series: output slots 0-3
    enum { SeriesCount = 4, HistoryLength = 256 };
    static constexpr float Absent = -1.0f;

    explicit StatsController(DSPiBridge *bridge, QObject *parent = nullptr);

    bool watching() const { return m_watching; }
    void setWatching(bool w);
    QVariantMap info() const { return m_info; }
    QVariantMap buffers() const { return m_buffers; }
    int reconnects() const { return m_reconnects; }

    // Oldest first; Absent where the buffer wasn't running
    const std::array<float, HistoryLength> &history(int series) const { return m_history[series]; }

    Q_INVOKABLE void resetWatermarks();
    // RADIO.VBAN_STATUS SET 1
    Q_INVOKABLE void clearVbanCounters();

signals:
    void watchingChanged();
    void infoChanged();
    void buffersChanged();

private:
    void pollSlow();
    void pollFast();
    static StatsSlowRead readSlow(FfiCore *core, bool decode, bool rp2350, int source);
    void applySlow(const StatsSlowRead &r);
    void applyFast(const BufferStats &b);
    // The reads run on a worker, one of each kind at a time, each a second at
    // most, and are dropped if the board changed meanwhile
    void command(std::function<void()> send, std::function<void()> then);
    void updateTimers();
    void onDeviceChanged();
    bool m_slowInFlight = false, m_fastInFlight = false;
    quint64 m_generation = 0;

    DSPiBridge *m_bridge;
    FfiCore *m_core;
    bool m_watching = false;
    QTimer m_slow, m_fast;
    QVariantMap m_info, m_buffers;
    std::array<std::array<float, HistoryLength>, SeriesCount> m_history;   // fill %, oldest first

    // Starvation baseline and event times (host clock, ms since epoch)
    bool m_haveStarvation = false;
    quint32 m_starvationTotal = 0;
    qint64 m_lastEvent = 0, m_previousEvent = 0;
    bool m_lgSupported = false;
    // Buffer fill shown against the 512-frame ring: set with the ring
    // health read, the feature gate for that ring size (macOS fillOnRingScale)
    bool m_fillOnRing = false;

    QString m_serial;
    bool m_seenDevice = false;
    int m_reconnects = 0;
};

// One buffer's fill over the last 15 s: the watermark band, a 50 % guide
// and the trace, oldest on the left.
class BufferTraceItem : public QQuickPaintedItem
{
    Q_OBJECT
    Q_PROPERTY(QObject *controller READ controller WRITE setController)
    Q_PROPERTY(int series MEMBER m_series NOTIFY changed)
    Q_PROPERTY(QColor color MEMBER m_color NOTIFY changed)
    Q_PROPERTY(bool dashed MEMBER m_dashed NOTIFY changed)
    Q_PROPERTY(int bandMin MEMBER m_bandMin NOTIFY changed)
    Q_PROPERTY(int bandMax MEMBER m_bandMax NOTIFY changed)

public:
    explicit BufferTraceItem(QQuickItem *parent = nullptr);
    QObject *controller() const { return m_stats; }
    void setController(QObject *c);
    void paint(QPainter *p) override;

signals:
    void changed();

private:
    QPointer<StatsController> m_stats;
    int m_series = 0;
    QColor m_color = Qt::white;
    bool m_dashed = false;
    int m_bandMin = 100, m_bandMax = 0;
};

#endif // STATSCONTROLLER_H
