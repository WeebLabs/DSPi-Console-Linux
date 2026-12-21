#pragma once

#include <QDateTime>
#include <QFile>
#include <QNetworkAccessManager>
#include <QNetworkRequest>
#include <QObject>
#include <QPointer>
#include <QProcessEnvironment>
#include <QTimer>
#include <QUrl>
#include <memory>

#include "UpdateFeed.h"

class QNetworkReply;
class QTemporaryFile;

// Software Update: tells the user when a newer DSPi Console has been
// published on GitHub (WeebLabs/DSPi-Console-Linux), and installs it in place
// when this copy is an AppImage it can replace and the release carries a
// signed AppImage. Package installs (deb, rpm, AUR) and source builds are only
// told; their updates open the release page. Port of the macOS Console's
// AppUpdateChecker / AppUpdateInstaller.
//
// Trust comes from an Ed25519 signature over the AppImage, made with a key
// only the release machine holds (packaging/linux/update-signing.sh), and the
// SHA-256 GitHub publishes for the file. Nothing about the user is sent: the
// requests carry a generic User-Agent and no other identifying headers.
class AppUpdater : public QObject
{
    Q_OBJECT
    Q_PROPERTY(QString currentVersion READ currentVersion CONSTANT)
    Q_PROPERTY(bool checking READ checking NOTIFY changed)
    Q_PROPERTY(QDateTime lastChecked READ lastChecked NOTIFY changed)
    Q_PROPERTY(QString checkError READ checkError NOTIFY changed)
    // The newest release above the running version, from the last check
    Q_PROPERTY(bool available READ available NOTIFY changed)
    Q_PROPERTY(QString availableVersion READ availableVersion NOTIFY changed)
    Q_PROPERTY(QUrl releasePage READ releasePage NOTIFY changed)
    // It carries a signed AppImage
    Q_PROPERTY(bool availableSigned READ availableSigned NOTIFY changed)
    // It can be installed in place: a signed AppImage, and a copy to replace
    Q_PROPERTY(bool canInstall READ canInstall NOTIFY changed)
    // "idle", "downloading", "verifying", "ready" (installed) or "failed"
    Q_PROPERTY(QString installState READ installState NOTIFY changed)
    Q_PROPERTY(bool installing READ installing NOTIFY changed)
    Q_PROPERTY(double progress READ progress NOTIFY progressChanged)
    Q_PROPERTY(QString failure READ failure NOTIFY changed)
    Q_PROPERTY(QString installedVersion READ installedVersion NOTIFY changed)
    Q_PROPERTY(bool relaunchPending READ relaunchPending NOTIFY changed)
    // "appimage", "package" (deb, rpm, AUR) or "source"
    Q_PROPERTY(QString installKind READ installKind CONSTANT)
    Q_PROPERTY(bool canReplace READ canReplace NOTIFY changed)
    Q_PROPERTY(bool checkAutomatically READ checkAutomatically WRITE setCheckAutomatically NOTIFY settingsChanged)
    Q_PROPERTY(bool includeBetas READ includeBetas WRITE setIncludeBetas NOTIFY settingsChanged)

public:
    explicit AppUpdater(QObject *parent = nullptr);
    ~AppUpdater() override;

    QString currentVersion() const;
    bool checking() const { return !m_checkReply.isNull(); }
    QDateTime lastChecked() const { return m_lastChecked; }
    QString checkError() const { return m_checkError; }
    bool available() const { return m_hasAvailable; }
    QString availableVersion() const;
    QUrl releasePage() const { return m_hasAvailable ? m_available.page() : QUrl(); }
    bool availableSigned() const { return m_hasAvailable && UpdateFeed::signedAppImage(m_available).valid; }
    bool canInstall() const;
    QString installState() const { return m_state; }
    // An install that has landed and waits for the relaunch counts too, as
    // macOS `.waitingForQuit`: no automatic check offers the same update again
    bool installing() const { return m_state == "downloading" || m_state == "verifying" || m_state == "ready"; }
    double progress() const { return m_progress; }
    QString failure() const { return m_failure; }
    QString installedVersion() const { return m_installedVersion; }
    bool relaunchPending() const { return m_relaunch; }
    QString installKind() const;
    bool canReplace() const;
    bool checkAutomatically() const;
    void setCheckAutomatically(bool on);
    bool includeBetas() const;
    void setIncludeBetas(bool on);

    // The launch check (after 5 s, once launch has settled) and the daily repeat
    Q_INVOKABLE void start();
    // "Check for Updates…" and Check Now: always answers (updateFound,
    // upToDate or checkFailed), and ignores a skipped version
    Q_INVOKABLE void checkInteractively();
    // Downloads, verifies and installs the available release over this
    // AppImage; then, with relaunchAfter, asks to quit and reopen
    Q_INVOKABLE void install(bool relaunchAfter = true);
    Q_INVOKABLE void cancelInstall();
    Q_INVOKABLE void skipAvailable();
    // After an install: quit (through the unsaved-changes prompt) and reopen
    Q_INVOKABLE void relaunch();
    // The user cancelled the quit relaunch() asked for
    Q_INVOKABLE void quitCancelled();
    // A failure that has been seen and dismissed
    Q_INVOKABLE void clearFailure();

    // The public key of the release signing key, compiled in
    static QByteArray releaseKey();
    // What a release's .sig signs: the release's version (its tag without
    // the "v") and the AppImage's SHA-256, so a genuine AppImage cannot be
    // offered as another version (macOS checks the bundle's version the same
    // way). packaging/linux/update-signing.sh writes the same text.
    static QByteArray signedStatement(const QString &tag, const QByteArray &sha256);
    // For tests: the release key to trust instead of the one compiled in
    void setPublicKey(const QByteArray &key) { m_publicKey = key; }
    // The environment for the relaunched AppImage: this one's runtime
    // variables, and paths into its (soon unmounted) mount point, removed
    static QProcessEnvironment relaunchEnvironment(const QProcessEnvironment &env, const QString &appDir);
    // /bin/sh's arguments for the relaunch: wait for `pid` to exit, then run
    // `target` with `args` (this instance's command-line options)
    static QStringList relaunchArguments(qint64 pid, const QString &target, const QStringList &args);

signals:
    void changed();
    void progressChanged();
    void settingsChanged();
    // Present the available release (automatic checks skip a skipped tag)
    void updateFound();
    // Answers to an interactive check
    void upToDate();
    void checkFailed(const QString &message);
    // An install began, or was asked for while one runs: show its progress
    void installStarted();
    // Close the app, asking about unsaved changes; it reopens as it exits
    void quitRequested();

private:
    void runCheck();
    void checkFinished();
    void judge();
    QUrl feedUrl() const;
    bool trustedUrl(const QUrl &url) const;
    QString appImagePath() const;
    void setState(const QString &state);
    void fail(const QString &message);
    void cleanupDownload();
    void downloadImage();
    void imageFinished();
    void verifyAndInstall();
    void finishInstall(const QString &error);
    // Mark every descriptor above stderr close-on-exec (before the relaunch)
    static void closeDescriptorsOnExec();
    void onAboutToQuit();
    QNetworkRequest request(const QUrl &url, const char *accept) const;
    static QString describe(QNetworkReply *reply);

    QNetworkAccessManager m_net;
    QTimer m_daily;
    QPointer<QNetworkReply> m_checkReply;
    bool m_interactive = false;
    bool m_automatic = false;
    QDateTime m_lastChecked;
    QString m_checkError;
    QVector<UpdateFeed::Release> m_releases;
    bool m_checked = false;
    UpdateFeed::Release m_available;
    bool m_hasAvailable = false;

    QString m_state = "idle";
    double m_progress = 0;
    QString m_failure;
    QString m_installedVersion;
    bool m_relaunch = false;
    bool m_relaunchAfter = false;
    bool m_cancelled = false;
    QByteArray m_publicKey;
    UpdateFeed::Release m_installing;
    UpdateFeed::SignedAppImage m_assets;
    QString m_target;
    QByteArray m_signatureText;
    QPointer<QNetworkReply> m_download;
    std::unique_ptr<QTemporaryFile> m_temp;
    qint64 m_written = 0;
};
