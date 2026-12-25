#include "BackgroundMode.h"
#include "ExecQuote.h"
#include "DSPiBridge.h"
#include "LinkController.h"

#include <QAction>
#include <QCoreApplication>
#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QGuiApplication>
#include <QIcon>
#include <QMenu>
#include <QSaveFile>
#include <QSettings>
#include <QStandardPaths>
#include <QSystemTrayIcon>
#include <QWindow>

// The --profile this instance runs under ("" for the normal one): a profile
// instance keeps its own settings, so its autostart entry is its own too.
// The tray (StatusNotifierItem) sends the icon as pixmaps of the sizes the
// icon lists, and an SVG lists none: render it at the panel sizes
static QIcon trayIcon(const QString &path)
{
    const QIcon svg(path);
    QIcon icon;
    for (int size : { 16, 22, 24, 32, 48, 64 }) icon.addPixmap(svg.pixmap(size, size));
    return icon;
}

static QString launchProfile()
{
    const QStringList args = QCoreApplication::arguments();
    for (int i = 1; i + 1 < args.size(); i++)
        if (args.at(i) == QLatin1String("--profile")) return args.at(i + 1).trimmed();
    return QString();
}

BackgroundMode::BackgroundMode(DSPiBridge *bridge, LinkController *link, QObject *parent)
    : QObject(parent), m_bridge(bridge), m_link(link)
{
    QSettings s;
    m_showInTray = s.value("background/showInTray", false).toBool();
    m_startHidden = s.value("background/startHidden", false).toBool();
    m_trayAvailable = QSystemTrayIcon::isSystemTrayAvailable();

    // The entry follows this copy: an AppImage moved since the entry was
    // written would otherwise start nothing at the next login
    refreshLoginItemState();
    if (m_startsAtLogin) {
        QFile f(autostartPath());
        if (f.open(QIODevice::ReadOnly) && !QString::fromUtf8(f.readAll()).contains("\nExec=" + execLine() + "\n")) {
            f.close();
            setStartsAtLogin(true);
        }
    }

    connect(m_link, &LinkController::statusChanged, this, &BackgroundMode::updateTray);
    connect(m_bridge, &DSPiBridge::statusChanged, this, &BackgroundMode::updateMenu);
    updateTray();
    if (!m_trayAvailable) {
        m_trayWatch.setInterval(1000);
        connect(&m_trayWatch, &QTimer::timeout, this, &BackgroundMode::checkTray);
        m_trayWatch.start();
    }
}

// The tray came up after this started (the panel at login): the icon shows,
// close goes to it, and a launch that was meant to start in the tray goes
// there now; the window showed only because there was nowhere else
void BackgroundMode::checkTray()
{
    if (++m_trayChecks >= 60) m_trayWatch.stop();
    if (!QSystemTrayIcon::isSystemTrayAvailable()) return;
    m_trayWatch.stop();
    m_trayAvailable = true;
    updateTray();
    emit changed();
    if (m_showInTray && m_startHidden && m_trayChecks <= 30 && m_window && !m_minimised) minimise();
}

BackgroundMode::~BackgroundMode()
{
    if (m_tray) m_tray->hide();
    delete m_tray;
    delete m_menu;
}

void BackgroundMode::setShowInTray(bool on)
{
    if (m_showInTray == on) return;
    m_showInTray = on;
    QSettings().setValue("background/showInTray", on);
    // Turning the icon off while hidden brings the window back: there would
    // be no way to it otherwise
    if (!on && m_minimised) restore();
    updateTray();
    emit changed();
}

void BackgroundMode::setStartHidden(bool on)
{
    if (m_startHidden == on) return;
    m_startHidden = on;
    QSettings().setValue("background/startHidden", on);
    emit changed();
}

void BackgroundMode::setMainWindow(QWindow *window)
{
    m_window = window;
    if (launchHidden()) {
        m_minimised = true;
        emit changed();
    }
}

void BackgroundMode::minimise()
{
    if (!m_trayAvailable || m_minimised) return;
    setShowInTray(true);
    if (m_window) m_window->hide();
    m_minimised = true;
    updateMenu();
    emit changed();
}

bool BackgroundMode::sessionEnding() const
{
    return qGuiApp->isSavingSession();
}

void BackgroundMode::restore()
{
    const bool was = m_minimised;
    m_minimised = false;
    if (m_window) {
        if (m_window->windowStates() & Qt::WindowMinimized)
            m_window->setWindowStates(m_window->windowStates() & ~Qt::WindowMinimized);
        m_window->show();
        m_window->raise();
        // Wayland lets no client take the focus (Qt 5 has no activation
        // token); a window shown again from hidden gets it anyway
        if (QGuiApplication::platformName() != QLatin1String("wayland")) m_window->requestActivate();
    }
    if (was) {
        updateMenu();
        emit changed();
    }
}

// ── The tray icon and its menu ──

void BackgroundMode::updateTray()
{
    const bool want = m_trayAvailable && m_showInTray;
    if (!want) {
        if (m_tray) m_tray->hide();
        return;
    }
    if (!m_tray) {
        m_menu = new QMenu();
        // What it is doing (not actions)
        m_status = m_menu->addAction(QString());
        m_status->setEnabled(false);
        m_address = m_menu->addAction(QString());
        connect(m_address, &QAction::triggered, m_link, &LinkController::openWebUi);
        m_pin = m_menu->addAction(QString());
        m_pin->setEnabled(false);
        m_menu->addSeparator();
        m_show = m_menu->addAction(QString());
        connect(m_show, &QAction::triggered, this, &BackgroundMode::restore);
        m_share = m_menu->addAction(QStringLiteral("Share on This Network"));
        m_share->setCheckable(true);
        connect(m_share, &QAction::triggered, this, [this](bool on) { m_link->setSharing(on); });
        m_pair = m_menu->addAction(QString());
        connect(m_pair, &QAction::triggered, this, [this]() {
            if (m_link->status().value("pin").toString().isEmpty()) m_link->beginPairing();
            else m_link->cancelPairing();
        });
        m_pairSep = m_menu->addSeparator();
        m_quit = m_menu->addAction(QStringLiteral("Quit DSPi Console"));
        connect(m_quit, &QAction::triggered, this, &BackgroundMode::quitRequested);
        connect(m_menu, &QMenu::aboutToShow, this, &BackgroundMode::updateMenu);

        m_tray = new QSystemTrayIcon();
        m_tray->setContextMenu(m_menu);
        // A click on the icon brings the window back (the menu has the rest)
        connect(m_tray, &QSystemTrayIcon::activated, this, [this](QSystemTrayIcon::ActivationReason reason) {
            if (reason == QSystemTrayIcon::Trigger || reason == QSystemTrayIcon::DoubleClick) restore();
        });
        m_sharingIcon = !m_link->status().value("running").toBool();   // forces the first icon
    }
    // Filled while sharing, so the state reads at a glance
    const bool sharing = m_link->status().value("running").toBool();
    if (sharing != m_sharingIcon || m_tray->icon().isNull()) {
        m_sharingIcon = sharing;
        m_tray->setIcon(trayIcon(sharing ? QStringLiteral(":/icons/tray-waveform-fill.svg")
                                         : QStringLiteral(":/icons/tray-waveform.svg")));
    }
    updateMenu();
    m_tray->show();
}

void BackgroundMode::updateMenu()
{
    if (!m_menu) return;
    const QVariantMap st = m_link->status();
    const bool running = st.value("running").toBool();
    const QString device = m_bridge->connected() ? QStringLiteral("DSPi connected") : QStringLiteral("No DSPi connected");
    QString line;
    if (!running) {
        line = device + QStringLiteral(", not sharing");
    } else {
        const int n = st.value("sessions").toInt();
        line = device + QStringLiteral(", sharing, ") + (n == 1 ? QStringLiteral("1 client") : QStringLiteral("%1 clients").arg(n));
    }
    m_status->setText(line);
    m_tray->setToolTip(QStringLiteral("DSPi Console: ") + line);

    // The listen address; it opens the hub's web page in the browser
    const QString address = st.value("address").toString();
    m_address->setVisible(running && !address.isEmpty());
    m_address->setText(address);
    m_address->setEnabled(st.value("web").toBool());

    const QString pin = st.value("pin").toString();
    m_pin->setVisible(!pin.isEmpty());
    m_pin->setText(QStringLiteral("Pairing code ") + pin);

    m_show->setText(m_minimised ? QStringLiteral("Open DSPi Console") : QStringLiteral("Show DSPi Console"));
    m_share->setChecked(st.value("enabled").toBool());

    const bool pinMode = st.value("auth_mode").toString() == QLatin1String("pin");
    m_pair->setVisible(pinMode);
    m_pair->setText(pin.isEmpty() ? QStringLiteral("Allow a New Client...") : QStringLiteral("Cancel Pairing"));
    m_pair->setEnabled(running);
}

// ── Start at login (XDG autostart) ──

QString BackgroundMode::autostartPath()
{
    const QString profile = launchProfile();
    QString name = QStringLiteral("dspi-console");
    if (!profile.isEmpty()) {
        QString safe;
        for (const QChar c : profile) safe += c.isLetterOrNumber() ? c : QChar('-');
        name += "-" + safe;
    }
    return QStandardPaths::writableLocation(QStandardPaths::ConfigLocation) + "/autostart/" + name + ".desktop";
}

QString BackgroundMode::quoteExecArg(const QString &arg)
{
    return ::quoteExecArg(arg);
}

QString BackgroundMode::execLine()
{
    QString exec;
    const QString appImage = qEnvironmentVariable("APPIMAGE");
    const QString exe = QCoreApplication::applicationFilePath();
    if (!appImage.isEmpty())
        exec = quoteExecArg(appImage);                     // the AppImage itself, not its mount
    else if ((exe.startsWith("/usr/") || exe.startsWith("/opt/")) && QFileInfo(exe).fileName() == "dspi-console")
        exec = QStringLiteral("dspi-console");             // deb / rpm / AUR, on the PATH
    else
        exec = quoteExecArg(exe);                          // a build run from its own folder
    const QString profile = launchProfile();
    if (!profile.isEmpty()) exec += " --profile " + quoteExecArg(profile);
    return exec;
}

void BackgroundMode::refreshLoginItemState()
{
    bool on = false;
    QFile f(autostartPath());
    if (f.open(QIODevice::ReadOnly)) {
        on = true;
        const QString text = QString::fromUtf8(f.readAll());
        for (const QString &raw : text.split('\n')) {
            const QString line = raw.trimmed();
            if (line == QLatin1String("Hidden=true") || line == QLatin1String("X-GNOME-Autostart-enabled=false")) on = false;
        }
    }
    m_startsAtLogin = on;
}

void BackgroundMode::setStartsAtLogin(bool on)
{
    m_loginError.clear();
    const QString path = autostartPath();
    if (on) {
        const QString text = QStringLiteral(
            "[Desktop Entry]\n"
            "Type=Application\n"
            "Name=DSPi Console\n"
            "Comment=Configure and tune a DSPi audio processor\n"
            "Exec=%1\n"
            "Icon=dspi-console\n"
            "Terminal=false\n"
            "X-GNOME-Autostart-enabled=true\n").arg(execLine());
        QDir().mkpath(QFileInfo(path).absolutePath());
        QSaveFile f(path);
        const QByteArray data = text.toUtf8();
        if (!f.open(QIODevice::WriteOnly) || f.write(data) != data.size() || !f.commit())
            m_loginError = QStringLiteral("Could not write %1: %2").arg(path, f.errorString());
    } else {
        QFile f(path);
        if (f.exists() && !f.remove())
            m_loginError = QStringLiteral("Could not remove %1: %2").arg(path, f.errorString());
    }
    refreshLoginItemState();
    emit changed();
}
