// Runs the QML tests in tests/qml with the app's style and its constants.
// Each test file stands in for the bridge and the other context objects.
#include <QtQuickTest>
#include <QQmlContext>
#include <QQmlEngine>
#include <QQuickStyle>
#include "../src/TextFocusReleaser.h"

class Setup : public QObject {
    Q_OBJECT
public slots:
    void applicationAvailable() {
        QCoreApplication::setOrganizationName(QStringLiteral("DSPiConsoleTests"));
        QCoreApplication::setApplicationName(QStringLiteral("qml_tests"));
        QQuickStyle::setStyle(QStringLiteral(QML_DIR "/style"));
        QQuickStyle::setFallbackStyle(QStringLiteral("Fusion"));
        qApp->installEventFilter(new TextFocusReleaser(qApp));     // as main.cpp does
    }
    void qmlEngineAvailable(QQmlEngine *engine) {
        engine->rootContext()->setContextProperty(QStringLiteral("isMacOS"), false);
    }
};

QUICK_TEST_MAIN_WITH_SETUP(qml, Setup)
#include "qml_tests.moc"
