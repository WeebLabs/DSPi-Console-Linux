#include <QCoreApplication>
#include <QMouseEvent>
#include <QCursor>
#include "WindowEffects.h"
#ifdef HAS_EXT_BLUR
#include "WaylandBlur.h"
#endif

#include <QEvent>
#include <QTimer>
#include <QWindow>
#include <QColor>
#include <QVariant>
#include <memory>

#ifdef HAS_KDE_BLUR
#include <KWindowEffects>
#include <KWindowShadow>
#include <QImage>
#include <QPainterPath>
#include <QRegion>
#include <cmath>
#endif

WindowEffects::WindowEffects(bool blurAlwaysAvailable, QObject *parent)
    : QObject(parent), m_blurAvailable(blurAlwaysAvailable)
{
#ifdef HAS_EXT_BLUR
    m_extBlur = new WaylandBlur;
    // Blur comes and goes with the compositor's effect (switched on or off in
    // System Settings, or one blur effect exchanged for another)
    m_extBlur->onChanged = [this]() {
        const bool on = m_extBlur->available();
        if (on == m_blurAvailable) return;
        m_blurAvailable = on;
        if (on) {
            for (const Decorated &d : qAsConst(m_windows))
                if (d.window) applyBlur(d.window, d.blurWidth);
        }
        emit blurAvailableChanged();
    };
#endif
}

WindowEffects::~WindowEffects()
{
#ifdef HAS_EXT_BLUR
    delete m_extBlur;
#endif
}

// True once the compositor offers blur by either protocol
bool WindowEffects::blurNow()
{
#ifdef HAS_EXT_BLUR
    if (m_extBlur->available()) return true;
#endif
#ifdef HAS_KDE_BLUR
    return KWindowEffects::isEffectAvailable(KWindowEffects::BlurBehind);
#else
    return false;
#endif
}

bool WindowEffects::eventFilter(QObject *watched, QEvent *event)
{
#ifdef HAS_EXT_BLUR
    if (event->type() == QEvent::Expose && !m_extPending.isEmpty()) {
        auto *window = static_cast<QWindow *>(watched);
        auto it = m_extPending.find(window);
        if (it != m_extPending.end() && window->isExposed()) {
            const QRegion region = it.value();
            m_extPending.erase(it);
            setBlurRegion(window, region);
        }
    }
#endif
    return QObject::eventFilter(watched, event);
}

void WindowEffects::setBlurRegion(QWindow *window, const QRegion &region)
{
#ifdef HAS_EXT_BLUR
    if (m_extBlur->available()) {
        if (!m_extTracked.contains(window)) {
            // A Wayland surface goes when its window is hidden; the effect
            // object goes with it, and the next show makes a new one
            m_extTracked.insert(window);
            window->installEventFilter(this);
            connect(window, &QWindow::visibleChanged, this, [this, window](bool visible) {
                if (!visible) { m_extBlur->forget(window); m_extPending.remove(window); }
            });
            connect(window, &QObject::destroyed, this, [this, window]() {
                m_extBlur->forget(window);
                m_extTracked.remove(window);
                m_extPending.remove(window);
            });
        }
        if (m_extBlur->setRegion(window, region)) {
            m_extPending.remove(window);
            // The region goes out with the surface's next commit
            window->requestUpdate();
        } else if (window->isVisible()) {
            // Shown but no surface yet: it comes with the first expose
            m_extPending.insert(window, region);
        }
        return;
    }
#endif
#ifdef HAS_KDE_BLUR
    KWindowEffects::enableBlurBehind(window, true, region);
#else
    Q_UNUSED(window);
    Q_UNUSED(region);
#endif
}

void WindowEffects::decorate(QWindow *window, int blurWidth, bool shadow)
{
    if (!window) return;
#ifdef HAS_KDE_BLUR
    if (blurWidth > 0) {
        m_windows.append({window, blurWidth});
        if (m_blurAvailable) applyBlur(window, blurWidth);
        else pollForBlur();

        // A Wayland surface is recreated each time the window is shown; the
        // strip also follows the window's height and the sidebar's width.
        connect(window, &QWindow::visibleChanged, this, [this, window](bool visible) {
            if (visible && m_blurAvailable) applyBlur(window, blurWidthOf(window));
        });

        connect(window, &QWindow::heightChanged, this, [this, window]() {
            if (m_blurAvailable) applyBlur(window, blurWidthOf(window));
        });
    }
    if (shadow) attachShadow(window);
#else
    Q_UNUSED(blurWidth);
    Q_UNUSED(shadow);
#endif
}

void WindowEffects::setBlurWidth(QWindow *window, int blurWidth)
{
    for (Decorated &d : m_windows) {
        if (d.window == window) {
            if (d.blurWidth == blurWidth) return;
            d.blurWidth = blurWidth;
            if (m_blurAvailable) applyBlur(window, blurWidth);
            return;
        }
    }
}

void WindowEffects::blurBehind(QWindow *window, const QRect &area, int radius)
{
#ifdef HAS_KDE_BLUR
    if (!window || !m_blurAvailable || !window->isVisible()) return;
    // The card's rounded shape, so the blur doesn't show past its corners
    QPainterPath path;
    path.addRoundedRect(QRectF(area), radius, radius);
    setBlurRegion(window, QRegion(path.toFillPolygon().toPolygon()));
#else
    Q_UNUSED(window);
    Q_UNUSED(area);
    Q_UNUSED(radius);
#endif
}

int WindowEffects::blurWidthOf(QWindow *window) const
{
    for (const Decorated &d : m_windows)
        if (d.window == window) return d.blurWidth;
    return 0;
}

void WindowEffects::pollForBlur()
{
#ifdef HAS_KDE_BLUR
    if (m_polling) return;
    m_polling = true;
    auto *timer = new QTimer(this);
    timer->setInterval(100);
    auto attempts = std::make_shared<int>(0);
    connect(timer, &QTimer::timeout, this, [this, timer, attempts]() {
        if (++*attempts > 50) { timer->deleteLater(); return; }   // give up after 5 s
        if (!blurNow()) return;
        timer->deleteLater();
        m_blurAvailable = true;
        for (const Decorated &d : qAsConst(m_windows))
            if (d.window) applyBlur(d.window, d.blurWidth);
        emit blurAvailableChanged();
    });
    timer->start();
#endif
}

void WindowEffects::applyBlur(QWindow *window, int blurWidth)
{
#ifdef HAS_KDE_BLUR
    // Transparent clear colour so the blurred backdrop shows through the
    // translucent sidebar; the rest of each window paints its own background.
    window->setProperty("color", QColor(Qt::transparent));
    if (window->isVisible())
        setBlurRegion(window, QRegion(0, 0, blurWidth, window->height()));
#else
    Q_UNUSED(window);
    Q_UNUSED(blurWidth);
#endif
}

void WindowEffects::attachShadow(QWindow *window)
{
#ifdef HAS_KDE_BLUR
    // Shadow tiles: a soft falloff, a little deeper below the window.
    static QImage img = [] {
        const int r = 32, offsetY = 5;
        const double maxAlpha = 0.38;   // soft: a hint of depth rather than a dark halo
        const int size = 2 * r + 1;
        QImage im(size, size, QImage::Format_ARGB32_Premultiplied);
        for (int y = 0; y < size; y++)
            for (int x = 0; x < size; x++) {
                double dx = x - r, dy = y - (r + offsetY);
                double t = std::min(1.0, std::sqrt(dx * dx + dy * dy) / r);
                int a = int(255 * maxAlpha * (1 - t) * (1 - t));
                im.setPixel(x, y, qRgba(0, 0, 0, a));
            }
        return im;
    }();
    const int r = 32;

    auto tile = [&](int x, int y, int w, int h) {
        auto t = KWindowShadowTile::Ptr::create();
        t->setImage(img.copy(x, y, w, h));
        return t;
    };

    auto *shadow = new KWindowShadow(window);
    shadow->setTopLeftTile(tile(0, 0, r, r));
    shadow->setTopTile(tile(r, 0, 1, r));
    shadow->setTopRightTile(tile(r + 1, 0, r, r));
    shadow->setLeftTile(tile(0, r, r, 1));
    shadow->setRightTile(tile(r + 1, r, r, 1));
    shadow->setBottomLeftTile(tile(0, r + 1, r, r));
    shadow->setBottomTile(tile(r, r + 1, 1, r));
    shadow->setBottomRightTile(tile(r + 1, r + 1, r, r));
    shadow->setPadding(QMargins(r, r, r, r));
    shadow->setWindow(window);

    // Shadow only while the window is shown, focused and not maximised
    auto update = [window, shadow]() {
        bool want = window->isVisible() && window->isActive()
                 && !(window->windowStates() & (Qt::WindowMaximized | Qt::WindowFullScreen));
        if (want) shadow->create();
        else shadow->destroy();
    };
    connect(window, &QWindow::windowStateChanged, shadow, update);
    connect(window, &QWindow::activeChanged, shadow, update);
    connect(window, &QWindow::visibleChanged, shadow, update);
    update();
#else
    Q_UNUSED(window);
#endif
}

// ── Window-manager moves and resizes ──

void releaseHeldButton(QWindow *window) {
    QPointer<QWindow> w(window);
    // After the press handler returns, so the item that took the press sees
    // its release in order
    QTimer::singleShot(0, [w]() {
        if (!w) return;
        const QPoint global = QCursor::pos();
        QCoreApplication::postEvent(w, new QMouseEvent(QEvent::MouseButtonRelease, w->mapFromGlobal(global), global,
                                                       Qt::LeftButton, Qt::NoButton, Qt::NoModifier));
    });
}

bool WindowEffects::systemMove(QWindow *window) {
    if (!window || !window->startSystemMove()) return false;
    releaseHeldButton(window);
    return true;
}

bool WindowEffects::systemResize(QWindow *window, int edges) {
    if (!window || !window->startSystemResize(Qt::Edges(edges))) return false;
    releaseHeldButton(window);
    return true;
}
