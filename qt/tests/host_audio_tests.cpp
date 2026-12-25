// Tests for the channel count read from ALSA (src/HostAudioFormat.h).
// Plain QtCore, no test framework: run by ctest.

#include "HostAudioFormat.h"

#include <cstdio>

static int g_failures = 0, g_checks = 0;
#define CHECK(cond) do { g_checks++; if (!(cond)) { g_failures++; \
    std::fprintf(stderr, "FAIL (%s:%d): %s\n", __FILE__, __LINE__, #cond); } } while (0)

static QString stream(const QString &status)
{
    return "Weeb Labs DSPi at usb-0000:11:00.0-4, full speed : USB Audio\n\nPlayback:\n" + status +
           "  Interface 1\n    Altset 1\n    Format: S16_LE\n    Channels: 2\n    Rates: 44100, 48000\n"
           "  Interface 1\n    Altset 5\n    Format: S16_LE\n    Channels: 8\n    Rates: 48000\n"
           "\nCapture:\n  Status: Running\n    Interface = 2\n    Altset = 1\n  Interface 2\n    Altset 1\n    Format: S16_LE\n    Channels: 6\n";
}

int main()
{
    using HostAudioFormat::playing;
    CHECK(playing(stream("  Status: Running\n    Interface = 1\n    Altset = 5\n    Packet Size = 768\n")) == 8);
    CHECK(playing(stream("  Status: Running\n    Interface = 1\n    Altset = 1\n")) == 2);
    CHECK(playing(stream("  Status: Stop\n")) == 0);      // another direction's stream does not count
    CHECK(playing("") == 0);
    CHECK(HostAudioFormat::streamFile("no such serial").isEmpty());
    std::printf("%d checks, %d failures\n", g_checks, g_failures);
    return g_failures ? 1 : 0;
}
