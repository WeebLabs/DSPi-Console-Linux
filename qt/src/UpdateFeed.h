#pragma once

#include <QByteArray>
#include <QString>
#include <QUrl>
#include <QVector>

// Which DSPi Console release to offer, and which of its files the updater
// installs. Port of the macOS Console's AppUpdateChecker selection rules
// (FirmwareVersion, newestUpdate) with the Windows Console's tag filter.
namespace UpdateFeed {

// GitHub's list of this app's releases
inline const char *releasesUrl() { return "https://api.github.com/repos/WeebLabs/DSPi-Console-Linux/releases?per_page=30"; }

// Three numbers and a pre-release ordinal, as macOS's FirmwareVersion:
// beta 0 is a final release and sorts above every beta of its patch.
struct AppVersion {
    int major = 0, minor = 0, patch = 0;
    int beta = 0;          // 0 = final, 1..255 = beta N
    bool valid = false;

    // "1.1.7", "1.1.6-beta2", "v1.1.7-beta3". A missing patch reads as 0 and an
    // unrecognised suffix as a final release; invalid without a leading number.
    static AppVersion parse(const QString &text);
    // "1.1.7" or "1.1.7 beta 3", as the macOS Console words it
    QString description() const;
    int compare(const AppVersion &other) const;
    bool operator<(const AppVersion &o) const { return compare(o) < 0; }
    bool operator>(const AppVersion &o) const { return compare(o) > 0; }
    bool operator==(const AppVersion &o) const { return compare(o) == 0; }
};

struct Asset {
    QString name;
    QUrl url;              // browser_download_url
    QString digest;        // "sha256:<hex>" when GitHub publishes one
    qint64 size = 0;
};

struct Release {
    QString tag;
    QString htmlUrl;
    bool draft = false;
    QVector<Asset> assets;

    // The version a tag names. Only "v1.2.3", "v1.2.3-betaN" and either with
    // "-hotfix" count (as on Windows): any other tag is invalid and never
    // offered, since the parser would read "-rc1" or an unnumbered "-beta"
    // as a final release.
    AppVersion version() const;
    // The release's web page; empty unless it is an https address
    QUrl page() const;
};

// Decodes GitHub's release list; ok is false when it isn't one
QVector<Release> parseReleases(const QByteArray &json, bool *ok = nullptr);

// Index of the newest release worth offering over `current`, or -1. With
// includeBetas off only finals are offered, to someone already on a beta as
// well. Judged from the tag, because betas are published as full releases.
// Drafts and tags outside the release scheme are skipped.
int newestUpdate(const QVector<Release> &releases, const AppVersion &current, bool includeBetas);

// The release's AppImage and its detached signature, matched by name:
// "DSPi-Console-<tag>-x86_64.AppImage" and that name plus ".sig".
struct SignedAppImage {
    Asset image;
    Asset signature;
    bool valid = false;
};
SignedAppImage signedAppImage(const Release &release);

// The SHA-256 a digest field publishes ("sha256:<hex>"); empty for anything else
QByteArray sha256FromDigest(const QString &digest);

} // namespace UpdateFeed
