#ifndef PEQEDITORITEM_H
#define PEQEDITORITEM_H

#include <QQuickPaintedItem>
#include <QPainterPath>
#include <QElapsedTimer>
#include <QTimer>
#include <QVariantList>
#include <QVector>
#include <QColor>
extern "C" {
#include "dspi_core.h"
}

class DSPiBridge;

// On-graph PEQ editing for one channel, laid over the BodePlotItem (which
// leaves that channel out). Draws the channel's bands (lobes, combined curve,
// a dot per band) and edits them by mouse, wheel and keyboard, after the
// macOS Console's PeqGraphEditor. A drag redraws only this item and sends
// the device the latest values at most every 30 ms; the release commits once.
class PeqEditorItem : public QQuickPaintedItem
{
    Q_OBJECT
    Q_PROPERTY(int channel READ channel WRITE setChannel NOTIFY channelChanged)
    Q_PROPERTY(float dbTop MEMBER m_dbTop WRITE setDbTop NOTIFY viewChanged)
    Q_PROPERTY(float dbBottom MEMBER m_dbBottom WRITE setDbBottom NOTIFY viewChanged)
    Q_PROPERTY(float minFreq MEMBER m_minFreq WRITE setMinFreq NOTIFY viewChanged)
    Q_PROPERTY(float maxFreq MEMBER m_maxFreq WRITE setMaxFreq NOTIFY viewChanged)
    Q_PROPERTY(float lineWidth MEMBER m_lineWidth WRITE setLineWidth NOTIFY viewChanged)
    Q_PROPERTY(bool showGlow MEMBER m_showGlow WRITE setShowGlow NOTIFY viewChanged)
    Q_PROPERTY(bool showFreqReadout MEMBER m_showFreqReadout NOTIFY viewChanged)
    Q_PROPERTY(bool showLevelReadout MEMBER m_showLevelReadout NOTIFY viewChanged)
    // Graph background, for the pip in a selected dot
    Q_PROPERTY(QColor backgroundColor MEMBER m_background NOTIFY viewChanged)
    // True while a channel is being edited (the graph should leave it out)
    Q_PROPERTY(bool active READ active NOTIFY activeChanged)
    Q_PROPERTY(QVariantList selectedBands READ selectedBands NOTIFY selectionChanged)
    Q_PROPERTY(int hoveredBand READ hoveredBand NOTIFY hoverChanged)
    // The band list's row under the pointer: its dot and lobe light up
    Q_PROPERTY(int listHovered READ listHovered WRITE setListHovered NOTIFY listHoveredChanged)
    // The band whose control panel (HUD) shows: hovered, lingering 0.35 s
    // after the pointer leaves it, held while the pointer is on the panel,
    // else the selection's anchor. -1 = none.
    Q_PROPERTY(int hudBand READ hudBand NOTIFY hudChanged)
    Q_PROPERTY(QPointF hudPoint READ hudPoint NOTIFY hudChanged)       // the band's dot
    Q_PROPERTY(bool hudBoost READ hudBoost NOTIFY hudChanged)          // dot at or above 0 dB
    Q_PROPERTY(QVariantMap hudValues READ hudValues NOTIFY hudChanged)
    Q_PROPERTY(bool hudHold READ hudHold WRITE setHudHold NOTIFY hudChanged)
    // The chip shows its shape page: a click on the graph or Escape closes it
    Q_PROPERTY(bool hudShapePage MEMBER m_hudShapePage NOTIFY hudShapePageChanged)

public:
    explicit PeqEditorItem(QQuickItem *parent = nullptr);

    void paint(QPainter *painter) override;

    int channel() const { return m_channel; }
    void setChannel(int ch);
    void setDbTop(float v);
    void setDbBottom(float v);
    void setMinFreq(float v);
    void setMaxFreq(float v);
    void setLineWidth(float v);
    void setShowGlow(bool v);
    bool active() const { return m_active; }
    QVariantList selectedBands() const;
    int hoveredBand() const { return m_hover; }
    int listHovered() const { return m_listHover; }
    void setListHovered(int band);
    int hudBand() const { return m_hudBand; }
    QPointF hudPoint() const { return m_hudBand >= 0 ? dotPos(m_hudBand) : QPointF(); }
    bool hudBoost() const { return m_hudBand >= 0 && dotDb(m_hudBand) >= 0; }
    QVariantMap hudValues() const;
    bool hudHold() const { return m_hudHold; }
    void setHudHold(bool hold);

    Q_INVOKABLE void setBridge(QObject *bridge);
    // Context menu actions; each applies to the selection
    Q_INVOKABLE QVariantMap bandInfo(int band) const;
    Q_INVOKABLE void deleteSelection();
    Q_INVOKABLE void invertGainSelection();
    // Every band the menu acts on takes the clicked band's shape at this
    // order (1 or 2)
    Q_INVOKABLE void setOrderSelection(int band, int order);
    Q_INVOKABLE void selectAll();
    Q_INVOKABLE bool hasBands() const;
    Q_INVOKABLE void deselectAll();
    Q_INVOKABLE void selectBand(int band, bool toggle, bool range);
    // A click on a band's number in the list: toggle adds or removes it,
    // range takes the run of rows from the last one clicked (row order)
    Q_INVOKABLE void listClick(int band, bool toggle, bool range);
    // HUD edits on one band (field: "freq", "gain", "q"), committed at once
    Q_INVOKABLE void setBandValue(int band, const QString &field, double value);
    // A value typed on the chip: "2k", "2.5 kHz", "A4", "C#2+13"; "+3 dB";
    // "q2". False (nothing changes) when the text can't be read
    Q_INVOKABLE bool setBandText(int band, const QString &field, const QString &text);
    // The chip's shape page: the band, or the selection it is part of, takes
    // this shape; frequency kept, gain and Q carried over where they apply
    Q_INVOKABLE void setShape(int band, int type);
    // The wheel over the chip: over a value (field) it changes only that
    // value; Ctrl, or anywhere else on the chip, acts as over its band
    Q_INVOKABLE void chipWheel(const QString &field, qreal angleY, qreal pixelY, int modifiers);
    // A vertical drag on a chip value: phase 0 begins, 1 moves (delta is the
    // upward travel so far, fine scaling applied), 2 ends and commits
    Q_INVOKABLE void chipAdjust(const QString &field, qreal delta, int phase);
    // Bypass (or enable) the selection when the band is in it, else the band
    // alone, all to the opposite of the first band (menu, chip, Alt-click)
    Q_INVOKABLE void toggleBypass(int band);
    // Add a band of this shape where the shape card was opened
    Q_INVOKABLE void createShape(int type, double freq, double gain);
    // The Ctrl-click card closed (picked or dismissed)
    Q_INVOKABLE void cardClosed();

signals:
    void channelChanged();
    void viewChanged();
    void activeChanged();
    void selectionChanged();
    void hoverChanged();
    void listHoveredChanged();
    // The pointer rested on a band's dot: the list shows its row
    void revealRow(int band);
    // Right-click: band under the pointer (-1 = none), selection size
    void contextMenuRequested(qreal x, qreal y, int band, int selectionCount);
    void hudChanged();
    // Ctrl-click on empty graph: pick a shape for a new band at freq / gain.
    // boost: the new band's gain is at or above 0 dB (the card goes above it,
    // where its chip will be)
    void shapeCardRequested(qreal x, qreal y, double freq, double gain, bool boost);
    // Double-click on a dot: the chip's frequency field takes the keyboard
    void editFrequencyRequested();
    void hudShapePageChanged();
    // A click on the graph or Escape: the chip leaves its shape page
    void closeShapePageRequested();

protected:
    void mousePressEvent(QMouseEvent *e) override;
    void mouseMoveEvent(QMouseEvent *e) override;
    void mouseReleaseEvent(QMouseEvent *e) override;
    void mouseDoubleClickEvent(QMouseEvent *e) override;
    void hoverMoveEvent(QHoverEvent *e) override;
    void hoverLeaveEvent(QHoverEvent *e) override;
    void wheelEvent(QWheelEvent *e) override;
    void keyPressEvent(QKeyEvent *e) override;
    void keyReleaseEvent(QKeyEvent *e) override;

private:
    enum Role { GainRole, QRole, FixedRole, LockedRole };
    enum Mode { Idle, PressDot, DragDot, DragQ, PressEmpty, PressCurve, Marquee };

    // Model
    void reload();                         // from the bridge, unless editing
    void reloadOffset();                   // gain/preamp preview only
    void updateActive();
    void recomputeBand(int b);
    void recomputeCombined();
    static Role roleOf(int type);
    static bool usesGain(int type);
    static bool usesQ(int type);
    static float gainScale(int type);
    float dotDb(int b) const;
    QPointF dotPos(int b) const;
    bool isEditable(int b) const;         // has a dot

    // Geometry
    qreal xForFreq(float f) const;
    float freqForX(qreal x) const;
    qreal yForDb(float db) const;
    float dbForY(qreal y) const;
    QPainterPath curvePath(const double *mags, float offset) const;
    int dotAt(const QPointF &p) const;
    int lobeAt(const QPointF &p) const;
    bool nearCurve(const QPointF &p) const;   // within 6 px of the combined curve

    // Editing
    void beginEdit();                     // snapshot the selection's start values
    void applyDrag(const QPointF &pos, Qt::KeyboardModifiers mods);
    void applyDragResult();               // the drag's bands from its offset
    // Wheel: the band a gesture adjusts, -1 = none (the page scrolls)
    int wheelTarget(const QPointF &p) const;
    void wheelBand(int b, float delta, Qt::KeyboardModifiers mods);
    void chipWheelField(const QString &field, float delta, bool fine);
    bool graphWheelActive() const;
    bool chipWheelActive() const;
    bool anySelected() const;
    // One chip value of p moved by delta; false when p has no such value
    bool adjusted(FilterParams &p, const QString &field, float delta) const;
    void commitTargets(const QVector<int> &bands, const QVector<FilterParams> &params);
    void markLive(int b);
    void flushLive();
    void commit();
    void commitBand(int b, const FilterParams &p);   // immediate edits
    int firstFreeBand() const;
    void createBand(float freq, float gain, int type, float q);
    // Steps the bands in `targets` (the selection when null)
    void nudge(float octaves, float db, float qFactor, const bool *targets = nullptr);
    void setHover(int dot, int band);
    int chipPin() const;                  // the selected band the chip stays on
    void kickEase();
    void showMessage(const QString &text);

    // Drawing
    void drawBand(QPainter *p, int b, float lift);
    void updateHud();
    void drawReadouts(QPainter *p);

    DSPiBridge *m_bridge = nullptr;
    int m_channel = -1;
    bool m_active = false;
    QColor m_channelColor = Qt::white;
    float m_dbTop = 25.0f, m_dbBottom = -25.0f, m_minFreq = 15.0f, m_maxFreq = 20000.0f;
    float m_lineWidth = 2.0f;
    bool m_showGlow = true, m_showFreqReadout = true, m_showLevelReadout = true;
    QColor m_background = QColor(44, 44, 44);

    FilterParams m_bands[BANDS_PER_CHANNEL];
    FilterParams m_xover[MAX_XOVER_BANDS];
    int m_xoverCount = 0;
    bool m_flat = false;                // Bypass Master EQ covers this channel
    float m_offset = 0.0f;
    double m_bandCurve[BANDS_PER_CHANNEL][MAGNITUDE_POINTS];
    double m_combined[MAGNITUDE_POINTS];

    // Selection and hover
    bool m_selected[BANDS_PER_CHANNEL] = {};
    int m_anchor = -1;
    int m_hover = -1;                     // band under the pointer: its dot, else its fill
    int m_hoverDot = -1;                  // dot under the pointer
    int m_wheelBand = -1;                 // band the wheel last adjusted; holds the chip until the pointer moves
    int m_listHover = -1;
    int m_listAnchor = -1;                // where a Shift-click in the list extends from
    QTimer m_revealTimer;                 // dwell before the list reveals the hovered band
    QPointF m_pointer;
    bool m_pointerInside = false;

    // Gesture
    Mode m_mode = Idle;
    int m_pressBand = -1;
    QPointF m_pressPos;
    Qt::KeyboardModifiers m_pressMods;
    int m_axisLock = 0;                   // 0 free, 1 horizontal, 2 vertical
    // Alt held before the drag shows a direction: movement gathers here
    bool m_axisPendingOn = false;
    QPointF m_axisPending;
    QPointF m_dragOffset;                 // pointer travel applied, after fine and lock
    QPointF m_dragLast;
    bool m_scaleGains = false;            // Ctrl mid-drag: gains scale in proportion
    bool m_inDrag[BANDS_PER_CHANNEL] = {};
    FilterParams m_start[BANDS_PER_CHANNEL];
    QRectF m_marquee;
    bool m_marqueeBase[BANDS_PER_CHANNEL] = {};   // selected before the marquee
    bool m_editing = false;               // live values not yet committed

    // Live device writes
    bool m_pending[BANDS_PER_CHANNEL] = {};
    bool m_changed[BANDS_PER_CHANNEL] = {};
    QTimer m_liveTimer;                   // 30 ms throttle
    QElapsedTimer m_lastSend;
    QTimer m_wheelCommit;                 // commit after a pause in wheel/key edits
    // A wheel gesture stays with its band, or its chip value, while events
    // keep coming within 0.5 s
    int m_wheelSession = -1;
    QElapsedTimer m_wheelClock;
    QString m_chipField;
    QElapsedTimer m_chipClock;
    int m_chipBand = -1;                  // a chip value being dragged
    FilterParams m_chipStart;
    bool m_hudShapePage = false;

    QString m_message;
    QTimer m_messageTimer;

    bool m_cardOpen = false;              // the Ctrl-click card is up
    QPointF m_cardPoint;                  // where its band will go
    int m_hudBand = -1;
    int m_lingerBand = -1;
    bool m_hudHold = false;
    QTimer m_lingerTimer;

    // Dot hover/selection easing (macOS: exponential, 70 ms)
    float m_hoverAmt[BANDS_PER_CHANNEL] = {};
    float m_selectAmt[BANDS_PER_CHANNEL] = {};
    QTimer m_easeTimer;
    QElapsedTimer m_easeClock;
    void ease();
};

#endif // PEQEDITORITEM_H
