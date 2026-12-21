#include "AppUpdater.h"

#include "Ed25519.h"

#include <QCoreApplication>
#include <QCryptographicHash>
#include <QDir>
#include <QFileInfo>
#include <QNetworkReply>
#include <QProcess>
#include <QSettings>
#include <fcntl.h>
#include <QTemporaryFile>
#include <QThread>

#include <cerrno>
#include <cstdio>
#include <cstring>
#include <unistd.h>

using namespace UpdateFeed;

// Public half of the Linux release signing key (Ed25519, base64). The
// private half lives only on the machine that cuts releases; see
// packaging/linux/update-signing.sh. Its check-embedded command reads this line.
static const char kUpdatePublicKey[] = "+0x8ci6HG5dinTkpnwD+sCsa6NvWIj+sXispAtp1sjo=";

namespace {
const char *kGroup = "softwareUpdate";
// Automatic checks repeat this often while the app stays open
constexpr int kInterval = 24 * 60 * 60 * 1000;
// Lets launch settle (What's New, the device connecting) before any prompt
constexpr int kLaunchDelay = 5000;
// GitHub's API refuses requests without a User-Agent; this one names no one
const char *kUserAgent = "DSPi-Console-Linux";

QVariant setting(const char *key, const QVariant &fallback)
{
    QSettings s;
    s.beginGroup(kGroup);
    return s.value(key, fallback);
}
void storeSetting(const char *key, const QVariant &value)
{
    QSettings s;
    s.beginGroup(kGroup);
    s.setValue(key, value);
}
} // namespace

AppUpdater::AppUpdater(QObject *parent)
    : QObject(parent), m_publicKey(releaseKey())
{
    m_net.setRedirectPolicy(QNetworkRequest::NoLessSafeRedirectPolicy);
    m_lastChecked = setting("lastChecked", QDateTime()).toDateTime();
    m_daily.setInterval(kInterval);
    connect(&m_daily, &QTimer::timeout, this, [this]() {
        if (!checkAutomatically() || installing()) return;
        m_automatic = true;
        runCheck();
    });
    if (QCoreApplication::instance())
        connect(QCoreApplication::instance(), &QCoreApplication::aboutToQuit, this, &AppUpdater::onAboutToQuit);
}

AppUpdater::~AppUpdater()
{
    if (m_download) {
        m_download->disconnect(this);
        m_download->abort();
    }
}

QByteArray AppUpdater::releaseKey()
{
    return QByteArray::fromBase64(kUpdatePublicKey);
}

// ── Properties ──

QString AppUpdater::currentVersion() const
{
    const AppVersion v = AppVersion::parse(QCoreApplication::applicationVersion());
    return v.valid ? v.description() : QCoreApplication::applicationVersion();
}

QString AppUpdater::availableVersion() const
{
    if (!m_hasAvailable) return QString();
    const AppVersion v = m_available.version();
    return v.valid ? v.description() : m_available.tag;
}

bool AppUpdater::canInstall() const
{
    return m_hasAvailable && signedAppImage(m_available).valid && canReplace()
        && m_publicKey.size() == Ed25519Verifier::PublicKeySize;
}

QString AppUpdater::appImagePath() const
{
    const QString path = qEnvironmentVariable("APPIMAGE");
    if (path.isEmpty()) return QString();
    const QFileInfo info(path);
    return info.isFile() ? info.canonicalFilePath() : QString();
}

QString AppUpdater::installKind() const
{
    if (!appImagePath().isEmpty()) return "appimage";
    const QString exe = QCoreApplication::applicationFilePath();
    if (exe.startsWith("/usr/") || exe.startsWith("/opt/")) return "package";
    return "source";
}

bool AppUpdater::canReplace() const
{
    // Replaced by a rename in its own folder, so both must be writable
    const QString path = appImagePath();
    if (path.isEmpty()) return false;
    const QFileInfo file(path);
    return file.isWritable() && QFileInfo(file.absolutePath()).isWritable();
}

bool AppUpdater::checkAutomatically() const { return setting("checkAutomatically", true).toBool(); }

void AppUpdater::setCheckAutomatically(bool on)
{
    if (on == checkAutomatically()) return;
    storeSetting("checkAutomatically", on);
    emit settingsChanged();
}

// On unless the user turns it off, as on macOS
bool AppUpdater::includeBetas() const { return setting("includeBetas", true).toBool(); }

void AppUpdater::setIncludeBetas(bool on)
{
    if (on == includeBetas()) return;
    storeSetting("includeBetas", on);
    emit settingsChanged();
    // Judge the last fetched list again, so the offer matches at once. Not
    // while an install runs: its release stays the one offered.
    if (m_checked && !installing()) {
        judge();
        emit changed();
    }
}

// ── Checking ──

void AppUpdater::start()
{
    // A download left behind by a run that ended part way. Not one another
    // copy is writing now: that one changed in the last few minutes.
    const QString image = appImagePath();
    if (!image.isEmpty()) {
        const QDir dir = QFileInfo(image).absoluteDir();
        const QDateTime stale = QDateTime::currentDateTime().addSecs(-15 * 60);
        for (const QFileInfo &f : dir.entryInfoList({".DSPi-Console-update-*"}, QDir::Files | QDir::Hidden)) {
            if (f.lastModified() < stale) QFile::remove(f.absoluteFilePath());
        }
    }
    m_daily.start();
    QTimer::singleShot(kLaunchDelay, this, [this]() {
        if (!checkAutomatically() || installing()) return;
        m_automatic = true;
        runCheck();
    });
}

void AppUpdater::checkInteractively()
{
    if (installing() || m_state == "ready") {
        emit installStarted();
        return;
    }
    m_interactive = true;
    runCheck();
}

QUrl AppUpdater::feedUrl() const
{
    // Developer override, for exercising the installer against a local feed.
    // Safe to honour: an install still needs an AppImage signed with the
    // release key.
    const QString custom = setting("feedURLOverride", QString()).toString();
    return QUrl(custom.isEmpty() ? QString(releasesUrl()) : custom);
}

bool AppUpdater::trustedUrl(const QUrl &url) const
{
    if (url.scheme() == "https") return true;
    // A local feed (the override) may point at local files, nothing else
    return !setting("feedURLOverride", QString()).toString().isEmpty() && url.isValid() && url.isLocalFile();
}

QByteArray AppUpdater::signedStatement(const QString &tag, const QByteArray &sha256)
{
    QString version = tag.trimmed();
    if (version.startsWith('v') || version.startsWith('V')) version.remove(0, 1);
    return "DSPi Console for Linux update\nversion: " + version.toLower().toUtf8()
        + "\nsha256: " + sha256.toHex() + "\n";
}

QNetworkRequest AppUpdater::request(const QUrl &url, const char *accept) const
{
    QNetworkRequest req(url);
    req.setHeader(QNetworkRequest::UserAgentHeader, kUserAgent);
    req.setRawHeader("Accept", accept);
    // A transfer that receives nothing for this long has stalled
    req.setTransferTimeout(60000);
    return req;
}

void AppUpdater::runCheck()
{
    if (checking()) return;          // the running check answers this one too
    if (!AppVersion::parse(QCoreApplication::applicationVersion()).valid) return;
    m_checkReply = m_net.get(request(feedUrl(), "application/vnd.github+json"));
    connect(m_checkReply, &QNetworkReply::finished, this, &AppUpdater::checkFinished);
    emit changed();
}

QString AppUpdater::describe(QNetworkReply *reply)
{
    const QVariant status = reply->attribute(QNetworkRequest::HttpStatusCodeAttribute);
    if (status.isValid() && status.toInt() != 200) {
        if (status.toInt() == 403 || status.toInt() == 429)
            return "GitHub refused the request (it allows 60 an hour). Try again later.";
        return QString("GitHub answered %1 %2.").arg(status.toInt())
            .arg(reply->attribute(QNetworkRequest::HttpReasonPhraseAttribute).toString()).trimmed();
    }
    switch (reply->error()) {
    case QNetworkReply::NoError: return QString();
    case QNetworkReply::OperationCanceledError:
    case QNetworkReply::TimeoutError: return "GitHub took too long to answer. Try again later.";
    default: return "GitHub couldn't be reached. Check the internet connection and try again.";
    }
}

void AppUpdater::checkFinished()
{
    QNetworkReply *reply = m_checkReply;
    if (!reply) return;
    reply->deleteLater();
    m_checkReply = nullptr;
    const bool interactive = m_interactive, automatic = m_automatic;
    m_interactive = m_automatic = false;

    QString error = describe(reply);
    QVector<Release> releases;
    if (error.isEmpty()) {
        bool ok = false;
        releases = parseReleases(reply->readAll(), &ok);
        if (!ok) error = "GitHub's answer couldn't be read. Try again later.";
    }
    if (!error.isEmpty()) {
        m_checkError = error;
        emit changed();
        if (interactive) emit checkFailed(error);
        return;
    }

    m_releases = releases;
    m_checked = true;
    if (!installing()) judge();
    m_checkError.clear();
    m_lastChecked = QDateTime::currentDateTime();
    storeSetting("lastChecked", m_lastChecked);
    emit changed();

    if (interactive) {
        if (m_hasAvailable) emit updateFound();
        else emit upToDate();
    } else if (automatic && m_hasAvailable && !installing()
               && m_available.tag != setting("skippedTag", QString()).toString()) {
        emit updateFound();
    }
}

void AppUpdater::judge()
{
    const int i = newestUpdate(m_releases, AppVersion::parse(QCoreApplication::applicationVersion()), includeBetas());
    m_hasAvailable = i >= 0;
    m_available = m_hasAvailable ? m_releases[i] : Release();
}

void AppUpdater::skipAvailable()
{
    if (m_hasAvailable) storeSetting("skippedTag", m_available.tag);
}

// ── Installing ──

void AppUpdater::setState(const QString &state)
{
    if (m_state == state) return;
    m_state = state;
    emit changed();
}

void AppUpdater::fail(const QString &message)
{
    cleanupDownload();
    m_failure = message;
    m_state = "failed";
    emit changed();
}

void AppUpdater::clearFailure()
{
    if (m_state == "failed") setState("idle");
}

void AppUpdater::cleanupDownload()
{
    if (m_download) {
        m_download->disconnect(this);
        m_download->abort();
        m_download->deleteLater();
        m_download = nullptr;
    }
    m_temp.reset();   // removes the partial file
}

void AppUpdater::install(bool relaunchAfter)
{
    if (installing() || !m_hasAvailable) return;
    m_installing = m_available;
    m_assets = signedAppImage(m_installing);
    m_relaunchAfter = relaunchAfter;
    m_cancelled = false;
    m_failure.clear();
    m_progress = 0;
    emit progressChanged();
    emit installStarted();

    if (!m_assets.valid) {
        fail("This release has no signed AppImage, so it can't be installed automatically. Download it from the release page.");
        return;
    }
    // Never a downgrade, whatever the list says (the signature binds the
    // version below; this binds it to "newer than what runs")
    if (!(m_installing.version() > AppVersion::parse(QCoreApplication::applicationVersion()))) {
        fail("This release isn't newer than the DSPi Console you have, so it was not installed.");
        return;
    }
    if (m_publicKey.size() != Ed25519Verifier::PublicKeySize) {
        fail("This build of DSPi Console has no release key, so it can't check an update. Download it from the release page.");
        return;
    }
    if (!canReplace()) {
        fail("DSPi Console can't replace itself where it is. Move the AppImage to a folder you can write to, such as ~/.local/bin, then try again.");
        return;
    }
    if (!trustedUrl(m_assets.image.url) || !trustedUrl(m_assets.signature.url)) {
        fail("The release's download address isn't secure, so it was not used.");
        return;
    }

    // Beside the AppImage, so the final swap is a rename on one filesystem
    m_target = appImagePath();
    m_temp.reset(new QTemporaryFile(QFileInfo(m_target).absolutePath() + "/.DSPi-Console-update-XXXXXX"));
    if (!m_temp->open()) {
        const QString why = m_temp->errorString();
        fail(QString("The update couldn't be written to disk (%1).").arg(why));
        return;
    }
    m_written = 0;
    setState("downloading");

    // The signature first: it is small, and without it nothing is installed
    m_signatureText.clear();
    QNetworkReply *sig = m_net.get(request(m_assets.signature.url, "application/octet-stream"));
    m_download = sig;
    connect(sig, &QNetworkReply::readyRead, this, [this, sig]() {
        m_signatureText += sig->readAll();
        if (m_signatureText.size() > 4096) fail("The release's signature file isn't valid.");
    });
    connect(sig, &QNetworkReply::finished, this, [this, sig]() {
        QNetworkReply *reply = sig;
        if (m_download != reply) return;
        reply->deleteLater();
        m_download = nullptr;
        if (m_cancelled) return;
        if (reply->error() != QNetworkReply::NoError || !describe(reply).isEmpty()) {
            fail("The download failed. " + describe(reply));
            return;
        }
        m_signatureText += reply->readAll();
        downloadImage();
    });
}

void AppUpdater::downloadImage()
{
    QNetworkReply *image = m_net.get(request(m_assets.image.url, "application/octet-stream"));
    m_download = image;
    connect(image, &QNetworkReply::readyRead, this, [this, image]() {
        const QByteArray chunk = image->readAll();
        if (m_temp->write(chunk) != chunk.size()) {
            fail(QString("The update couldn't be written to disk (%1).").arg(m_temp->errorString()));
            return;
        }
        m_written += chunk.size();
    });
    connect(image, &QNetworkReply::downloadProgress, this, [this](qint64 received, qint64 total) {
        if (total <= 0 && m_assets.image.size > 0) total = m_assets.image.size;
        if (total <= 0) return;
        const double p = qBound(0.0, double(received) / double(total), 1.0);
        if (p - m_progress >= 0.005 || p >= 1.0) {
            m_progress = p;
            emit progressChanged();
        }
    });
    connect(image, &QNetworkReply::finished, this, &AppUpdater::imageFinished);
}

void AppUpdater::imageFinished()
{
    QNetworkReply *reply = m_download;
    if (!reply) return;
    reply->deleteLater();
    m_download = nullptr;
    if (m_cancelled) return;
    if (reply->error() == QNetworkReply::OperationCanceledError) {
        fail("The download stalled. Check the internet connection and try again.");
        return;
    }
    if (reply->error() != QNetworkReply::NoError || !describe(reply).isEmpty()) {
        fail("The download failed. " + describe(reply));
        return;
    }
    const QByteArray rest = reply->readAll();
    if (!rest.isEmpty()) {
        if (m_temp->write(rest) != rest.size()) {
            fail(QString("The update couldn't be written to disk (%1).").arg(m_temp->errorString()));
            return;
        }
        m_written += rest.size();
    }
    const qint64 expected = reply->header(QNetworkRequest::ContentLengthHeader).toLongLong();
    if ((expected > 0 && m_written != expected) || (m_assets.image.size > 0 && m_written != m_assets.image.size)) {
        fail("The download was cut short. Check the internet connection and try again.");
        return;
    }
    m_progress = 1;
    emit progressChanged();
    verifyAndInstall();
}

void AppUpdater::verifyAndInstall()
{
    setState("verifying");
    if (!m_temp->flush()) {
        fail(QString("The update couldn't be written to disk (%1).").arg(m_temp->errorString()));
        return;
    }
    // Read back from disk, so what is installed is exactly what was checked
    const QString path = m_temp->fileName();
    const QByteArray signature = QByteArray::fromBase64(m_signatureText.trimmed());
    const QByteArray key = m_publicKey;
    const QByteArray sha256 = sha256FromDigest(m_assets.image.digest);
    const QString tag = m_installing.tag;
    auto error = std::make_shared<QString>();

    QThread *worker = QThread::create([path, signature, key, sha256, tag, error]() {
        QFile file(path);
        if (!file.open(QIODevice::ReadOnly)) {
            *error = QString("The update couldn't be read back (%1).").arg(file.errorString());
            return;
        }
        // An AppImage (type 2): an ELF executable with "AI\x02" at byte 8
        const QByteArray head = file.peek(16);
        if (head.size() < 16 || !head.startsWith("\x7f" "ELF") || head.mid(8, 3) != QByteArray("AI\x02", 3)) {
            *error = "The download isn't a DSPi Console AppImage, so it was discarded.";
            return;
        }
        QCryptographicHash hash(QCryptographicHash::Sha256);
        QByteArray buffer(1 << 20, Qt::Uninitialized);
        for (;;) {
            const qint64 n = file.read(buffer.data(), buffer.size());
            if (n < 0) {
                *error = QString("The update couldn't be read back (%1).").arg(file.errorString());
                return;
            }
            if (n == 0) break;
            hash.addData(buffer.constData(), int(n));
        }
        const QByteArray digest = hash.result();
        if (!sha256.isEmpty() && digest != sha256) {
            *error = "The download doesn't match the checksum GitHub publishes for it, so it was discarded.";
            return;
        }
        // The signature covers this file's digest and the version the release
        // is published as: a genuine older AppImage under a newer tag fails
        if (!Ed25519Verifier::verify(signedStatement(tag, digest), signature, key))
            *error = "The download's signature doesn't match this release, so it was discarded.";
    });
    connect(worker, &QThread::finished, this, [this, worker, error]() {
        worker->deleteLater();
        finishInstall(*error);
    });
    worker->start();
}

void AppUpdater::finishInstall(const QString &error)
{
    if (m_cancelled || !m_temp) return;
    if (!error.isEmpty()) {
        fail(error);
        return;
    }
    // Executable as the copy it replaces, then swapped in with one rename.
    // The running copy keeps its mount of the old file until it exits.
    QFile::Permissions perms = QFileInfo(m_target).permissions()
        | QFile::ExeOwner | QFile::ReadOwner | QFile::WriteOwner;
    const QString temp = m_temp->fileName();
    if (!m_temp->setPermissions(perms) || fsync(m_temp->handle()) != 0) {
        fail(QString("The update couldn't be written to disk (%1).").arg(m_temp->errorString()));
        return;
    }
    m_temp->close();
    if (::rename(QFile::encodeName(temp).constData(), QFile::encodeName(m_target).constData()) != 0) {
        fail(QString("The update couldn't replace DSPi Console (%1).").arg(QString::fromLocal8Bit(strerror(errno))));
        return;
    }
    m_temp->setAutoRemove(false);
    m_temp.reset();

    const AppVersion v = m_installing.version();
    m_installedVersion = v.valid ? v.description() : m_installing.tag;
    m_state = "ready";
    emit changed();
    if (m_relaunchAfter) relaunch();
}

void AppUpdater::cancelInstall()
{
    if (m_state != "downloading") return;
    m_cancelled = true;
    cleanupDownload();
    setState("idle");
}

// ── Relaunch ──

void AppUpdater::relaunch()
{
    if (m_state != "ready") return;
    m_relaunch = true;
    emit changed();
    emit quitRequested();
}

void AppUpdater::quitCancelled()
{
    if (!m_relaunch) return;
    m_relaunch = false;
    emit changed();
}

QProcessEnvironment AppUpdater::relaunchEnvironment(const QProcessEnvironment &env, const QString &appDir)
{
    QProcessEnvironment out = env;
    // The new runtime sets these afresh
    for (const char *key : {"APPIMAGE", "APPDIR", "ARGV0", "OWD"}) out.remove(key);
    if (appDir.isEmpty()) return out;
    const QString root = QDir::cleanPath(appDir);
    for (const QString &key : out.keys()) {
        const QString value = out.value(key);
        if (!value.contains(root)) continue;
        // Keep a search path's other entries; drop anything else that points in
        QStringList kept;
        for (const QString &part : value.split(':')) {
            if (part != root && !part.startsWith(root + "/")) kept << part;
        }
        if (kept.join(':').isEmpty() || kept.join(':') == value) out.remove(key);
        else out.insert(key, kept.join(':'));
    }
    return out;
}

QStringList AppUpdater::relaunchArguments(qint64 pid, const QString &target, const QStringList &args)
{
    // This instance's own options (--profile, --no-usb, --link-port) go to
    // the new copy, or a second instance would come back as the default one
    QStringList out { "-c",
        "pid=$1; app=$2; shift 2; while kill -0 \"$pid\" 2>/dev/null; do sleep 0.2; done; exec \"$app\" \"$@\"",
        "dspi-relaunch", QString::number(pid), target };
    return out + args;
}

void AppUpdater::onAboutToQuit()
{
    if (!m_relaunch || m_target.isEmpty()) return;
    m_relaunch = false;
    // Reopen once this process has gone (it holds the device until then)
    const QProcessEnvironment env = QProcessEnvironment::systemEnvironment();
    QProcess helper;
    helper.setProgram("/bin/sh");
    helper.setArguments(relaunchArguments(QCoreApplication::applicationPid(), m_target,
                                          QCoreApplication::arguments().mid(1)));
    helper.setProcessEnvironment(relaunchEnvironment(env, env.value("APPDIR")));
    const QString owd = env.value("OWD");
    helper.setWorkingDirectory(!owd.isEmpty() && QFileInfo(owd).isDir() ? owd : QDir::homePath());
    helper.setStandardInputFile(QProcess::nullDevice());
    // Nothing of this process may reach the new copy: the AppImage runtime
    // hands the app a descriptor on its mount, and a copy inherited through
    // the helper kept the old version mounted (and its replaced file on disk)
    // for as long as the new one ran. This process is quitting, so marking
    // every descriptor close-on-exec costs it nothing.
    closeDescriptorsOnExec();
    helper.startDetached();
}

void AppUpdater::closeDescriptorsOnExec()
{
    QDir fds(QStringLiteral("/proc/self/fd"));
    const QStringList names = fds.entryList(QDir::Files | QDir::System | QDir::NoDotAndDotDot);
    for (const QString &name : names) {
        bool ok = false;
        const int fd = name.toInt(&ok);
        if (!ok || fd <= 2) continue;
        const int flags = ::fcntl(fd, F_GETFD);
        if (flags >= 0) ::fcntl(fd, F_SETFD, flags | FD_CLOEXEC);
    }
}
