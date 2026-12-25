#ifndef BACKUPCONTROLLER_H
#define BACKUPCONTROLLER_H

#include <QObject>
#include <QTimer>
#include <QUrl>
#include <QVariantMap>

class DSPiBridge;

// Device backup and restore (.dspibackup, the format the Consoles share):
// File › Back Up Device and File › Restore Device from Backup. The run
// itself is the core's (dspi_backup_*), on a core thread; this polls its
// progress while it runs, writes the backup file when it ends, and hands the
// outcome to the QML dialogs (macOS DeviceBackupActions.swift).
//
// While a run holds the device (`running`) the rest of the app is gated: other
// windows are inert, shortcuts are turned away. While any of its dialogs are up as well
// (`busy`) the menu items are off and the app cannot be quit.
class BackupController : public QObject
{
    Q_OBJECT
    Q_PROPERTY(bool running READ running NOTIFY runningChanged)
    Q_PROPERTY(bool busy READ busy NOTIFY runningChanged)
    Q_PROPERTY(bool dialogsOpen READ dialogsOpen WRITE setDialogsOpen NOTIFY runningChanged)
    Q_PROPERTY(QString kind READ kind NOTIFY runningChanged)
    Q_PROPERTY(double fraction READ fraction NOTIFY progressChanged)
    Q_PROPERTY(QString status READ status NOTIFY progressChanged)
    Q_PROPERTY(bool cancelling READ cancelling NOTIFY progressChanged)
public:
    explicit BackupController(DSPiBridge *bridge, QObject *parent = nullptr);

    bool running() const { return m_running; }
    bool busy() const { return m_running || m_dialogsOpen; }
    bool dialogsOpen() const { return m_dialogsOpen; }
    void setDialogsOpen(bool open);
    QString kind() const { return m_kind; }
    double fraction() const { return m_fraction; }
    QString status() const { return m_status; }
    bool cancelling() const { return m_cancelling; }

    // "Living Room Backup 2026-12-10", "DSPi" where the board has no name;
    // made safe for a file name
    Q_INVOKABLE QString suggestedFileName() const;

    // What to ask or say before a run (dspi_backup_check_json)
    Q_INVOKABLE QVariantMap check() const;

    // Back up the connected device to `file` (written only once the backup
    // is complete). False if a run is going or nothing is connected.
    Q_INVOKABLE bool startBackup(const QUrl &file);

    // What a backup file holds, for the restore options dialog: the core's
    // inspect JSON plus {error, provenance}. Keeps the file's text for
    // startRestore.
    Q_INVOKABLE QVariantMap inspect(const QUrl &file);

    // Restore the inspected file with DSPI_BACKUP_RESTORE_* options.
    Q_INVOKABLE bool startRestore(int options);

    // Ask the run to stop at its next step; the dialog stays until it has
    Q_INVOKABLE void cancel();

    // Cancel a run and wait for it; before the core is freed
    void shutdown();

signals:
    void runningChanged();
    void progressChanged();
    // The run's outcome: the core's result JSON, plus for a backup
    // {fileName, writeError}
    void finished(const QVariantMap &result);

private:
    void poll();
    void finish();
    void setRunning(bool running, const QString &kind);

    DSPiBridge *m_bridge;
    QTimer m_poll;
    bool m_running = false;
    bool m_dialogsOpen = false;
    QString m_kind;
    double m_fraction = 0;
    QString m_status;
    bool m_cancelling = false;
    QUrl m_target;                // where a backup goes
    QByteArray m_restoreText;     // the file being restored
};

#endif // BACKUPCONTROLLER_H
