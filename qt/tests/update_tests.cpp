// Tests for Software Update: version ordering, which release is offered
// (ported from the macOS AppUpdateCheckerTests and the Windows
// AppUpdateTests), the Ed25519 release signature, and the AppImage install
// path end to end against a local feed of file:// URLs.
//
// Plain QtCore, no test framework: run by ctest (`ctest --test-dir qt/build`).

#include "AppUpdater.h"
#include "Ed25519.h"
#include "UpdateFeed.h"

#include <QCoreApplication>
#include <QDir>
#include <QEventLoop>
#include <QFile>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QProcess>
#include <QSettings>
#include <QTemporaryDir>
#include <QTimer>

#include <cstdio>
#include <functional>

using namespace UpdateFeed;

static int g_failures = 0;
static int g_checks = 0;
static const char *g_test = "";

#define CHECK(cond) do { g_checks++; if (!(cond)) { g_failures++; \
    std::fprintf(stderr, "FAIL %s (%s:%d): %s\n", g_test, __FILE__, __LINE__, #cond); } } while (0)
#define CHECK_EQ(a, b) do { g_checks++; const auto va = (a); const auto vb = (b); if (!(va == vb)) { g_failures++; \
    std::fprintf(stderr, "FAIL %s (%s:%d): %s == %s\n    got \"%s\", expected \"%s\"\n", g_test, __FILE__, __LINE__, #a, #b, \
                 qPrintable(QVariant(va).toString()), qPrintable(QVariant(vb).toString())); } } while (0)

static void run(const char *name, const std::function<void()> &test)
{
    g_test = name;
    const int before = g_failures;
    test();
    std::printf("%s %s\n", g_failures == before ? "ok  " : "FAIL", name);
}

// ── Releases ──

static Release release(const QString &tag, bool draft = false, const QStringList &assets = {})
{
    Release r;
    r.tag = tag;
    r.htmlUrl = "https://github.com/WeebLabs/DSPi-Console-Linux/releases/tag/" + tag;
    r.draft = draft;
    for (const QString &a : assets)
        r.assets.append({a, QUrl("https://github.com/WeebLabs/DSPi-Console-Linux/releases/download/" + tag + "/" + a), QString(), 0});
    return r;
}

static QString offered(const QStringList &tags, const QString &current, bool includeBetas = true)
{
    QVector<Release> list;
    for (const QString &t : tags) list.append(release(t));
    const int i = newestUpdate(list, AppVersion::parse(current), includeBetas);
    return i < 0 ? QString() : list[i].tag;
}

static void versionTests()
{
    run("versions parse the tag spelling", [] {
        const AppVersion v = AppVersion::parse("1.1.7-beta3");
        CHECK(v.valid);
        CHECK_EQ(v.major, 1); CHECK_EQ(v.minor, 1); CHECK_EQ(v.patch, 7); CHECK_EQ(v.beta, 3);
        CHECK(AppVersion::parse("v1.1.6") == AppVersion::parse("1.1.6"));
        CHECK(AppVersion::parse("1.2") == AppVersion::parse("1.2.0"));
        CHECK(!AppVersion::parse("nightly").valid);
        CHECK(!AppVersion::parse("").valid);
        CHECK_EQ(AppVersion::parse("1.1.7-beta3").description(), QString("1.1.7 beta 3"));
        CHECK_EQ(AppVersion::parse("1.1.7").description(), QString("1.1.7"));
    });
    run("a final outranks every beta of its patch", [] {
        CHECK(AppVersion::parse("1.1.7") > AppVersion::parse("1.1.7-beta3"));
        CHECK(AppVersion::parse("1.1.7-beta1") > AppVersion::parse("1.1.6"));
        CHECK(AppVersion::parse("1.1.6-beta10") > AppVersion::parse("1.1.6-beta9"));
        CHECK(AppVersion::parse("1.2.0") > AppVersion::parse("1.1.9"));
        CHECK(AppVersion::parse("1.1.10") > AppVersion::parse("1.1.9"));
    });
}

static void feedTests()
{
    run("including betas offers the newest of either", [] {
        CHECK_EQ(offered({"v1.1.6-beta4", "v1.1.5"}, "1.1.5"), QString("v1.1.6-beta4"));
        CHECK_EQ(offered({"v1.1.7-beta1", "v1.1.6", "v1.1.5"}, "1.1.5"), QString("v1.1.7-beta1"));
        CHECK_EQ(offered({"v1.1.7-beta1", "v1.1.6"}, "1.1.6"), QString("v1.1.7-beta1"));
    });
    run("without betas only finals are offered", [] {
        CHECK_EQ(offered({"v1.1.6-beta4", "v1.1.5"}, "1.1.5", false), QString());
        CHECK_EQ(offered({"v1.1.7-beta1", "v1.1.6", "v1.1.5"}, "1.1.5", false), QString("v1.1.6"));
        // Someone already on a beta who turns betas off waits for the final
        CHECK_EQ(offered({"v1.1.7-beta2", "v1.1.7-beta1"}, "1.1.7-beta1", false), QString());
        CHECK_EQ(offered({"v1.1.7", "v1.1.7-beta2"}, "1.1.7-beta1", false), QString("v1.1.7"));
    });
    run("a beta user is offered newer betas and the final", [] {
        CHECK_EQ(offered({"v1.1.6-beta4", "v1.1.6-beta3"}, "1.1.6-beta3"), QString("v1.1.6-beta4"));
        CHECK_EQ(offered({"v1.1.6", "v1.1.6-beta4"}, "1.1.6-beta4"), QString("v1.1.6"));
        CHECK_EQ(offered({"v1.1.7-beta3", "v1.1.7-beta2", "v1.1.6-beta4"}, "1.1.6-beta4"), QString("v1.1.7-beta3"));
    });
    run("nothing newer offers nothing", [] {
        CHECK_EQ(offered({"v1.1.6-beta4", "v1.1.6-beta3", "v1.1.5"}, "1.1.6-beta4"), QString());
        CHECK_EQ(offered({}, "1.1.6"), QString());
        CHECK_EQ(offered({"v1.1.6"}, "1.1.6"), QString());
    });
    run("a double-digit beta sorts above a single-digit one", [] {
        CHECK_EQ(offered({"v1.1.6-beta9", "v1.1.6-beta10"}, "1.1.6-beta2"), QString("v1.1.6-beta10"));
    });
    run("tags outside the release scheme are never offered", [] {
        // The parser alone reads these as finals; the tag filter (Windows) skips them
        CHECK_EQ(offered({"v1.1.7-rc1", "v1.1.7-alpha2", "v1.1.7-beta", "v1.1.7a"}, "1.1.6"), QString());
        CHECK_EQ(offered({"v1.1.7-beta", "v1.1.7-rc1"}, "1.1.6-beta4"), QString());
        CHECK_EQ(offered({"v1.1.7-beta0", "v1.1.7-beta01"}, "1.1.6"), QString());
        CHECK_EQ(offered({"v1.1.7-hotfix", "v1.1.6"}, "1.1.6"), QString("v1.1.7-hotfix"));
        CHECK_EQ(offered({"v1.1.7-beta2-hotfix"}, "1.1.7-beta1"), QString("v1.1.7-beta2-hotfix"));
    });
    run("drafts and tags without a version are ignored", [] {
        const QVector<Release> list = {release("v1.1.7", true), release("nightly"), release("v1.1.6")};
        const int i = newestUpdate(list, AppVersion::parse("1.1.5"), true);
        CHECK(i >= 0);
        CHECK_EQ(list.value(i).tag, QString("v1.1.6"));
    });
    run("only an https release page is opened", [] {
        CHECK(release("v1.1.7").page().isValid());
        Release r = release("v1.1.7");
        r.htmlUrl = "file:///usr/bin/xterm";
        CHECK(!r.page().isValid());
        r.htmlUrl = "not a url";
        CHECK(!r.page().isValid());
    });
    run("decodes GitHub's release JSON", [] {
        const QByteArray json = R"([{"tag_name":"v1.1.6-beta4","html_url":"https://github.com/WeebLabs/DSPi-Console-Linux/releases/tag/v1.1.6-beta4","draft":false,"prerelease":false,
            "assets":[{"name":"DSPi-Console-v1.1.6-beta4-x86_64.AppImage","size":36399608,"digest":"sha256:58cd1d257575099d81a1b2a2b1c9aeb1e1a73b4755c60b92a5d5b196d1e64ee7",
            "browser_download_url":"https://github.com/WeebLabs/DSPi-Console-Linux/releases/download/v1.1.6-beta4/DSPi-Console-v1.1.6-beta4-x86_64.AppImage"}]},
            {"tag_name":"v1.1.5","html_url":"https://example.com"}])";
        bool ok = false;
        const QVector<Release> list = parseReleases(json, &ok);
        CHECK(ok);
        CHECK_EQ(list.size(), 2);
        CHECK(list[0].version() == AppVersion::parse("1.1.6-beta4"));
        CHECK_EQ(list[0].assets.size(), 1);
        CHECK_EQ(list[0].assets.value(0).size, qint64(36399608));
        CHECK(list[0].assets.value(0).url.toString().endsWith("/DSPi-Console-v1.1.6-beta4-x86_64.AppImage"));
        CHECK_EQ(sha256FromDigest(list[0].assets.value(0).digest).toHex(),
                 QByteArray("58cd1d257575099d81a1b2a2b1c9aeb1e1a73b4755c60b92a5d5b196d1e64ee7"));
        CHECK(list[1].assets.isEmpty());
        parseReleases("{\"message\":\"API rate limit exceeded\"}", &ok);
        CHECK(!ok);
    });
    run("only the release's AppImage with its signature can be installed", [] {
        const QString image = "DSPi-Console-v1.1.7-x86_64.AppImage";
        const SignedAppImage s = signedAppImage(release("v1.1.7", false, {"dspi-console_1.1.7_amd64.deb", image, image + ".sig"}));
        CHECK(s.valid);
        CHECK_EQ(s.image.name, image);
        CHECK_EQ(s.signature.name, image + ".sig");
        CHECK(!signedAppImage(release("v1.1.7", false, {image})).valid);
        CHECK(!signedAppImage(release("v1.1.7", false, {"Other.AppImage", "Other.AppImage.sig"})).valid);
        CHECK(!signedAppImage(release("v1.1.7", false, {"DSPi-Console-v1.1.6-x86_64.AppImage", "DSPi-Console-v1.1.6-x86_64.AppImage.sig"})).valid);
    });
    run("digests other than SHA-256 are not used", [] {
        CHECK(sha256FromDigest("sha1:0123").isEmpty());
        CHECK(sha256FromDigest("sha256:xyz").isEmpty());
        CHECK(sha256FromDigest("").isEmpty());
    });
}

// ── Signature ──

static QByteArray hex(const char *h) { return QByteArray::fromHex(h); }

// RFC 8032 section 7.1, tests 1 and 2
static const QByteArray rfc1Key = hex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
static const QByteArray rfc1Sig = hex("e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b");
static const QByteArray rfc2Key = hex("3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c");
static const QByteArray rfc2Sig = hex("92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00");

// A throwaway key, and signatures OpenSSL made with it
// (openssl pkeyutl -sign -rawin), over fakeAppImage() and pattern()
static const QByteArray testKey = QByteArray::fromBase64("deed9qUVSkDCfH2VJ0db+r83OS5ZD6BtUgEkIjENblo=");
static const QByteArray testImageSig = "5kQLkLmZxhbw166uB18Mv6SpkmtgqEFdGPnh+8WFkL9r4J0UP90r/cTpdcQ2L45tVBbv3qAT5VqBMQ1RBko2Cg==";
static const QByteArray testImageSha256 = "4d99c0e87f81d6cc2897a2c4cb561f4aeed56a075fc374dce8826e18af2c029b";
static const QByteArray testPatternSig = "WrbeF/BzP22fjM0R+qy++Zhpepj1nh8ZNIAk6HUQrha8uVs/tSF3aFjDUYpYPJVgzqSAYGE9rqv3wPM7uiGsBg==";

// Another throwaway key, and the release statement it signed for
// fakeAppImage() as v1.1.7-beta3 (AppUpdater::signedStatement; made with
// openssl pkeyutl -sign -rawin, as packaging/linux/update-signing.sh does)
static const QByteArray updateKey = QByteArray::fromBase64("xZjVa/miD6wCSz85Yui0x7bnOZxThWISs99mLW2aBRI=");
static const QByteArray updateSig = "kZjjFCZSnLINJbGgPZWnEIA1MagJe21DtR6SfimHn7O63fR2uizy8QlVuLefuhJxkSIYbEViKqfnSyzEh316AQ==";

static QByteArray fakeAppImage()
{
    QByteArray b("\x7f" "ELF\x02\x01\x01\x00" "AI\x02", 11);
    b.append(QByteArray(5, '\0'));
    for (int i = 0; i < 3000; i++) b.append("DSPi Console v1.1.7-beta3 test image\n");
    return b;
}

static QByteArray pattern()
{
    QByteArray b;
    for (int i = 0; i < 1000; i++) b.append(char((i * 7 + 3) % 256));
    return b;
}

static void signatureTests()
{
    run("the RFC 8032 vectors verify", [] {
        CHECK(Ed25519Verifier::verify(QByteArray(), rfc1Sig, rfc1Key));
        CHECK(Ed25519Verifier::verify(hex("72"), rfc2Sig, rfc2Key));
    });
    run("signatures OpenSSL made verify", [] {
        CHECK(Ed25519Verifier::verify(fakeAppImage(), QByteArray::fromBase64(testImageSig), testKey));
        CHECK(Ed25519Verifier::verify(pattern(), QByteArray::fromBase64(testPatternSig), testKey));
    });
    run("a message fed in pieces verifies as a whole", [] {
        const QByteArray data = fakeAppImage();
        Ed25519Verifier v;
        CHECK(v.begin(QByteArray::fromBase64(testImageSig), testKey));
        for (int i = 0; i < data.size(); i += 4093) v.addData(data.mid(i, 4093));
        CHECK(v.finish());
    });
    run("anything else fails", [] {
        CHECK(!Ed25519Verifier::verify(hex("73"), rfc2Sig, rfc2Key));
        CHECK(!Ed25519Verifier::verify(hex("72"), rfc2Sig, rfc1Key));
        QByteArray flipped = rfc2Sig;
        flipped[10] = char(flipped[10] ^ 1);
        CHECK(!Ed25519Verifier::verify(hex("72"), flipped, rfc2Key));
        CHECK(!Ed25519Verifier::verify(hex("72"), QByteArray(10, 0), rfc2Key));
        CHECK(!Ed25519Verifier::verify(hex("72"), rfc2Sig, QByteArray(5, 0)));
        CHECK(!Ed25519Verifier::verify(hex("72"), QByteArray(), rfc2Key));
        QByteArray image = fakeAppImage();
        image[image.size() / 2] = 'X';
        CHECK(!Ed25519Verifier::verify(image, QByteArray::fromBase64(testImageSig), testKey));
        CHECK(!Ed25519Verifier::verify(fakeAppImage(), QByteArray::fromBase64(testImageSig), rfc1Key));
    });
    run("a signature with S not reduced mod L is refused", [] {
        // S + L is the same scalar but a second encoding (malleability)
        static const unsigned char L[32] = {0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14,
                                            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10};
        QByteArray sig = rfc2Sig;
        int carry = 0;
        for (int i = 0; i < 32; i++) {
            const int sum = (unsigned char)sig[32 + i] + L[i] + carry;
            sig[32 + i] = char(sum & 0xff);
            carry = sum >> 8;
        }
        CHECK(!Ed25519Verifier::verify(hex("72"), sig, rfc2Key));
    });
    run("the release statement binds the version and the file", [] {
        const QByteArray digest = QByteArray::fromHex(testImageSha256);
        CHECK_EQ(QString(AppUpdater::signedStatement("v1.1.7-beta3", digest)),
                 QString("DSPi Console for Linux update\nversion: 1.1.7-beta3\nsha256: ") + testImageSha256 + "\n");
        CHECK(AppUpdater::signedStatement("1.1.7-Beta3", digest) == AppUpdater::signedStatement("v1.1.7-beta3", digest));
        CHECK(Ed25519Verifier::verify(AppUpdater::signedStatement("v1.1.7-beta3", digest), QByteArray::fromBase64(updateSig), updateKey));
        CHECK(!Ed25519Verifier::verify(AppUpdater::signedStatement("v1.1.8", digest), QByteArray::fromBase64(updateSig), updateKey));
        QByteArray other = digest;
        other[0] = char(other[0] ^ 1);
        CHECK(!Ed25519Verifier::verify(AppUpdater::signedStatement("v1.1.7-beta3", other), QByteArray::fromBase64(updateSig), updateKey));
    });
    run("the compiled-in release key is an Ed25519 public key", [] {
        const QByteArray key = AppUpdater::releaseKey();
        CHECK_EQ(key.size(), Ed25519Verifier::PublicKeySize);
        // A valid curve point: begin() refuses keys that aren't
        Ed25519Verifier v;
        CHECK(v.begin(rfc2Sig, key));
    });
}

// ── Relaunch environment ──

static void relaunchTests()
{
    run("the relaunched AppImage gets none of the old mount's paths", [] {
        QProcessEnvironment env;
        env.insert("APPIMAGE", "/home/u/.local/bin/DSPi-Console.AppImage");
        env.insert("APPDIR", "/tmp/.mount_DSPiabc");
        env.insert("ARGV0", "DSPi-Console.AppImage");
        env.insert("OWD", "/home/u");
        env.insert("PATH", "/tmp/.mount_DSPiabc/usr/bin:/usr/local/bin:/usr/bin");
        env.insert("LD_LIBRARY_PATH", "/tmp/.mount_DSPiabc/usr/lib");
        env.insert("QT_PLUGIN_PATH", "/tmp/.mount_DSPiabc/usr/plugins");
        env.insert("XDG_DATA_DIRS", "/tmp/.mount_DSPiabc/usr/share:/usr/share");
        env.insert("QT_QPA_PLATFORMTHEME", "xdgdesktopportal");
        env.insert("HOME", "/home/u");
        env.insert("ODD", "x/tmp/.mount_DSPiabc/y");
        const QProcessEnvironment out = AppUpdater::relaunchEnvironment(env, "/tmp/.mount_DSPiabc");
        CHECK(!out.contains("APPIMAGE"));
        CHECK(!out.contains("APPDIR"));
        CHECK(!out.contains("ARGV0"));
        CHECK(!out.contains("OWD"));
        CHECK_EQ(out.value("PATH"), QString("/usr/local/bin:/usr/bin"));
        CHECK(!out.contains("LD_LIBRARY_PATH"));
        CHECK(!out.contains("QT_PLUGIN_PATH"));
        CHECK_EQ(out.value("XDG_DATA_DIRS"), QString("/usr/share"));
        CHECK_EQ(out.value("QT_QPA_PLATFORMTHEME"), QString("xdgdesktopportal"));
        CHECK_EQ(out.value("HOME"), QString("/home/u"));
        CHECK(!out.contains("ODD"));
    });
}

static void relaunchArgumentTests()
{
    run("the relaunch keeps this instance's options", [] {
        const QStringList args = AppUpdater::relaunchArguments(4242, "/home/u/My Apps/DSPi.AppImage",
                                                               { "--profile", "peer one", "--no-usb", "--link-port", "8790" });
        // Run the helper with an exited pid and `echo` standing in for the app
        QStringList probe = args;
        probe[3] = "999999999";
        probe[4] = "/bin/echo";
        QProcess sh;
        sh.start("/bin/sh", probe);
        CHECK(sh.waitForFinished(5000));
        CHECK_EQ(QString::fromUtf8(sh.readAllStandardOutput()).trimmed(), QString("--profile peer one --no-usb --link-port 8790"));
        CHECK_EQ(args.mid(3, 2), QStringList({ "4242", "/home/u/My Apps/DSPi.AppImage" }));
    });
}

// ── Install, end to end against a local feed ──

struct Feed {
    QTemporaryDir dir;
    QString appImage;        // the "running" AppImage

    QString path(const QString &name) const { return dir.filePath(name); }
    void write(const QString &name, const QByteArray &data) const
    {
        QFile f(path(name));
        f.open(QIODevice::WriteOnly);
        f.write(data);
    }
    // A release list of one release with the given assets (name -> digest)
    void publish(const QString &tag, const QList<QPair<QString, QString>> &assets) const
    {
        QJsonArray list;
        QJsonArray files;
        for (const auto &a : assets) {
            QJsonObject o{{"name", a.first}, {"browser_download_url", QUrl::fromLocalFile(path(a.first)).toString()}};
            if (!a.second.isEmpty()) o.insert("digest", a.second);
            files.append(o);
        }
        list.append(QJsonObject{{"tag_name", tag}, {"html_url", "https://github.com/WeebLabs/DSPi-Console-Linux/releases/tag/" + tag},
                                {"draft", false}, {"assets", files}});
        list.append(QJsonObject{{"tag_name", "v1.1.6-beta4"}, {"html_url", "https://github.com/WeebLabs/DSPi-Console-Linux/releases/tag/v1.1.6-beta4"}});
        write("releases.json", QJsonDocument(list).toJson());
        QSettings s;
        s.setValue("softwareUpdate/feedURLOverride", QUrl::fromLocalFile(path("releases.json")).toString());
    }
};

static bool waitFor(const std::function<bool()> &done, int ms = 10000)
{
    QEventLoop loop;
    QTimer poll, limit;
    QObject::connect(&poll, &QTimer::timeout, &loop, [&] { if (done()) loop.quit(); });
    QObject::connect(&limit, &QTimer::timeout, &loop, &QEventLoop::quit);
    poll.start(5);
    limit.start(ms);
    if (!done()) loop.exec();
    return done();
}

static QByteArray readFile(const QString &path)
{
    QFile f(path);
    return f.open(QIODevice::ReadOnly) ? f.readAll() : QByteArray();
}

// Checks against the feed and installs what it offers; returns the final state
static QString checkAndInstall(AppUpdater &u, bool *offered = nullptr)
{
    bool found = false, upToDate = false;
    const auto c1 = QObject::connect(&u, &AppUpdater::updateFound, [&] { found = true; });
    const auto c2 = QObject::connect(&u, &AppUpdater::upToDate, [&] { upToDate = true; });
    u.checkInteractively();
    waitFor([&] { return found || upToDate; });
    QObject::disconnect(c1);
    QObject::disconnect(c2);
    if (offered) *offered = found;
    if (!found) return "none";
    u.install(false);
    waitFor([&] { return u.installState() == "ready" || u.installState() == "failed"; });
    return u.installState();
}

static void installTests()
{
    const QString tag = "v1.1.7-beta3";
    const QString image = "DSPi-Console-" + tag + "-x86_64.AppImage";
    const QByteArray oldImage("\x7f" "ELF old copy", 12);

    auto prepare = [&](Feed &feed) {
        feed.appImage = feed.path("DSPi-Console.AppImage");
        feed.write("DSPi-Console.AppImage", oldImage);
        QFile::setPermissions(feed.appImage, QFile::ReadOwner | QFile::WriteOwner | QFile::ExeOwner | QFile::ReadGroup | QFile::ExeGroup);
        qputenv("APPIMAGE", feed.appImage.toLocal8Bit());
        feed.write(image, fakeAppImage());
    };

    run("an AppImage with a good signature and checksum is installed in place", [&] {
        Feed feed;
        prepare(feed);
        feed.write(image + ".sig", updateSig + "\n");
        feed.publish(tag, {{image, "sha256:" + QString(testImageSha256)}, {image + ".sig", ""}});
        AppUpdater u;
        u.setPublicKey(updateKey);
        CHECK_EQ(u.installKind(), QString("appimage"));
        CHECK(u.canReplace());
        bool offered = false;
        CHECK_EQ(checkAndInstall(u, &offered), QString("ready"));
        CHECK(offered);
        CHECK_EQ(u.availableVersion(), QString("1.1.7 beta 3"));
        CHECK_EQ(u.installedVersion(), QString("1.1.7 beta 3"));
        CHECK(readFile(feed.appImage) == fakeAppImage());
        CHECK(QFileInfo(feed.appImage).isExecutable());
        CHECK(QFileInfo(feed.appImage).permissions() & QFile::ReadGroup);
        // Nothing left behind beside it
        CHECK_EQ(QDir(feed.dir.path()).entryList(QDir::Files | QDir::Hidden).filter(".DSPi-Console-update").size(), 0);
    });
    run("a bad signature leaves the running copy alone", [&] {
        Feed feed;
        prepare(feed);
        feed.write(image + ".sig", testPatternSig);
        feed.publish(tag, {{image, ""}, {image + ".sig", ""}});
        AppUpdater u;
        u.setPublicKey(updateKey);
        CHECK_EQ(checkAndInstall(u), QString("failed"));
        CHECK(u.failure().contains("signature"));
        CHECK(readFile(feed.appImage) == oldImage);
        CHECK_EQ(QDir(feed.dir.path()).entryList(QDir::Files | QDir::Hidden).filter(".DSPi-Console-update").size(), 0);
    });
    run("a file signed with another key is refused", [&] {
        Feed feed;
        prepare(feed);
        feed.write(image + ".sig", updateSig);
        feed.publish(tag, {{image, ""}, {image + ".sig", ""}});
        AppUpdater u;   // the compiled-in release key, not the test key
        CHECK_EQ(checkAndInstall(u), QString("failed"));
        CHECK(readFile(feed.appImage) == oldImage);
    });
    run("a genuine AppImage published as another version is refused", [&] {
        // Someone who can publish releases but has no key re-tags an older
        // signed AppImage as v1.1.8: its statement names 1.1.7-beta3
        Feed feed;
        prepare(feed);
        const QString newer = "DSPi-Console-v1.1.8-x86_64.AppImage";
        feed.write(newer, fakeAppImage());
        feed.write(newer + ".sig", updateSig);
        feed.publish("v1.1.8", {{newer, ""}, {newer + ".sig", ""}});
        AppUpdater u;
        u.setPublicKey(updateKey);
        bool offered = false;
        CHECK_EQ(checkAndInstall(u, &offered), QString("failed"));
        CHECK(offered);
        CHECK(u.failure().contains("signature"));
        CHECK(readFile(feed.appImage) == oldImage);
    });
    run("an installed update is not offered again and Install does not run twice", [&] {
        Feed feed;
        prepare(feed);
        feed.write(image + ".sig", updateSig);
        feed.publish(tag, {{image, ""}, {image + ".sig", ""}});
        AppUpdater u;
        u.setPublicKey(updateKey);
        CHECK_EQ(checkAndInstall(u), QString("ready"));
        // Waiting for the relaunch counts as installing (macOS
        // .waitingForQuit): the automatic checks and the offer stand down
        CHECK(u.installing());
        bool found = false, started = false;
        QObject::connect(&u, &AppUpdater::updateFound, [&] { found = true; });
        QObject::connect(&u, &AppUpdater::installStarted, [&] { started = true; });
        u.checkInteractively();
        CHECK(started);
        CHECK(!found);
        u.install(false);
        CHECK_EQ(u.installState(), QString("ready"));
    });
    run("with a local feed only https and local files are fetched", [&] {
        Feed feed;
        prepare(feed);
        QJsonArray files;
        files.append(QJsonObject{{"name", image}, {"browser_download_url", "ftp://example.invalid/" + image}});
        files.append(QJsonObject{{"name", image + ".sig"}, {"browser_download_url", "http://example.invalid/" + image + ".sig"}});
        QJsonArray list;
        list.append(QJsonObject{{"tag_name", tag}, {"html_url", "https://github.com/WeebLabs/DSPi-Console-Linux/releases/tag/" + tag},
                                {"draft", false}, {"assets", files}});
        feed.write("releases.json", QJsonDocument(list).toJson());
        QSettings().setValue("softwareUpdate/feedURLOverride", QUrl::fromLocalFile(feed.path("releases.json")).toString());
        AppUpdater u;
        u.setPublicKey(updateKey);
        CHECK_EQ(checkAndInstall(u), QString("failed"));
        CHECK(u.failure().contains("secure"));
    });
    run("a checksum mismatch is refused", [&] {
        Feed feed;
        prepare(feed);
        feed.write(image + ".sig", updateSig);
        feed.publish(tag, {{image, "sha256:" + QString(64, '0')}, {image + ".sig", ""}});
        AppUpdater u;
        u.setPublicKey(updateKey);
        CHECK_EQ(checkAndInstall(u), QString("failed"));
        CHECK(u.failure().contains("checksum"));
        CHECK(readFile(feed.appImage) == oldImage);
    });
    run("a release without a signature is only offered, never installed", [&] {
        Feed feed;
        prepare(feed);
        feed.publish(tag, {{image, ""}});
        AppUpdater u;
        u.setPublicKey(updateKey);
        bool offered = false;
        CHECK_EQ(checkAndInstall(u, &offered), QString("failed"));
        CHECK(offered);
        CHECK(!u.canInstall());
        CHECK(readFile(feed.appImage) == oldImage);
    });
    run("an AppImage in a folder it can't write to is not replaced", [&] {
        Feed feed;
        prepare(feed);
        feed.write(image + ".sig", updateSig);
        feed.publish(tag, {{image, ""}, {image + ".sig", ""}});
        QFile::setPermissions(feed.dir.path(), QFile::ReadOwner | QFile::ExeOwner);
        AppUpdater u;
        u.setPublicKey(updateKey);
        CHECK(!u.canReplace());
        CHECK_EQ(checkAndInstall(u), QString("failed"));
        QFile::setPermissions(feed.dir.path(), QFile::ReadOwner | QFile::WriteOwner | QFile::ExeOwner);
        CHECK(readFile(feed.appImage) == oldImage);
    });
    run("turning betas off judges the last list again without a check", [&] {
        Feed feed;
        prepare(feed);
        feed.publish(tag, {});
        AppUpdater u;
        u.setIncludeBetas(true);
        bool offered = false;
        checkAndInstall(u, &offered);
        CHECK(offered);
        CHECK(u.available());
        u.setIncludeBetas(false);
        CHECK(!u.available());
        u.setIncludeBetas(true);
        CHECK(u.available());
    });
    run("betas are included and checks automatic by default", [&] {
        QSettings().remove("softwareUpdate");
        AppUpdater u;
        CHECK(u.includeBetas());
        CHECK(u.checkAutomatically());
    });
    run("outside an AppImage nothing can be replaced", [&] {
        qunsetenv("APPIMAGE");
        AppUpdater u;
        CHECK(u.installKind() != QString("appimage"));
        CHECK(!u.canReplace());
    });
}

int main(int argc, char **argv)
{
    QCoreApplication app(argc, argv);
    QCoreApplication::setOrganizationName("DSPi-update-tests");
    QCoreApplication::setApplicationName("update-tests");
    QCoreApplication::setApplicationVersion("1.1.6-beta4");
    // Settings in a scratch folder, never the user's
    QTemporaryDir settingsDir;
    QSettings::setPath(QSettings::NativeFormat, QSettings::UserScope, settingsDir.path());
    QSettings::setPath(QSettings::IniFormat, QSettings::UserScope, settingsDir.path());

    versionTests();
    feedTests();
    signatureTests();
    relaunchTests();
    relaunchArgumentTests();
    installTests();

    std::printf("%d checks, %d failed\n", g_checks, g_failures);
    return g_failures == 0 ? 0 : 1;
}
