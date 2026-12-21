#ifndef LINKCONTROLLER_H
#define LINKCONTROLLER_H

#include <QObject>
#include <QVariantList>
#include <QVariantMap>

extern "C" {
#include "dspi_core.h"
}

class DSPiBridge;

// DSPi Link for QML (`link`): this Console's hub (sharing its USB board on
// the network) and its client side (other hubs, every route to every board,
// pairing prompts, lock notices, analyser sharing). Wraps the core's
// dspi_link_* C ABI; its JSON comes back as QVariant.
//
// The core's event callbacks arrive on core threads and are forwarded to
// the UI thread; each re-reads only what its bit names and emits that
// property's own signal (never the bridge's stateChanged).
class LinkController : public QObject
{
    Q_OBJECT
    // Hub (the Networking page's upper half)
    Q_PROPERTY(QVariantMap status READ status NOTIFY statusChanged)
    Q_PROPERTY(QVariantList clients READ clients NOTIFY clientsChanged)
    // Client side
    Q_PROPERTY(QVariantMap hubs READ hubs NOTIFY hubsChanged)
    Q_PROPERTY(QVariantList devices READ devices NOTIFY devicesChanged)
    Q_PROPERTY(QVariantMap selection READ selection NOTIFY devicesChanged)
    Q_PROPERTY(QVariantList pairingPrompts READ pairingPrompts NOTIFY pairingPromptsChanged)
    Q_PROPERTY(QVariantMap rtaSharing READ rtaSharing NOTIFY rtaSharingChanged)
    // The status row's lock notice ({text, detail} or empty)
    Q_PROPERTY(QVariantMap lockNotice READ lockNotice NOTIFY noticeChanged)
    Q_PROPERTY(bool available READ available CONSTANT)

public:
    // Starts both halves for the bridge's core. `sharePort` > 0 turns
    // sharing on at that port (--link-port).
    LinkController(DSPiBridge *bridge, const QString &dataDir, int sharePort, QObject *parent = nullptr);
    ~LinkController() override;
    // Before the core is freed: sharing stops (clients get 4003), hub
    // connections close. Idempotent; the destructor calls it too.
    void shutdown();

    bool available() const { return m_hubUp || m_clientUp; }
    QVariantMap status() const { return m_status; }
    QVariantList clients() const { return m_clients; }
    QVariantMap hubs() const { return m_hubs; }
    QVariantList devices() const { return m_devices; }
    QVariantMap selection() const { return m_selection; }
    QVariantList pairingPrompts() const { return m_prompts; }
    QVariantMap rtaSharing() const { return m_rtaSharing; }
    QVariantMap lockNotice() const { return m_lockNotice; }

    // ── Hub ──
    // DSPI_LINK_OK / PORT_IN_USE / START_FAILED
    Q_INVOKABLE int setSharing(bool on);
    Q_INVOKABLE bool setPort(int port);       // false: out of 1024-65535
    Q_INVOKABLE void setHubName(const QString &name);
    Q_INVOKABLE void setAuthMode(int mode);   // 0 open, 1 require pairing
    Q_INVOKABLE QString beginPairing();       // the PIN, "" in open access
    Q_INVOKABLE void cancelPairing();
    Q_INVOKABLE void setClientRole(qint64 cid, int role);
    Q_INVOKABLE void revokeClient(qint64 cid);
    Q_INVOKABLE void renameClient(qint64 cid, const QString &name);
    Q_INVOKABLE void setKeepAwake(bool on);
    Q_INVOKABLE void openWebUi();

    // ── Client ──
    Q_INVOKABLE void setLookForHubs(bool on);
    Q_INVOKABLE void refreshHubs();
    Q_INVOKABLE int addHubAddress(const QString &address);   // DSPI_LINK_ADDRESS_*
    Q_INVOKABLE void removeHubAddress(const QString &address);
    Q_INVOKABLE bool isValidHubAddress(const QString &text) const;
    Q_INVOKABLE void forgetHub(const QString &hubId);
    Q_INVOKABLE bool selectRoute(const QString &serial, const QString &routeId);
    // The board in use again on its route (a retry after a dropped link)
    Q_INVOKABLE void reconnect();
    Q_INVOKABLE void answerPairing(const QVariant &id, const QString &pin);   // "" cancels
    Q_INVOKABLE void takeRtaControl();
    Q_INVOKABLE bool canUpdateFirmware() const;
    // Why the last device-lock attempt was refused, for a flow's alert
    Q_INVOKABLE QString lockRefusal() const;

signals:
    void statusChanged();
    void clientsChanged();
    void hubsChanged();
    void devicesChanged();
    void pairingPromptsChanged();
    void rtaSharingChanged();
    void noticeChanged();

private:
    static void hubEvent(uint32_t events, void *userData);
    static void clientEvent(uint32_t events, void *userData);
    void onHubEvents(uint32_t events);
    void onClientEvents(uint32_t events);
    void readStatus();
    void readClients();
    void readHubs();
    void readDevices(bool selectionEvent);
    void readPrompts();
    void readNotice();
    void readRtaSharing();
    void usbChanged();

    DSPiBridge *m_bridge;
    FfiCore *m_core;
    bool m_hubUp = false;
    bool m_clientUp = false;
    QVariantMap m_status, m_hubs, m_selection, m_rtaSharing, m_lockNotice;
    QVariantList m_clients, m_devices, m_prompts;
    QString m_refusalShown;
};

#endif // LINKCONTROLLER_H
