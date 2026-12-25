#include "ChannelLinksController.h"

#include <QGuiApplication>
#include <array>
#include <cstring>

#include "DSPiBridge.h"

namespace {

struct Setting { int bit; const char *title; const char *inText; };
// In the order they are shown and listed
const Setting kSettings[] = {
    { LINK_S_EQ, "EQ", "EQ" }, { LINK_S_XOVER, "Crossover", "crossover" }, { LINK_S_GAIN, "Gain", "gain" },
    { LINK_S_MUTE, "Mute", "mute" }, { LINK_S_DELAY, "Delay", "delay" },
};

// "A", "A and B", "A, B, and C"
QString joined(const QStringList &items)
{
    if (items.size() < 2) return items.value(0);
    if (items.size() == 2) return items[0] + " and " + items[1];
    return QStringList(items.mid(0, items.size() - 1)).join(", ") + ", and " + items.last();
}

QString settingList(int settings, bool input)
{
    QStringList names;
    for (const Setting &s : kSettings)
        if (settings & s.bit) names << (input && s.bit == LINK_S_GAIN ? "preamp" : s.inText);
    return joined(names);
}

QString nameOf(const ChannelLink &l)
{
    const char *n = reinterpret_cast<const char *>(l.name);
    return QString::fromUtf8(n, int(qstrnlen(n, sizeof l.name)));
}

const ChannelLink kNoLink = {};

} // namespace

ChannelLinksController::ChannelLinksController(DSPiBridge *bridge, QObject *parent) : QObject(parent), m_bridge(bridge)
{
    connect(bridge, &DSPiBridge::stateChanged, this, &ChannelLinksController::refresh);
    // Meter readings come with statusChanged too: only the live inputs and the
    // connection matter here
    connect(bridge, &DSPiBridge::statusChanged, this, [this]() {
        const int live = m_bridge->connected() ? m_bridge->liveInputCount() : -1;
        if (live == m_live) return;
        m_live = live;
        refresh();
    });
    refresh();
}

const DspState *ChannelLinksController::state() const { return dspi_get_state(m_bridge->core()); }

const ChannelLink &ChannelLinksController::at(int index) const
{
    return index >= 0 && index < MAX_CHANNEL_LINKS && m_bridge->connected() ? state()->links[index] : kNoLink;
}

// Says so only when something shown about links has changed: the links, the
// names and channels they offer, what they fail to hold alike, limiter groups
void ChannelLinksController::refresh()
{
    QByteArray now;
    if (m_bridge->connected()) {
        const DspState *s = state();
        now.append(reinterpret_cast<const char *>(s->links), sizeof s->links);
        for (int w = 0; w < s->num_channels && w < MAX_CHANNELS; w++) {
            now.append(char(isLive(w)));
            now.append(wireName(w).toUtf8()).append('\0');
        }
        for (const ChannelLink &l : s->links) now.append(char(l.channels ? dspi_channel_link_mismatch(m_bridge->core(), &l) : 0));
        now.append(reinterpret_cast<const char *>(s->limiter_link_group), sizeof s->limiter_link_group);
    }
    if (now == m_shown) return;
    m_shown = now;
    m_revision++;
    emit changed();
}

bool ChannelLinksController::isInput(const ChannelLink &l) const
{
    return l.channels & ((1u << state()->num_input_channels) - 1);
}

bool ChannelLinksController::isLive(int w) const
{
    const int inputs = state()->num_input_channels;
    return w < inputs ? w < m_bridge->liveInputCount() : m_bridge->outputEnabled(w - inputs);
}

QString ChannelLinksController::wireName(int w) const { return m_bridge->channelName(m_bridge->appId(w)); }

QString ChannelLinksController::channelList(uint16_t channels) const
{
    QStringList names;
    for (int w = 0; w < MAX_CHANNELS; w++)
        if ((channels >> w) & 1) names << wireName(w);
    return names.join(", ");
}

QString ChannelLinksController::title(const ChannelLink &l) const
{
    const QString name = nameOf(l);
    return name.isEmpty() ? channelList(l.channels) : name;
}

QString ChannelLinksController::titles(uint16_t owners) const
{
    QStringList names;
    for (int i = 0; i < MAX_CHANNEL_LINKS; i++)
        if ((owners >> i) & 1) names << title(at(i));
    return joined(names);
}

QVariantMap ChannelLinksController::toMap(const ChannelLink &l, int index) const
{
    return { { "index", index }, { "channels", l.channels }, { "settings", l.settings }, { "keep", l.keep },
             { "eqBands", l.eq_bands }, { "name", nameOf(l) }, { "input", isInput(l) } };
}

ChannelLink ChannelLinksController::fromMap(const QVariantMap &m) const
{
    ChannelLink l = {};
    l.channels = uint16_t(m.value("channels").toInt());
    l.settings = uint8_t(m.value("settings").toInt());
    l.keep = uint8_t(m.value("keep").toInt());
    l.eq_bands = uint16_t(m.value("eqBands").toInt());
    const QByteArray name = fitName(m.value("name").toString()).trimmed().toUtf8();
    std::memcpy(l.name, name.constData(), size_t(name.size()));
    return l;
}

QString ChannelLinksController::fitName(const QString &text) const
{
    QString out = text;
    while (out.toUtf8().size() > int(sizeof(ChannelLink::name)) - 1)
        out.chop(out.size() > 1 && out.at(out.size() - 1).isLowSurrogate() ? 2 : 1);
    return out;
}

QVariantList ChannelLinksController::partners(int ch) const
{
    QVariantList out;
    const int w = m_bridge->connected() ? m_bridge->wire(ch) : -1;
    if (w < 0) return out;
    const uint16_t mask = dspi_channel_link_partners(m_bridge->core(), uint8_t(w));
    for (int c = 0; c < MAX_CHANNELS; c++)
        if (((mask >> c) & 1) && isLive(c)) out << m_bridge->appId(c);
    return out;
}

QVariantMap ChannelLinksController::status(int ch) const
{
    const int bit = channelBit(ch);
    uint16_t others = 0;
    bool mismatched = false, sharesEq = false;
    for (int i = 0; bit && i < MAX_CHANNEL_LINKS; i++) {
        const ChannelLink &l = at(i);
        if (!(l.channels & bit)) continue;
        others |= l.channels;
        sharesEq = sharesEq || (l.settings & LINK_S_EQ);
        mismatched = mismatched || dspi_channel_link_mismatch(m_bridge->core(), &l) != 0;
    }
    others &= ~uint16_t(bit);
    QString tip = others ? "Linked with " + channelList(others) : QStringLiteral("Link this channel with others so they share settings");
    if (mismatched) tip += ". Some shared settings don't match.";
    return { { "linked", others != 0 }, { "mismatched", mismatched }, { "sharesEq", sharesEq }, { "tip", tip } };
}

QVariantList ChannelLinksController::holding(int ch) const
{
    QVariantList out;
    const int bit = channelBit(ch);
    for (int i = 0; bit && i < MAX_CHANNEL_LINKS; i++)
        if (at(i).channels & bit) out << QVariantMap { { "index", i }, { "title", title(at(i)) } };
    return out;
}

QVariantList ChannelLinksController::all() const
{
    QVariantList out;
    for (int i = 0; m_bridge->connected() && i < MAX_CHANNEL_LINKS; i++)
        if (at(i).channels) out << toMap(at(i), i);
    return out;
}

int ChannelLinksController::freeIndex() const
{
    for (int i = 0; m_bridge->connected() && i < MAX_CHANNEL_LINKS; i++)
        if (!at(i).channels) return i;
    return -1;
}

QVariantMap ChannelLinksController::link(int index) const
{
    const ChannelLink &l = at(index);
    QVariantMap m = toMap(l, index);
    m["title"] = title(l);
    m["channelNames"] = channelList(l.channels);
    m["differs"] = l.channels ? settingList(dspi_channel_link_mismatch(m_bridge->core(), &l), isInput(l)) : QString();
    // The limiter's group, when the link's outputs share one; else the group
    // that linking them would use, 0 when all four are taken
    const DspState *s = state();
    bool same = true;
    int first = -1, group = 0, used = 0;
    for (int o = 0; o < s->num_output_channels && o < MAX_OUTPUTS; o++) {
        const int g = s->limiter_link_group[o];
        used |= 1 << g;
        if (!((l.channels >> (s->num_input_channels + o)) & 1)) continue;
        if (first < 0) first = g;
        same = same && g == first;
        if (!group) group = g;
    }
    for (int g = 1; !group && g <= 4; g++)
        if (!((used >> g) & 1)) group = g;
    const bool on = first > 0 && same;
    m["limiter"] = QVariantMap { { "on", on }, { "group", group },
                                 { "text", on ? QString("Group %1").arg(first) : group ? QString() : QStringLiteral("No free group") } };
    return m;
}

void ChannelLinksController::setLimiterLinked(int index, bool on)
{
    const ChannelLink l = at(index);
    const int group = link(index).value("limiter").toMap().value("group").toInt();
    if (on && !group) return;
    const DspState *s = state();
    for (int o = 0; o < s->num_output_channels; o++)
        if ((l.channels >> (s->num_input_channels + o)) & 1) m_bridge->setLimiterLinkGroup(o, on ? group : 0);
}

int ChannelLinksController::channelBit(int ch) const
{
    const int w = m_bridge->connected() ? m_bridge->wire(ch) : -1;
    return w < 0 ? 0 : 1 << w;
}

QVariantList ChannelLinksController::linkable(int ch, int including) const
{
    QVariantList out;
    const int w = m_bridge->connected() ? m_bridge->wire(ch) : -1;
    if (w < 0) return out;
    const int inputs = state()->num_input_channels, channels = inputs + state()->num_output_channels;
    for (int c = w < inputs ? 0 : inputs; c < (w < inputs ? inputs : channels); c++)
        if (c == w || ((including >> c) & 1) || isLive(c)) out << QVariantMap { { "bit", 1 << c }, { "name", wireName(c) } };
    return out;
}

int ChannelLinksController::stereoPartnerBit(int ch) const
{
    const int w = m_bridge->connected() ? m_bridge->wire(ch) : -1;
    if (w < 0) return 0;
    const int inputs = state()->num_input_channels, first = w < inputs ? 0 : inputs;
    const int partner = first + ((w - first) ^ 1);
    const bool sameSide = w < inputs ? partner < inputs : partner < inputs + state()->num_output_channels;
    return sameSide && isLive(partner) ? 1 << partner : 0;
}

QVariantMap ChannelLinksController::starting(int channels, bool input) const
{
    ChannelLink l = {};
    dspi_channel_link_starting(m_bridge->core(), uint16_t(channels), input, &l);
    return toMap(l, freeIndex());
}

QVariantMap ChannelLinksController::withSetting(QVariantMap link, int setting, bool on) const
{
    int settings = link.value("settings").toInt();
    if (on) {
        settings |= setting;
        if (setting == LINK_S_EQ) link["eqBands"] = LINK_ALL_BANDS;
        link["keep"] = link.value("keep").toInt() | (setting & LINK_S_KEEPABLE);
    } else {
        settings &= ~setting;
    }
    link["settings"] = settings;
    return link;
}

QVariantMap ChannelLinksController::withBand(QVariantMap link, int band, bool on) const
{
    ChannelLink l = fromMap(link);
    dspi_channel_link_set_band(&l, uint8_t(band), on);
    link["settings"] = l.settings;
    link["eqBands"] = l.eq_bands;
    return link;
}

QVariantMap ChannelLinksController::matchQuestion(const ChannelLink &l, int settings) const
{
    const bool input = isInput(l), many = qPopulationCount(l.channels) > 2;
    QVariantList choices;
    for (int w = 0; w < MAX_CHANNELS; w++)
        if ((l.channels >> w) & 1) choices << QVariantMap { { "bit", 1 << w }, { "text", "Keep " + wireName(w) } };
    QString text = "The channels have different " + settingList(settings, input) + ". The one you pick is copied to the "
                 + (many ? "others." : "other.");
    if (l.keep & l.settings & LINK_S_GAIN) text += QString(" %1 differences stay as they are.").arg(input ? "Preamp" : "Gain");
    return { { "kind", "match" }, { "title", "Which channel should they match?" }, { "text", text }, { "choices", choices } };
}

QVariantMap ChannelLinksController::matchQuestion(int index) const
{
    const ChannelLink &l = at(index);
    const int differs = l.channels ? dspi_channel_link_mismatch(m_bridge->core(), &l) : 0;
    return differs ? matchQuestion(l, differs) : QVariantMap();
}

QVariantMap ChannelLinksController::commit(const QVariantMap &map, bool moving)
{
    const int index = map.value("index").toInt();
    if (!m_bridge->connected() || index < 0 || index >= MAX_CHANNEL_LINKS) return {};
    const ChannelLink l = fromMap(map);
    const LinkQuestion q = dspi_channel_link_question(m_bridge->core(), &l, uint8_t(index), moving);
    const bool input = isInput(l);
    switch (q.kind) {
    case LINK_ASK_MOVE: {
        QString shared = settingList(q.settings, input);
        shared[0] = shared[0].toUpper();
        return { { "kind", "move" }, { "title", "Already linked" },
                 { "text", QString("%1 %2 shared in %3. A setting can follow only one link at a time.")
                               .arg(shared, qPopulationCount(q.settings) > 1 ? "are" : "is", titles(q.owners)) } };
    }
    case LINK_ASK_MATCH:
        return matchQuestion(l, q.settings);
    case LINK_ASK_REMOVE_CHANNELS:
    case LINK_ASK_REMOVE_SETTINGS:
        return { { "kind", "remove" }, { "title", "Remove this link?" },
                 { "text", QString("%1 Every channel keeps its current settings.")
                               .arg(q.kind == LINK_ASK_REMOVE_CHANNELS ? "A link needs at least two channels."
                                                                       : "A link needs at least one shared setting.") } };
    default:
        place(l, index, -1);
        return {};
    }
}

void ChannelLinksController::commitMatching(const QVariantMap &map, int bit)
{
    for (int w = 0; w < MAX_CHANNELS; w++)
        if (bit == 1 << w) place(fromMap(map), map.value("index").toInt(), w);
}

void ChannelLinksController::rename(int index, const QString &name)
{
    QVariantMap m = toMap(at(index), index);
    if (!at(index).channels || nameOf(at(index)) == fitName(name).trimmed()) return;
    m["name"] = name;
    place(fromMap(m), index, -1);
}

void ChannelLinksController::unlink(int index) { place(kNoLink, index, -1); }

bool ChannelLinksController::place(const ChannelLink &l, int index, int matchWire)
{
    if (!m_bridge->connected() || index < 0 || index >= MAX_CHANNEL_LINKS) return false;
    std::array<ChannelLink, MAX_CHANNEL_LINKS> table;
    dspi_channel_links_place(m_bridge->core(), state()->links, &l, uint8_t(index), table.data());
    return store(table.data(), index, matchWire);
}

// On a refusal the core reads the device again, so the UI shows what it holds
// either way
bool ChannelLinksController::store(const ChannelLink *table, int index, int matchWire)
{
    const bool ok = dspi_set_channel_links(m_bridge->core(), table, matchWire < 0 ? int8_t(-1) : int8_t(index), uint8_t(qMax(0, matchWire)));
    m_bridge->refreshAll();
    return ok;
}

int ChannelLinksController::bandState(int ch, int band) const
{
    const int w = m_bridge->connected() ? m_bridge->wire(ch) : -1;
    return w < 0 ? -1 : dspi_channel_band_link_state(m_bridge->core(), uint8_t(w), uint8_t(band));
}

QVariantMap ChannelLinksController::setBandLinked(int ch, int band, bool linked, bool agreed)
{
    const int w = m_bridge->connected() ? m_bridge->wire(ch) : -1;
    std::array<ChannelLink, MAX_CHANNEL_LINKS> table;
    uint8_t index = 0;
    LinkQuestion q = {};
    if (w < 0 || !dspi_channel_band_link(m_bridge->core(), uint8_t(w), uint8_t(band), linked, table.data(), &index, &q)) return {};
    const bool copies = q.kind == LINK_ASK_MATCH;
    if (q.kind == LINK_ASK_NOTHING || agreed) {
        store(table.data(), index, copies ? w : -1);
        return {};
    }
    QStringList text;
    if (q.owners) text << "This band is already shared in " + titles(q.owners) + " and will leave it.";
    if (copies) {
        text << QString("%1 have different settings. Linking copies the %2 from %3 to the others.")
                    .arg(channelList(table[index].channels),
                         q.settings == LINK_S_EQ && !dspi_channel_link_mismatch(m_bridge->core(), &at(index))
                             ? QStringLiteral("band") : "shared " + settingList(q.settings, isInput(table[index])),
                         wireName(w));
    }
    return { { "title", QString(copies ? "Copy band %1 to the linked channels?" : "Move band %1 to this link?").arg(band + 1) },
             { "text", text.join(' ') }, { "confirm", copies ? "Copy and Link" : "Move Band" } };
}

bool ChannelLinksController::soloHeld() const { return QGuiApplication::keyboardModifiers() & Qt::AltModifier; }
