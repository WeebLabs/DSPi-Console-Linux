// Tests for the autostart entry's Exec quoting (src/ExecQuote.h): every
// argument read back by the Desktop Entry spec's rules is the original.
// Plain QtCore, no test framework: run by ctest.

#include "ExecQuote.h"

#include <QStringList>
#include <cstdio>

static int g_failures = 0, g_checks = 0;
#define CHECK(cond) do { g_checks++; if (!(cond)) { g_failures++; \
    std::fprintf(stderr, "FAIL (%s:%d): %s\n", __FILE__, __LINE__, #cond); } } while (0)

// The spec's reading of one Exec value: string escapes first, then the
// quoted-argument rules, then %% as a literal percent
static QStringList readExec(const QString &value)
{
    QString s;
    for (int i = 0; i < value.size(); i++) {
        if (value[i] == '\\' && i + 1 < value.size()) {
            const QChar n = value[++i];
            s += n == 'n' ? QChar('\n') : n == 't' ? QChar('\t') : n == 'r' ? QChar('\r') : n == 's' ? QChar(' ') : n;
        } else {
            s += value[i];
        }
    }
    QStringList args;
    QString cur;
    bool quoted = false, any = false;
    for (int i = 0; i < s.size(); i++) {
        const QChar c = s[i];
        if (quoted) {
            if (c == '\\' && i + 1 < s.size()) cur += s[++i];
            else if (c == '"') quoted = false;
            else cur += c;
        } else if (c == '"') {
            quoted = any = true;
        } else if (c == ' ') {
            if (any || !cur.isEmpty()) args << cur;
            cur.clear();
            any = false;
        } else {
            cur += c;
        }
    }
    if (any || !cur.isEmpty()) args << cur;
    for (QString &a : args) a.replace(QStringLiteral("%%"), QStringLiteral("%"));
    return args;
}

int main()
{
    const QStringList cases = {
        "/home/u/Apps/DSPi-Console.AppImage",
        "/home/u/My Apps/DSPi \"Console\".AppImage",
        "/home/u/$HOME/`cmd`/back\\slash/100%",
        "/home/u/line\nbreak/tab\there/cr\rhere.AppImage",
        "studio profile",
    };
    for (const QString &arg : cases) {
        const QString exec = quoteExecArg(arg) + " --profile " + quoteExecArg("p 1");
        const QStringList back = readExec(exec);
        CHECK(back.size() == 3);
        CHECK(back.value(0) == arg);
        CHECK(back.value(2) == "p 1");
        // A newline never reaches the file as one
        CHECK(!exec.contains('\n') && !exec.contains('\r') && !exec.contains('\t'));
    }
    CHECK(quoteExecArg("/usr/bin/dspi-console") == "/usr/bin/dspi-console");
    std::printf("%d checks, %d failed\n", g_checks, g_failures);
    return g_failures == 0 ? 0 : 1;
}
