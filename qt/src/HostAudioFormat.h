#pragma once

#include <QDir>
#include <QFile>
#include <QRegularExpression>
#include <QString>

// The channel count this computer's audio system plays to a DSPi, from ALSA's
// /proc files (the macOS Console asks CoreAudio). The device itself reports a
// stereo fallback whenever nothing plays and Linux closes the USB stream.
namespace HostAudioFormat {

// Channels of the altset in use in a USB card's stream file; 0 while nothing plays
inline int playing(const QString &stream)
{
    const int from = stream.indexOf("Playback:");
    if (from < 0) return 0;
    const int to = stream.indexOf("Capture:", from);
    const QString text = stream.mid(from, to < 0 ? -1 : to - from);
    static const QRegularExpression running("Status: Running\\s+Interface = (\\d+)\\s+Altset = (\\d+)");
    const QRegularExpressionMatch now = running.match(text);
    if (!now.hasMatch()) return 0;
    const QRegularExpression altset(QString("Interface %1\\s+Altset %2\\s+Format: [^\\n]*\\n\\s+Channels: (\\d+)")
                                        .arg(now.captured(1), now.captured(2)));
    return altset.match(text).captured(1).toInt();
}

// The stream file of the sound card with this USB serial number, "" if none
inline QString streamFile(const QString &serial)
{
    const QStringList cards = QDir("/sys/class/sound").entryList({ "card*" }, QDir::Dirs);
    for (const QString &card : cards) {
        QFile f("/sys/class/sound/" + card + "/device/../serial");
        if (f.open(QIODevice::ReadOnly) && QString::fromLatin1(f.readAll()).trimmed() == serial)
            return "/proc/asound/" + card + "/stream0";
    }
    return QString();
}

}
