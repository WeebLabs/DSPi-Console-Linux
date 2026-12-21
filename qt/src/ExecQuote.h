#ifndef EXECQUOTE_H
#define EXECQUOTE_H

#include <QString>

// One argument of a desktop entry's Exec line (Desktop Entry spec, "The Exec
// key"): quoted when it holds anything but plain path characters, with ", `,
// $ and \ escaped inside the quotes. The value is then a string, whose own
// escapes apply over the quoting: each backslash is written twice, and a
// newline, tab or carriage return as \n, \t, \r. A literal percent is %%.
inline QString quoteExecArg(const QString &arg)
{
    bool plain = !arg.isEmpty();
    for (const QChar c : arg)
        if (!(c.isLetterOrNumber() || QStringLiteral("/._-+,@").contains(c))) { plain = false; break; }
    if (plain) return arg;
    QString out = "\"";
    for (const QChar c : arg) {
        if (c == '"' || c == '`' || c == '$' || c == '\\') out += '\\';
        out += c;
    }
    out += '"';
    out.replace('%', QStringLiteral("%%")).replace('\\', QStringLiteral("\\\\"));
    out.replace('\n', QStringLiteral("\\n")).replace('\t', QStringLiteral("\\t")).replace('\r', QStringLiteral("\\r"));
    return out;
}

#endif // EXECQUOTE_H
