#ifndef TONECONTROLLER_H
#define TONECONTROLLER_H

#include <QObject>
#include <QVariantMap>

class DSPiBridge;

// The tone controls (macOS ToneParameters and ToneResponse): their settings,
// and the curve they give. Changes come with `changed` alone, never with the
// bridge's stateChanged, so a slider here touches nothing outside its window
// and the sidebar button.
class ToneController : public QObject
{
    Q_OBJECT
    Q_PROPERTY(bool enabled READ enabled NOTIFY changed)
    // TONE_MODE_*: 0 Standard, 1 Quad 33, 2 Quad 34
    Q_PROPERTY(int mode READ mode NOTIFY changed)
    Q_PROPERTY(int outputMask READ outputMask NOTIFY changed)
    // As stored, whatever the mode uses of them
    Q_PROPERTY(qreal bass READ bass NOTIFY changed)
    Q_PROPERTY(qreal treble READ treble NOTIFY changed)
    Q_PROPERTY(qreal tilt READ tilt NOTIFY changed)

public:
    explicit ToneController(DSPiBridge *bridge, QObject *parent = nullptr);

    bool enabled() const { return m_now.enabled; }
    int mode() const { return m_now.mode; }
    int outputMask() const { return m_now.mask; }
    qreal bass() const { return m_now.knobs[0]; }
    qreal treble() const { return m_now.knobs[1]; }
    qreal tilt() const { return m_now.knobs[2]; }

    Q_INVOKABLE void setEnabled(bool on);
    Q_INVOKABLE void setMode(int mode);
    Q_INVOKABLE void setOutputMask(int mask);
    // TONE_KNOB_*: 0 bass, 1 treble, 2 tilt. sendOnly is a drag's step.
    Q_INVOKABLE void setKnob(int knob, qreal db, bool sendOnly = false);

    // {level, points: [dB, `count` of them from 20 Hz to 20 kHz on a log axis]}
    Q_INVOKABLE QVariantMap curve(int mode, qreal bass, qreal treble, qreal tilt, int sampleRate, int count = 121) const;
    // The Quad 34's Bass switch: "Step 170 Hz", "Lift +3 dB to Lift +6 dB"
    Q_INVOKABLE QString bassName(qreal value) const;

signals:
    void changed();

private:
    void refresh();
    DSPiBridge *m_bridge;
    struct Values {
        bool enabled = false;
        int mode = 0;
        int mask = 0;
        float knobs[3] = {};
    } m_now;
};

#endif // TONECONTROLLER_H
