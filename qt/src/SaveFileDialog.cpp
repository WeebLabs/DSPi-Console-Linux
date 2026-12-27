#include "SaveFileDialog.h"

#include <QFileDialog>
#include <QQuickWindow>
#include <QWindow>

SaveFileDialog::~SaveFileDialog() { delete m_dialog; }

void SaveFileDialog::open()
{
    if (m_dialog) return;
    auto *d = new QFileDialog(nullptr, m_title);
    m_dialog = d;
    d->setAttribute(Qt::WA_DeleteOnClose);
    d->setAcceptMode(QFileDialog::AcceptSave);
    d->setFileMode(QFileDialog::AnyFile);
    d->setNameFilters(m_nameFilters);
    d->setDefaultSuffix(m_defaultSuffix);
    d->setDirectoryUrl(m_file.adjusted(QUrl::RemoveFilename));
    d->selectUrl(m_file);
    // Over the window it was opened from
    d->setWindowModality(window() ? Qt::WindowModal : Qt::ApplicationModal);
    d->winId();
    if (d->windowHandle()) d->windowHandle()->setTransientParent(window());
    connect(d, &QFileDialog::accepted, this, [this, d]() {
        const QList<QUrl> urls = d->selectedUrls();
        m_dialog = nullptr;
        if (urls.isEmpty()) { emit rejected(); return; }
        m_file = urls.first();
        emit changed();
        emit accepted();
    });
    connect(d, &QFileDialog::rejected, this, [this]() { m_dialog = nullptr; emit rejected(); });
    d->show();
}
