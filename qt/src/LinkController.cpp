#include "LinkController.h"
#include "DSPiBridge.h"

#include <QCoreApplication>
#include <QDesktopServices>
#include <QDir>
#include <QJsonDocument>
#include <QSysInfo>
#include <QUrl>
#include <QDebug>

namespace {
// A dspi_link_*_json call: the length it needs comes back; read again with
// a bigger buffer when the first one was short.
template <typename F>
QVariant readJson(F call)
{
    QByteArray buf(4096, '\0');
    for (int attempt = 0; attempt < 3; attempt++) {
        const uint32_t need = call(buf.data(), uint32_t(buf.size()));
        if (need == 0) return QVariant();
        if (need <= uint32_t(buf.size())) {
            return QJsonDocument::fromJson(QByteArray(buf.constData(), int(need) - 1)).toVariant();
        }
        buf.resize(int(need) + 256);
    }
    return QVariant();
}

QString textOf(uint32_t (*call)(char *, uint32_t))
{
    char buf[512] = {};
    call(buf, sizeof buf);
    return QString::fromUtf8(buf);
}
}

LinkController::LinkController(DSPiBridge *bridge, const QString &dataDir, int sharePort, QObject *parent)
    : QObject(parent), m_bridge(bridge), m_core(bridge->core())
{
    QDir().mkpath(dataDir);
    const QByteArray dir = dataDir.toUtf8();
    const QByteArray version = QCoreApplication::applicationVersion().toUtf8();

    // Hub first, so the client side already knows its own hub's id and
    // leaves it out of the list
    m_hubUp = dspi_link_init(m_core, dir.constData(), version.constData());
    if (m_hubUp) dspi_link_set_event_callback(m_core, &LinkController::hubEvent, this);
    // Called here, on the UI thread: a command this thread sends to a
    // remote board then never waits more than a second
    m_clientUp = dspi_link_remote_init(m_core, dir.constData(), nullptr, version.constData());
    if (m_clientUp) dspi_link_remote_set_event_callback(m_core, &LinkController::clientEvent, this);
    if (!m_hubUp || !m_clientUp) qWarning() << "DSPi Link: could not start (hub" << m_hubUp << "client" << m_clientUp << ")";

    if (m_hubUp && sharePort > 0) {
        const int r = dspi_link_set_sharing(m_core, true, quint16(sharePort));
        if (r != DSPI_LINK_OK) qWarning() << "DSPi Link: sharing on port" << sharePort << "failed:" << r;
    }

    connect(m_bridge, &DSPiBridge::usbChanged, this, &LinkController::usbChanged);
    // A board the bridge opened before this existed is shared now
    usbChanged();

    readStatus();
    readClients();
    readHubs();
    readDevices(false);
    readPrompts();
    readRtaSharing();
}

LinkController::~LinkController()
{
    shutdown();
}

void LinkController::shutdown()
{
    if (m_clientUp) {
        dspi_link_remote_set_event_callback(m_core, nullptr, nullptr);
        dspi_link_remote_shutdown(m_core);
        m_clientUp = false;
    }
    if (m_hubUp) {
        dspi_link_set_event_callback(m_core, nullptr, nullptr);
        dspi_link_shutdown(m_core);
        m_hubUp = false;
    }
}

// ── Events (core threads) ──

void LinkController::hubEvent(uint32_t events, void *userData)
{
    auto *self = static_cast<LinkController *>(userData);
    QMetaObject::invokeMethod(self, [self, events]() { self->onHubEvents(events); }, Qt::QueuedConnection);
}

void LinkController::clientEvent(uint32_t events, void *userData)
{
    auto *self = static_cast<LinkController *>(userData);
    QMetaObject::invokeMethod(self, [self, events]() { self->onClientEvents(events); }, Qt::QueuedConnection);
}

void LinkController::onHubEvents(uint32_t events)
{
    if (!m_hubUp) return;
    if (events & DSPI_LINK_EVENT_STATUS) readStatus();
    if (events & DSPI_LINK_EVENT_CLIENTS) readClients();
}

void LinkController::onClientEvents(uint32_t events)
{
    if (!m_clientUp) return;
    if (events & DSPI_LINK_REMOTE_EVENT_HUBS) readHubs();
    if (events & (DSPI_LINK_REMOTE_EVENT_DEVICES | DSPI_LINK_REMOTE_EVENT_SELECTION))
        readDevices(events & DSPI_LINK_REMOTE_EVENT_SELECTION);
    if (events & DSPI_LINK_REMOTE_EVENT_PAIRING) readPrompts();
    if (events & DSPI_LINK_REMOTE_EVENT_NOTICE) readNotice();
    if (events & DSPI_LINK_REMOTE_EVENT_RTA_SHARING) readRtaSharing();
}

// ── Reads ──

void LinkController::readStatus()
{
    if (!m_hubUp) return;
    const QVariantMap s = readJson([this](char *b, uint32_t n) { return dspi_link_status_json(m_core, b, n); }).toMap();
    if (s == m_status) return;
    m_status = s;
    emit statusChanged();
}

void LinkController::readClients()
{
    if (!m_hubUp) return;
    const QVariantList c = readJson([this](char *b, uint32_t n) { return dspi_link_clients_json(m_core, b, n); }).toList();
    if (c == m_clients) return;
    m_clients = c;
    emit clientsChanged();
}

void LinkController::readHubs()
{
    if (!m_clientUp) return;
    const QVariantMap h = readJson([this](char *b, uint32_t n) { return dspi_link_hubs_json(m_core, b, n); }).toMap();
    if (h == m_hubs) return;
    m_hubs = h;
    emit hubsChanged();
}

void LinkController::readDevices(bool selectionEvent)
{
    if (!m_clientUp) return;
    const QVariantList d = readJson([this](char *b, uint32_t n) { return dspi_link_devices_json(m_core, b, n); }).toList();
    const QVariantMap sel = readJson([this](char *b, uint32_t n) { return dspi_link_selection_json(m_core, b, n); }).toMap();
    const bool changed = d != m_devices || sel != m_selection;
    m_devices = d;
    m_selection = sel;
    if (changed) emit devicesChanged();

    // The route label of the board in use, for the footer
    QString label;
    const QString serial = sel.value("serial").toString();
    const QString route = sel.value("remote").toBool() ? sel.value("hub_id").toString() : QStringLiteral("local");
    for (const QVariant &v : d) {
        const QVariantMap e = v.toMap();
        if (e.value("serial").toString() != serial) continue;
        label = e.value("label").toString();
        for (const QVariant &r : e.value("routes").toList()) {
            const QVariantMap rm = r.toMap();
            if (rm.value("route_id").toString() == route) label = rm.value("label").toString();
        }
    }
    if (label.isEmpty() && sel.value("remote").toBool())
        label = QStringLiteral("via %1 (Hub)").arg(sel.value("hub_name").toString());
    // Only the slot's owner moving, or the remote board coming online, is
    // a reload: the bridge decides, from what it has loaded
    // (a SELECTION event is the core attaching the slot again)
    if (selectionEvent || changed) m_bridge->adoptLinkSelection(sel, label, selectionEvent);
}

void LinkController::readPrompts()
{
    const QVariantList p = readJson([this](char *b, uint32_t n) { return dspi_link_pairing_prompts_json(m_core, b, n); }).toList();
    if (p == m_prompts) return;
    m_prompts = p;
    emit pairingPromptsChanged();
}

void LinkController::readNotice()
{
    const QVariantMap n = readJson([this](char *b, uint32_t len) { return dspi_link_notice_json(m_core, b, len); }).toMap();
    const QVariantMap lock = n.value("lock").toMap();
    if (lock != m_lockNotice) {
        m_lockNotice = lock;
        emit noticeChanged();
    }
    // A refusal with a status this build does not name shows where the
    // device's own refusals show
    const QVariantMap refusal = n.value("refusal").toMap();
    const QString text = refusal.value("text").toString();
    if (!text.isEmpty() && text != m_refusalShown)
        m_bridge->showNotice(text, refusal.value("detail").toString(), 5);
    m_refusalShown = text;
    if (!lock.isEmpty()) m_bridge->showLockNotice(lock.value("text").toString());
}

void LinkController::readRtaSharing()
{
    const QVariantMap r = readJson([this](char *b, uint32_t n) { return dspi_link_rta_sharing_json(m_core, b, n); }).toMap();
    if (r == m_rtaSharing) return;
    m_rtaSharing = r;
    emit rtaSharingChanged();
}

void LinkController::usbChanged()
{
    if (m_hubUp || m_clientUp) dspi_link_usb_changed(m_core);
}

// ── Hub ──

int LinkController::setSharing(bool on)
{
    if (!m_hubUp) return DSPI_LINK_NOT_INITIALISED;
    const int r = dspi_link_set_sharing(m_core, on, 0);
    readStatus();
    return r;
}

bool LinkController::setPort(int port)
{
    if (!m_hubUp || port < 1024 || port > 65535) return false;
    dspi_link_set_sharing(m_core, m_status.value("enabled").toBool(), quint16(port));
    readStatus();
    return true;
}

void LinkController::setHubName(const QString &name)
{
    if (!m_hubUp) return;
    dspi_link_set_hub_name(m_core, name.trimmed().toUtf8().constData());
    readStatus();
}

void LinkController::setAuthMode(int mode)
{
    if (!m_hubUp) return;
    dspi_link_set_auth_mode(m_core, quint8(mode == 1 ? 1 : 0));
    readStatus();
    readClients();
}

QString LinkController::beginPairing()
{
    if (!m_hubUp) return QString();
    char pin[16] = {};
    const bool ok = dspi_link_pairing_begin(m_core, pin, sizeof pin);
    readStatus();
    return ok ? QString::fromUtf8(pin) : QString();
}

void LinkController::cancelPairing()
{
    if (!m_hubUp) return;
    dspi_link_pairing_cancel(m_core);
    readStatus();
}

void LinkController::setClientRole(qint64 cid, int role)
{
    if (!m_hubUp) return;
    dspi_link_client_set_role(m_core, cid, quint8(qBound(0, role, 2)));
    readClients();
}

void LinkController::revokeClient(qint64 cid)
{
    if (!m_hubUp) return;
    dspi_link_client_revoke(m_core, cid);
    readClients();
}

void LinkController::renameClient(qint64 cid, const QString &name)
{
    if (!m_hubUp || name.trimmed().isEmpty()) return;
    dspi_link_client_rename(m_core, cid, name.trimmed().toUtf8().constData());
    readClients();
}

void LinkController::setKeepAwake(bool on)
{
    if (!m_hubUp) return;
    dspi_link_set_keep_awake(m_core, on);
    readStatus();
}

void LinkController::openWebUi()
{
    // The hub's own page, on this machine
    const int port = m_status.value("bound_port").toInt() > 0 ? m_status.value("bound_port").toInt()
                                                              : m_status.value("port").toInt();
    if (port > 0) QDesktopServices::openUrl(QUrl(QStringLiteral("http://localhost:%1/").arg(port)));
}

// ── Client ──

void LinkController::setLookForHubs(bool on)
{
    if (!m_clientUp) return;
    dspi_link_set_look_for_hubs(m_core, on);
    readHubs();
}

void LinkController::refreshHubs()
{
    if (m_clientUp) dspi_link_refresh_hubs(m_core);
}

int LinkController::addHubAddress(const QString &address)
{
    if (!m_clientUp) return DSPI_LINK_ADDRESS_INVALID;
    const int r = dspi_link_add_hub_address(m_core, address.trimmed().toUtf8().constData());
    readHubs();
    return r;
}

void LinkController::removeHubAddress(const QString &address)
{
    if (!m_clientUp) return;
    dspi_link_remove_hub_address(m_core, address.toUtf8().constData());
    readHubs();
}

bool LinkController::isValidHubAddress(const QString &text) const
{
    return dspi_link_is_valid_hub_address(text.trimmed().toUtf8().constData());
}

void LinkController::forgetHub(const QString &hubId)
{
    if (!m_clientUp) return;
    dspi_link_forget_hub(m_core, hubId.toUtf8().constData());
    readHubs();
}

bool LinkController::selectRoute(const QString &serial, const QString &routeId)
{
    if (!m_clientUp) return false;
    const QByteArray s = serial.toUtf8(), r = routeId.toUtf8();
    return dspi_link_select_route(m_core, s.constData(), routeId.isEmpty() ? nullptr : r.constData());
}

void LinkController::reconnect()
{
    const QString serial = m_selection.value("serial").toString();
    if (serial.isEmpty()) return;
    selectRoute(serial, m_selection.value("remote").toBool() ? m_selection.value("hub_id").toString()
                                                             : QStringLiteral("local"));
}

void LinkController::answerPairing(const QVariant &id, const QString &pin)
{
    if (!m_clientUp) return;
    const QByteArray p = pin.toUtf8();
    dspi_link_pairing_reply(m_core, id.toULongLong(), pin.isEmpty() ? nullptr : p.constData());
    readPrompts();
}

void LinkController::takeRtaControl()
{
    // Local or remote: a console sharing its USB board follows its clients too
    dspi_link_rta_take_control(m_core);
}

bool LinkController::canUpdateFirmware() const
{
    return !m_clientUp || dspi_link_can_update_firmware(m_core);
}

QString LinkController::lockRefusal() const
{
    return textOf(&dspi_link_lock_refusal);
}
