#include "StatsController.h"
#include "DSPiBridge.h"

#include <QDateTime>
#include <QPainter>
#include <QPainterPath>
#ifdef Q_OS_MACOS
#include "MacSystemColors.h"
#endif
#include <algorithm>

namespace {
// The S/PDIF receiver's source, by its built-in name (macOS sourceString)
QString inputSourceName(int s) {
    switch (s) {
    case 1: return "S/PDIF 1";
    case 2: return "I2S";
    case 3: return "ADAT";
    case 4: return "S/PDIF 2";
    case 5: return "S/PDIF 3";
    case 6: return "S/PDIF 4";
    case 7: return "Bluetooth";
    default: return "USB";
    }
}

QString categoryName(quint8 c) {
    switch (c) {
    case 0x00: return "General";
    case 0x01: return "CD Player";
    case 0x02: return "DAT";
    case 0x03: return "DCC";
    case 0x04: return "MiniDisc";
    case 0x06: return "Synthesizer";
    case 0x08: return "Broadcast Receiver";
    case 0x09: return "Musical Instrument";
    case 0x0A: return "A/D Converter";
    case 0x0C: return "Mixer";
    case 0x0D: return "Rate Converter";
    case 0x0E: return "Sampler";
    case 0x0F: return "Digital Signal Processor";
    default: return QString("0x%1").arg(c, 2, 16, QChar('0')).toUpper().replace("0X", "0x");
    }
}

QString wordLengthName(quint8 b) {
    switch (b & 0x0F) {
    case 0x00: return "Not indicated";
    case 0x02: return "16-bit";
    case 0x04: return "20-bit";
    case 0x08: return "17-bit";
    case 0x0A: return "22-bit";
    case 0x0B: return "24-bit";
    default: return "-";
    }
}
}

StatsController::StatsController(DSPiBridge *bridge, QObject *parent)
    : QObject(parent), m_bridge(bridge), m_core(bridge->core())
{
    for (auto &h : m_history) h.fill(Absent);
    m_slow.setInterval(2000);
    m_fast.setInterval(60);
    connect(&m_slow, &QTimer::timeout, this, &StatsController::pollSlow);
    connect(&m_fast, &QTimer::timeout, this, &StatsController::pollFast);
    connect(m_bridge, &DSPiBridge::devicesChanged, this, &StatsController::onDeviceChanged);
    onDeviceChanged();
}

// Counts reconnections after the first connection this session
void StatsController::onDeviceChanged() {
    const bool usable = m_bridge->connected() && m_bridge->compat() == COMPAT_OK;
    const QString serial = usable ? m_bridge->selectedSerial() : QString();
    if (serial == m_serial) return;
    m_serial = serial;
    // Nothing carries over from the previous device
    m_haveStarvation = false;
    m_lgSupported = false;
    m_fillOnRing = false;
    m_lastEvent = m_previousEvent = 0;
    for (auto &h : m_history) h.fill(Absent);
    m_buffers.clear();
    emit buffersChanged();
    if (!serial.isEmpty()) {
        if (m_seenDevice) m_reconnects++;
        m_seenDevice = true;
    }
    updateTimers();
    if (m_watching) { pollSlow(); pollFast(); }
}

void StatsController::setWatching(bool w) {
    if (w == m_watching) return;
    m_watching = w;
    emit watchingChanged();
    // Starvations while the window was closed have no time: start counting again
    if (w) m_haveStarvation = false;
    updateTimers();
    if (w) { pollSlow(); pollFast(); }
}

void StatsController::updateTimers() {
    const bool on = m_watching && !m_serial.isEmpty();
    if (on) { if (!m_slow.isActive()) m_slow.start(); if (!m_fast.isActive()) m_fast.start(); }
    else { m_slow.stop(); m_fast.stop(); }
}

void StatsController::pollSlow() {
    QVariantMap m;
    if (m_serial.isEmpty()) {
        if (!m_info.isEmpty()) { m_info.clear(); emit infoChanged(); }
        return;
    }
    // Each telemetry struct read once, so the per-output starvation counts
    // and their total are one snapshot
    StatsSnapshot st {};
    const bool haveStats = dspi_fetch_stats(m_core, &st);
    if (haveStats && st.has_system) {
        m["clockMHz"] = st.clock_hz / 1e6;
        m["coreVolts"] = st.core_mv / 1000.0;
        m["sampleKHz"] = st.sample_rate / 1000.0;
        m["tempC"] = st.temperature_centi / 100.0;
    }
    m["usbRingOver"] = haveStats && st.has_usb ? QVariant(qulonglong(st.usb_ring_overruns)) : QVariant();
    m["spdifOver"] = haveStats ? QVariant(0ull) : QVariant();     // no longer counted by the firmware
    m["spdifUnder"] = haveStats && st.has_spdif_tx ? QVariant(qulonglong(st.spdif_underruns)) : QVariant();

    // S/PDIF DMA starvation: the delta since the last poll, and when
    if (haveStats && st.has_spdif_tx) {
        const uint32_t total = st.starvation_total;
        quint32 delta = 0;
        if (m_haveStarvation) delta = total >= m_starvationTotal ? total - m_starvationTotal : total;   // reset counts as new
        m_starvationTotal = total;
        m_haveStarvation = true;
        if (delta > 0) {
            m_previousEvent = m_lastEvent;
            m_lastEvent = QDateTime::currentMSecsSinceEpoch();
        }
        QVariantList per;
        for (int i = 0; i < 4; i++) per.append(qulonglong(st.starvation[i]));
        m["starvationTotal"] = qulonglong(total);
        m["starvationDelta"] = qulonglong(delta);
        m["starvationPer"] = per;
    }
    m["lastEventMs"] = m_lastEvent;

    // Output ring health, on firmware with the latency setting; a timed-out
    // read keeps what was shown rather than zeros
    RingHealth h {};
    switch (dspi_fetch_ring_health(m_core, &h)) {
    case 1:
        m_fillOnRing = true;
        m["ringHealth"] = QVariantMap{
            { "targetFrames", int(h.target_frames) }, { "targetUs", int(h.target_us) }, { "batchFrames", int(h.batch_frames) },
            { "underrunEpisodes", qulonglong(h.underrun_episodes) }, { "refusedBlocks", qulonglong(h.refused_blocks) },
            { "lowestFill", h.has_lowest_fill ? QVariant(qulonglong(h.lowest_fill)) : QVariant() },
            { "worstInputGapUs", qulonglong(h.worst_input_gap_us) }, { "worstUsbGapUs", qulonglong(h.worst_usb_gap_us) },
            { "overBudgetSteps", qulonglong(h.over_budget_steps) }, { "pwmLateWrites", qulonglong(h.pwm_late_writes) },
        };
        break;
    case 0:
        m_fillOnRing = false;
        break;
    default:
        if (m_info.contains("ringHealth")) m["ringHealth"] = m_info["ringHealth"];
    }
    m["previousEventMs"] = m_previousEvent;

    // S/PDIF receiver
    SpdifRxStatus rx {};
    if (dspi_fetch_spdif_rx_status(m_core, &rx)) {
        QVariantMap s;
        s["state"] = rx.state;
        s["source"] = inputSourceName(rx.input_source);
        s["locked"] = rx.state == 2;
        s["rateKHz"] = rx.state == 2 ? rx.sample_rate / 1000.0 : 0.0;
        s["lockCount"] = rx.lock_count;
        s["lossCount"] = rx.loss_count;
        s["parityErrors"] = qulonglong(rx.parity_errors);
        s["fifoPct"] = rx.fifo_fill_pct;
        s["libState"] = rx.lib_state;
        s["stableCallbacks"] = rx.stable_callbacks;
        s["lostCallbacks"] = rx.lost_callbacks;
        int index = rx.input_source == 1 ? 0 : (rx.input_source >= 4 && rx.input_source <= 6) ? rx.input_source - 3 : 0;
        quint8 pin = 0;
        if (dspi_fetch_spdif_rx_pin(m_core, quint8(index), &pin) && pin) s["pin"] = pin;
        quint8 cs[24];
        if (rx.state == 2 && dspi_fetch_spdif_rx_channel_status(m_core, cs)) {
            s["consumer"] = (cs[0] & 0x01) == 0;
            s["pcm"] = (cs[0] & 0x02) == 0;
            s["copyPermitted"] = (cs[0] & 0x04) != 0;
            s["category"] = categoryName(cs[1]);
            s["wordLength"] = wordLengthName(cs[4]);
        }
        // IEC 61937 bitstream (AC-3 / DTS), once a burst has been seen;
        // skipped where the build lacks the command (macOS StatsView)
        SpdifBitstreamStatus bs {};
        if (m_bridge->decode().value("supported").toBool() && dspi_fetch_bitstream_status(m_core, &bs)) {
            m_bridge->bitstreamFetched();
            if (bs.format != SPDIF_FORMAT_PCM || bs.muted || bs.burst_count > 0) {
                QVariantMap d = m_bridge->decode();
                QVariantMap b;
                b["badge"] = d.value("badge");
                b["dataType"] = bs.data_type;
                b["burstPeriod"] = bs.burst_period;
                b["burstCount"] = qulonglong(bs.burst_count);
                b["pcError"] = (bs.flags & SPDIF_BS_FLAG_PC_ERROR) != 0;
                b["decoding"] = (bs.flags & SPDIF_BS_FLAG_DECODE_ACTIVE) != 0;
                b["cpuPct"] = bs.decode_cpu_pct;
                b["lateBlocks"] = bs.late_blocks;
                s["bitstream"] = b;
            }
        }
        m["spdifRx"] = s;
    }

    // LG Sound Sync (shown once the device has answered)
    QVariantMap lg = m_bridge->fetchLgStatus();
    if (!lg.isEmpty()) m_lgSupported = true;
    if (m_lgSupported && !lg.isEmpty()) m["lg"] = lg;

    // ADAT bulk output (RP2350)
    if (m_bridge->platformName() == "RP2350") {
        QVariantMap adat = m_bridge->fetchAdatOutStatus();
        if (!adat.isEmpty()) m["adatOut"] = adat;
    }

    // I2S input as clock slave
    InputLockStatus i2s {};
    if (dspi_fetch_input_lock(m_core, 0, &i2s) && i2s.clock_mode == 1) {
        m["i2sSlave"] = QVariantMap{
            { "state", i2s.state }, { "detectedKHz", i2s.detected_rate / 1000.0 },
            { "measuredKHz", i2s.measured_hz / 1000.0 }, { "lockCount", i2s.lock_count }, { "lossCount", i2s.loss_count },
        };
    }

    if (m != m_info) { m_info = m; emit infoChanged(); }
}

void StatsController::pollFast() {
    if (m_serial.isEmpty()) {
        if (!m_buffers.isEmpty()) { m_buffers.clear(); emit buffersChanged(); }
        return;
    }
    BufferStats b {};
    if (!dspi_fetch_buffer_stats(m_core, &b)) return;
    // Percentages against the 512-frame ring rather than the wire's 768-frame scale
    if (m_fillOnRing) dspi_buffer_stats_to_ring(&b);

    // History: one sample per poll and series, newest at the end. Older
    // firmware's ring can pass its scale; pin the trace to the graph top
    for (int i = 0; i < SeriesCount; i++) {
        std::rotate(m_history[i].begin(), m_history[i].begin() + 1, m_history[i].end());
        m_history[i].back() = i < b.num_spdif ? float(qMin(100.0, dspi_buffer_precise_fill(&b.spdif[i]))) : Absent;
    }

    QVariantMap m;
    m["numSpdif"] = b.num_spdif;
    m["streaming"] = b.streaming;
    QVariantList rows;
    for (int i = 0; i < b.num_spdif; i++)
        rows.append(QVariantMap{ { "fill", dspi_buffer_precise_fill(&b.spdif[i]) }, { "min", b.spdif[i].min_pct }, { "max", b.spdif[i].max_pct } });
    m["spdif"] = rows;
    m_buffers = m;
    // Every sample moves the traces
    emit buffersChanged();
}

void StatsController::resetWatermarks() {
    if (!m_serial.isEmpty()) dspi_reset_buffer_stats(m_core);
    pollFast();
}

// ── BufferTraceItem ──

BufferTraceItem::BufferTraceItem(QQuickItem *parent) : QQuickPaintedItem(parent) {
    setAntialiasing(true);
    connect(this, &BufferTraceItem::changed, this, [this]() { update(); });
}

void BufferTraceItem::setController(QObject *c) {
    auto *s = qobject_cast<StatsController *>(c);
    if (s == m_stats) return;
    if (m_stats) disconnect(m_stats, nullptr, this, nullptr);
    m_stats = s;
    if (m_stats) connect(m_stats, &StatsController::buffersChanged, this, [this]() { if (isVisible()) update(); });
    update();
}

void BufferTraceItem::paint(QPainter *p) {
    if (!m_stats || width() < 4 || height() < 4) return;
    p->setRenderHint(QPainter::Antialiasing);
    const qreal w = width(), h = height();
    auto yFor = [h](qreal pct) { return h - qBound<qreal>(0, pct, 100) / 100.0 * h; };

    // Watermark band
    if (m_bandMax >= m_bandMin) {
        QColor band = m_color;
        band.setAlphaF(0.14);
        p->fillRect(QRectF(0, yFor(m_bandMax), w, yFor(m_bandMin) - yFor(m_bandMax)), band);
    }
    // 50 % guide
#ifdef Q_OS_MACOS
    // BufferTraceView: the 50% guide in separatorColor
    static const QColor separator = [] {
        const QVariant v = macSystemColors().value(QStringLiteral("separator"));
        return v.isValid() ? v.value<QColor>() : QColor::fromRgbF(1, 1, 1, 0.098);
    }();
    QPen guide(separator, 0.5, Qt::CustomDashLine);
#else
    QPen guide(QColor(255, 255, 255, 40), 0.5, Qt::CustomDashLine);
#endif
    guide.setDashPattern({ 4, 6 });
    p->setPen(guide);
    p->drawLine(QPointF(0, yFor(50)), QPointF(w, yFor(50)));

    // Trace, oldest on the left; absent samples lift the pen
    const auto &hist = m_stats->history(qBound(0, m_series, StatsController::SeriesCount - 1));
    const int n = StatsController::HistoryLength;
    QPainterPath path;
    bool pen = false;
    const qreal step = w / (n - 1);
    for (int i = 0; i < n; i++) {
        const float v = hist[i];
        if (v < 0) { pen = false; continue; }
        QPointF pt(i * step, yFor(v));
        if (!pen) { path.moveTo(pt); pen = true; }
        else path.lineTo(pt);
    }
    QPen line(m_color, 1.25, m_dashed ? Qt::CustomDashLine : Qt::SolidLine, Qt::FlatCap, Qt::RoundJoin);
    if (m_dashed) line.setDashPattern({ 2.4, 1.6 });
    p->setPen(line);
    p->setBrush(Qt::NoBrush);
    p->drawPath(path);
}
