#ifndef SAVEFILEDIALOG_H
#define SAVEFILEDIALOG_H

#include <QQuickItem>
#include <QPointer>
#include <QUrl>

class QFileDialog;

// Where to save a file: the desktop's own dialog, with a suggested name.
// Qt.labs.platform's FileDialog passes `currentFile` on only from its second
// opening, so with the desktop portal (the AppImage) the first one came up
// without a name.
class SaveFileDialog : public QQuickItem
{
    Q_OBJECT
    Q_PROPERTY(QString title MEMBER m_title NOTIFY changed)
    Q_PROPERTY(QStringList nameFilters MEMBER m_nameFilters NOTIFY changed)
    Q_PROPERTY(QString defaultSuffix MEMBER m_defaultSuffix NOTIFY changed)
    // Suggested before, chosen after
    Q_PROPERTY(QUrl currentFile MEMBER m_file NOTIFY changed)
    Q_PROPERTY(QUrl file MEMBER m_file NOTIFY changed)

public:
    explicit SaveFileDialog(QQuickItem *parent = nullptr) : QQuickItem(parent) {}
    ~SaveFileDialog() override;

    Q_INVOKABLE void open();

signals:
    void changed();
    void accepted();
    void rejected();

private:
    QString m_title;
    QStringList m_nameFilters;
    QString m_defaultSuffix;
    QUrl m_file;
    QPointer<QFileDialog> m_dialog;
};

#endif
