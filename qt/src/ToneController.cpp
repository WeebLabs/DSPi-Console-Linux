#include "ToneController.h"

#include <QVector>
#include <algorithm>

#include "DSPiBridge.h"

ToneController::ToneController(DSPiBridge *bridge, QObject *parent) : QObject(parent), m_bridge(bridge)
{
    connect(bridge, &DSPiBridge::stateChanged, this, &ToneController::refresh);
    connect(bridge, &DSPiBridge::statusChanged, this, [this]() { if (!m_bridge->connected()) refresh(); });
    refresh();
}

// Takes the core's values, and says so only when one moved
void ToneController::refresh()
{
    Values v;
    if (m_bridge->connected()) {
        const DspState *s = dspi_get_state(m_bridge->core());
        v.enabled = s->tone_enabled;
        v.mode = s->tone_mode;
        v.mask = s->tone_output_mask;
        v.knobs[TONE_KNOB_BASS] = s->tone_bass_db;
        v.knobs[TONE_KNOB_TREBLE] = s->tone_treble_db;
        v.knobs[TONE_KNOB_TILT] = s->tone_tilt_db;
    }
    if (v.enabled == m_now.enabled && v.mode == m_now.mode && v.mask == m_now.mask
        && std::equal(v.knobs, v.knobs + 3, m_now.knobs)) return;
    m_now = v;
    emit changed();
}

void ToneController::setEnabled(bool on)
{
    dspi_set_tone_enabled(m_bridge->core(), on);
    refresh();
}

void ToneController::setMode(int mode)
{
    if (mode < TONE_MODE_STANDARD || mode > TONE_MODE_QUAD34) return;
    dspi_set_tone_mode(m_bridge->core(), uint8_t(mode));
    refresh();
}

void ToneController::setOutputMask(int mask)
{
    dspi_set_tone_mask(m_bridge->core(), uint16_t(mask));
    refresh();
}

void ToneController::setKnob(int knob, qreal db, bool sendOnly)
{
    if (knob < TONE_KNOB_BASS || knob > TONE_KNOB_TILT) return;
    dspi_set_tone_knob(m_bridge->core(), uint8_t(knob), float(db));
    if (!sendOnly) refresh();
}

QVariantMap ToneController::curve(int mode, qreal bass, qreal treble, qreal tilt, int sampleRate, int count) const
{
    QVector<double> db(qBound(2, count, 1000));
    const double level = dspi_tone_curve(uint8_t(mode), float(bass), float(treble), float(tilt), sampleRate,
                                         db.data(), uint32_t(db.size()));
    QVariantList points;
    points.reserve(db.size());
    for (double v : qAsConst(db)) points.append(v);
    return { { "level", level }, { "points", points } };
}

QString ToneController::bassName(qreal value) const
{
    char buf[64] = {};
    dspi_tone_bass_name(float(value), buf, sizeof buf);
    return QString::fromUtf8(buf);
}
