#ifndef BACKGROUNDMODE_H
#define BACKGROUNDMODE_H

#include <QObject>
#include <QTimer>
#include <QPointer>
#include <QString>

class DSPiBridge;
class LinkController;
class QAction;
class QMenu;
class QSystemTrayIcon;
class QWindow;

// Service mode, as the macOS Console's menu bar mode (MenuBarMode.swift):
// Console hides its window and keeps running as the DSPi Link hub, reachable
// from a system tray icon whose menu shows the hub's state and offers what a
// gateway needs. Also owns start-at-login (an XDG autostart entry).
//
// The tray menu is a native QMenu, drawn by the desktop shell (StatusNotifier
// / dbusmenu): the one place the app uses a stock menu. Without a system tray
// (GNOME without an AppIndicator extension) nothing ever hides the window.
class BackgroundMode : public QObject
{
    Q_OBJECT
    Q_PROPERTY(bool trayAvailable READ trayAvailable NOTIFY changed)
    // Show the tray icon at all; closing the window then hides it to the tray
    Q_PROPERTY(bool showInTray READ showInTray WRITE setShowInTray NOTIFY changed)
    // Hide to the tray as soon as the app has launched (needs showInTray)
    Q_PROPERTY(bool startHidden READ startHidden WRITE setStartHidden NOTIFY changed)
    Q_PROPERTY(bool startsAtLogin READ startsAtLogin NOTIFY changed)
    Q_PROPERTY(QString loginError READ loginError NOTIFY changed)
    // The main window is hidden in the tray
    Q_PROPERTY(bool minimised READ minimised NOTIFY changed)
public:
    BackgroundMode(DSPiBridge *bridge, LinkController *link, QObject *parent = nullptr);
    ~BackgroundMode() override;

    bool trayAvailable() const { return m_trayAvailable; }
    bool showInTray() const { return m_showInTray; }
    void setShowInTray(bool on);
    bool startHidden() const { return m_startHidden; }
    void setStartHidden(bool on);
    bool startsAtLogin() const { return m_startsAtLogin; }
    QString loginError() const { return m_loginError; }
    bool minimised() const { return m_minimised; }

    // Whether this launch goes straight to the tray (macOS: showInMenuBar &&
    // startMinimised); never without a tray to come back from
    bool launchHidden() const { return m_trayAvailable && m_showInTray && m_startHidden; }
    // The main window, once QML has made it; starts hidden if launchHidden()
    void setMainWindow(QWindow *window);

    // Hide the main window to the tray (turns the tray icon on). Nothing about
    // the device or the network changes.
    Q_INVOKABLE void minimise();
    // The desktop is logging out (X11): a window that refuses to close now
    // cancels that
    Q_INVOKABLE bool sessionEnding() const;
    // Show the main window in front
    Q_INVOKABLE void restore();
    Q_INVOKABLE void setStartsAtLogin(bool on);

    // The XDG autostart entry for this launch: its path, and the Exec line
    // (the AppImage's own path, the packaged binary, or this binary)
    static QString autostartPath();
    static QString execLine();
    // Quoting for an Exec argument (Desktop Entry spec)
    static QString quoteExecArg(const QString &arg);

signals:
    void changed();
    // The tray's Quit: the QML quits through its unsaved-changes prompt
    void quitRequested();

private:
    void updateTray();
    void updateMenu();
    void refreshLoginItemState();

    DSPiBridge *m_bridge;
    LinkController *m_link;
    QPointer<QWindow> m_window;
    QSystemTrayIcon *m_tray = nullptr;
    QMenu *m_menu = nullptr;
    QAction *m_status = nullptr, *m_address = nullptr, *m_pin = nullptr, *m_show = nullptr,
            *m_share = nullptr, *m_pair = nullptr, *m_pairSep = nullptr, *m_quit = nullptr;
    bool m_trayAvailable = false;
    // At login the panel's tray may register after this starts: asked again
    // for a while (no polling once it is there or after a minute)
    QTimer m_trayWatch;
    int m_trayChecks = 0;
    void checkTray();
    bool m_showInTray = false;
    bool m_startHidden = false;
    bool m_startsAtLogin = false;
    bool m_minimised = false;
    bool m_sharingIcon = false;
    QString m_loginError;
};

#endif // BACKGROUNDMODE_H
