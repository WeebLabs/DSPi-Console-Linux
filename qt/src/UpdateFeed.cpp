#include "UpdateFeed.h"

#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QRegularExpression>
#include <tuple>

namespace UpdateFeed {

AppVersion AppVersion::parse(const QString &input)
{
    AppVersion v;
    QString text = input.trimmed();
    while (text.startsWith('v') || text.startsWith('V')) text.remove(0, 1);
    int end = 0;
    while (end < text.size() && (text[end].isDigit() || text[end] == '.')) end++;
    const QStringList fields = text.left(end).split('.');
    bool ok = false;
    v.major = fields.value(0).toInt(&ok);
    if (!ok) return AppVersion();
    v.minor = fields.value(1).toInt();
    v.patch = fields.value(2).toInt();
    QString suffix = text.mid(end).toLower();
    while (!suffix.isEmpty() && (suffix[0] == '-' || suffix[0] == '.' || suffix[0] == ' ')) suffix.remove(0, 1);
    if (suffix.startsWith("beta")) {
        int n = 4;
        while (n < suffix.size() && suffix[n].isDigit()) n++;
        v.beta = suffix.mid(4, n - 4).toInt();
    }
    v.valid = true;
    return v;
}

QString AppVersion::description() const
{
    const QString base = QString("%1.%2.%3").arg(major).arg(minor).arg(patch);
    return beta == 0 ? base : base + QString(" beta %1").arg(beta);
}

int AppVersion::compare(const AppVersion &o) const
{
    // Final is encoded as 0 but outranks every beta of its patch
    const auto key = [](const AppVersion &v) { return std::make_tuple(v.major, v.minor, v.patch, v.beta == 0 ? 256 : v.beta); };
    return key(*this) < key(o) ? -1 : key(o) < key(*this) ? 1 : 0;
}

AppVersion Release::version() const
{
    static const QRegularExpression pattern(QStringLiteral("^[vV]?\\d+\\.\\d+\\.\\d+(-beta[1-9]\\d*)?(-hotfix)?$"));
    return pattern.match(tag).hasMatch() ? AppVersion::parse(tag) : AppVersion();
}

QUrl Release::page() const
{
    const QUrl url(htmlUrl, QUrl::StrictMode);
    return url.isValid() && url.scheme() == "https" && !url.host().isEmpty() ? url : QUrl();
}

QVector<Release> parseReleases(const QByteArray &json, bool *ok)
{
    QVector<Release> list;
    const QJsonDocument doc = QJsonDocument::fromJson(json);
    if (ok) *ok = doc.isArray();
    for (const QJsonValue &item : doc.array()) {
        const QJsonObject o = item.toObject();
        Release r;
        r.tag = o.value("tag_name").toString();
        r.htmlUrl = o.value("html_url").toString();
        r.draft = o.value("draft").toBool(false);
        for (const QJsonValue &a : o.value("assets").toArray()) {
            const QJsonObject ao = a.toObject();
            r.assets.append({ao.value("name").toString(), QUrl(ao.value("browser_download_url").toString()),
                             ao.value("digest").toString(), qint64(ao.value("size").toDouble())});
        }
        if (!r.tag.isEmpty()) list.append(r);
    }
    return list;
}

int newestUpdate(const QVector<Release> &releases, const AppVersion &current, bool includeBetas)
{
    int best = -1;
    AppVersion bestVersion;
    for (int i = 0; i < releases.size(); i++) {
        const Release &r = releases[i];
        const AppVersion v = r.version();
        if (r.draft || !v.valid) continue;
        if (!includeBetas && v.beta != 0) continue;
        if (!(v > current)) continue;
        if (best < 0 || v > bestVersion) {
            best = i;
            bestVersion = v;
        }
    }
    return best;
}

SignedAppImage signedAppImage(const Release &release)
{
    SignedAppImage s;
    const QString name = QString("DSPi-Console-%1-x86_64.AppImage").arg(release.tag);
    bool haveImage = false, haveSig = false;
    for (const Asset &a : release.assets) {
        if (!haveImage && a.name.compare(name, Qt::CaseInsensitive) == 0) { s.image = a; haveImage = true; }
    }
    if (!haveImage) return s;
    for (const Asset &a : release.assets) {
        if (!haveSig && a.name.compare(s.image.name + ".sig", Qt::CaseInsensitive) == 0) { s.signature = a; haveSig = true; }
    }
    s.valid = haveSig;
    return s;
}

QByteArray sha256FromDigest(const QString &digest)
{
    if (!digest.startsWith("sha256:", Qt::CaseInsensitive)) return QByteArray();
    const QString hex = digest.mid(7);
    static const QRegularExpression hex64(QStringLiteral("^[0-9a-fA-F]{64}$"));
    return hex64.match(hex).hasMatch() ? QByteArray::fromHex(hex.toLatin1()) : QByteArray();
}

} // namespace UpdateFeed
