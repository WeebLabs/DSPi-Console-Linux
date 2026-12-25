#include "DeviceOperations.h"
#include "DSPiBridge.h"

#include <QJsonDocument>
#include <QThreadPool>

extern "C" {
#include "dspi_core.h"
}

DeviceOperations::DeviceOperations(DSPiBridge *bridge) : QObject(bridge), m_bridge(bridge)
{
    // Only an import shows how far it is
    m_progressTimer.setInterval(50);
    connect(&m_progressTimer, &QTimer::timeout, this, [this]() {
        const double now = double(dspi_job_progress(m_job));
        if (qFuzzyCompare(1 + now, 1 + m_progress)) return;
        m_progress = now;
        emit progressChanged();
    });
}

QString DeviceOperations::current() const
{
    if (m_running) return m_now.op.value("op").toString();
    return m_queue.empty() ? QString() : m_queue.front().op.value("op").toString();
}

bool DeviceOperations::waiting(const QString &kind) const
{
    for (const Operation &o : m_queue)
        if (o.op.value("op").toString() == kind) return true;
    return false;
}

void DeviceOperations::announce()
{
    const QString now = current();
    if (now == m_announced) return;
    m_announced = now;
    emit currentChanged();
}

void DeviceOperations::run(const QJsonObject &op, Done done, std::function<void()> before)
{
    if (m_shutDown) return;
    m_queue.push_back({ op, std::move(done), std::move(before) });
    pump();
}

void DeviceOperations::pump()
{
    while (!m_running && !m_queue.empty() && !m_shutDown && !m_bridge->deviceFlowRunning()) {
        m_now = std::move(m_queue.front());
        m_queue.erase(m_queue.begin());
        // Before what its `before` starts can ask for another
        m_running = true;
        if (m_now.before) m_now.before();
        const QByteArray text = QJsonDocument(m_now.op).toJson(QJsonDocument::Compact);
        if (FfiJob *job = dspi_job_start(m_bridge->core(), text.constData())) {
            m_job = job;
            if (m_progress != 0) { m_progress = 0; emit progressChanged(); }
            if (m_now.op.value("op").toString().startsWith("import")) m_progressTimer.start();
            m_since.start();
            announce();
            send(job);
            return;
        }
        // No board (or nothing to undo)
        m_running = false;
        const Done done = std::move(m_now.done);
        if (done) done({ { "gone", true } });
    }
    announce();
}

void DeviceOperations::send(FfiJob *job)
{
    QThreadPool::globalInstance()->start([this, job]() {
        dspi_job_run(job);
        QMetaObject::invokeMethod(this, [this, job]() { finished(job); }, Qt::QueuedConnection);
    });
}

static QJsonObject takeResult(FfiJob *job)
{
    QByteArray buf(64 * 1024, '\0');
    uint32_t needed = dspi_job_result(job, buf.data(), uint32_t(buf.size()));
    if (needed > uint32_t(buf.size())) {
        buf.resize(int(needed));
        needed = dspi_job_result(job, buf.data(), uint32_t(buf.size()));
    }
    dspi_job_free(job);
    return QJsonDocument::fromJson(buf.left(int(needed) - 1)).object();
}

QJsonObject DeviceOperations::finish(FfiCore *core, FfiJob *job)
{
    while (dspi_job_finish(core, job) == 0) dspi_job_run(job);
    return takeResult(job);
}

void DeviceOperations::finished(FfiJob *job)
{
    if (m_shutDown) return;
    // Edited meanwhile: the device is read once more
    if (dspi_job_finish(m_bridge->core(), job) == 0) { send(job); return; }
    m_progressTimer.stop();
    m_job = nullptr;
    const QJsonObject result = takeResult(job);
    m_running = false;
    const Done done = std::move(m_now.done);
    m_now = Operation();
    if (result.value("relinked").toBool()) run({ { "op", "reload" } }, [this](const QJsonObject &r) { m_bridge->reloaded(r); });
    // The result first, then what the device announced meanwhile, then the next
    if (done) done(result);
    m_bridge->operationEnded();
    pump();
}

void DeviceOperations::drop()
{
    std::vector<Operation> queue;
    queue.swap(m_queue);
    for (const Operation &o : queue)
        if (o.done) o.done({ { "gone", true } });
    announce();
}

void DeviceOperations::shutdown()
{
    m_shutDown = true;
    m_progressTimer.stop();
    if (m_job) {
        QThreadPool::globalInstance()->waitForDone();
        finish(m_bridge->core(), m_job);
        m_job = nullptr;
    }
    for (const Operation &o : m_queue) {
        const QByteArray text = QJsonDocument(o.op).toJson(QJsonDocument::Compact);
        FfiJob *job = dspi_job_start(m_bridge->core(), text.constData());
        if (!job) continue;
        dspi_job_run(job);
        finish(m_bridge->core(), job);
    }
    m_queue.clear();
}
