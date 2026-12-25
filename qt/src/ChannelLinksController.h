#ifndef CHANNELLINKSCONTROLLER_H
#define CHANNELLINKSCONTROLLER_H

#include <QByteArray>
#include <QObject>
#include <QVariantMap>

extern "C" {
#include "dspi_core.h"
}

class DSPiBridge;

// Channel links (macOS ChannelLinks.swift): which channels share settings,
// and changing that. The rules are the core's (links.rs); this gives them
// names and asks what the user has to decide. Channels are app ids (as
// everywhere in the UI) or bits of a mask in the device's own numbering.
//
// A link is {index, channels, settings, keep, eqBands, name, input}, with
// LINK_S_* bits: 1 EQ, 2 crossover, 4 gain, 8 mute, 16 delay.
class ChannelLinksController : public QObject
{
    Q_OBJECT
    // Moves with anything shown about links: bindings read it to re-evaluate
    Q_PROPERTY(int revision READ revision NOTIFY changed)

public:
    explicit ChannelLinksController(DSPiBridge *bridge, QObject *parent = nullptr);

    int revision() const { return m_revision; }

    // Live channels linked with `ch`, for the sidebar and the graph
    Q_INVOKABLE QVariantList partners(int ch) const;
    // {linked, mismatched, sharesEq, tip} for the control on the channel page
    Q_INVOKABLE QVariantMap status(int ch) const;
    // The links `ch` is in: [{index, title}]
    Q_INVOKABLE QVariantList holding(int ch) const;
    // Every link as {name, channels, settings, eqBands}
    Q_INVOKABLE QVariantList all() const;
    Q_INVOKABLE int freeIndex() const;
    // A link as above, plus title, channelNames, differs (a list of settings
    // for a sentence, "" when nothing differs) and limiter {on, group, text}
    Q_INVOKABLE QVariantMap link(int index) const;
    // What a link may offer: the live inputs or enabled outputs of `ch`'s
    // side and whatever `including` holds. [{bit, name}]
    Q_INVOKABLE QVariantList linkable(int ch, int including = 0) const;
    Q_INVOKABLE int channelBit(int ch) const;
    // The other half of the stereo pair as a bit, 0 when it can't be linked
    Q_INVOKABLE int stereoPartnerBit(int ch) const;
    Q_INVOKABLE QVariantMap starting(int channels, bool input) const;
    Q_INVOKABLE QVariantMap withSetting(QVariantMap link, int setting, bool on) const;
    Q_INVOKABLE QVariantMap withBand(QVariantMap link, int band, bool on) const;
    // Typed text cut to what a name holds
    Q_INVOKABLE QString fitName(const QString &text) const;

    // Stores the link, or returns what to ask first: {kind: "move" | "match" |
    // "remove", title, text, choices: [{bit, text}] for a match}. Empty: stored.
    Q_INVOKABLE QVariantMap commit(const QVariantMap &link, bool moving = false);
    // Stores the link with channel `bit`'s shared settings copied to the rest
    Q_INVOKABLE void commitMatching(const QVariantMap &link, int bit);
    // The match question for a link as it stands
    Q_INVOKABLE QVariantMap matchQuestion(int index) const;
    Q_INVOKABLE void rename(int index, const QString &name);
    Q_INVOKABLE void unlink(int index);
    // The limiter keeps its own groups; this puts the link's outputs in one
    Q_INVOKABLE void setLimiterLinked(int index, bool on);

    // 1: `ch` shares this PEQ band, 0: it doesn't, -1: its links share no EQ
    Q_INVOKABLE int bandState(int ch, int band) const;
    // Links or separates the band, or returns {title, text, confirm} to ask
    // first; `agreed` then does it
    Q_INVOKABLE QVariantMap setBandLinked(int ch, int band, bool linked, bool agreed = false);

    // The key that moves one channel of a link alone, read as a slider is grabbed
    Q_INVOKABLE bool soloHeld() const;

signals:
    void changed();

private:
    void refresh();
    const DspState *state() const;
    const ChannelLink &at(int index) const;
    ChannelLink fromMap(const QVariantMap &m) const;
    QVariantMap toMap(const ChannelLink &l, int index) const;
    bool isInput(const ChannelLink &l) const;
    bool isLive(int wire) const;
    QString wireName(int wire) const;
    QString channelList(uint16_t channels) const;
    QString title(const ChannelLink &l) const;
    QString titles(uint16_t owners) const;
    QVariantMap matchQuestion(const ChannelLink &l, int settings) const;
    bool place(const ChannelLink &l, int index, int matchWire);
    bool store(const ChannelLink *table, int index, int matchWire);

    DSPiBridge *m_bridge;
    QByteArray m_shown;       // what the UI was last told of
    int m_live = -1;          // live inputs, -1 while disconnected
    int m_revision = 0;
};

#endif // CHANNELLINKSCONTROLLER_H
