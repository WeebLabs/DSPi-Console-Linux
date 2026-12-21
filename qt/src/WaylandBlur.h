#ifndef WAYLANDBLUR_H
#define WAYLANDBLUR_H

#include <QHash>
#include <QRegion>
#include <functional>

class QWindow;
struct wl_display;
struct wl_event_queue;
struct wl_registry;
struct wl_compositor;
struct ext_background_effect_manager_v1;
struct ext_background_effect_surface_v1;

// Blur behind part of a Wayland window through ext-background-effect-v1, the
// protocol KWin 6.5 and later offer (KWin 6.8 no longer has the older
// org_kde_kwin_blur that KWindowEffects in KF5 speaks). Its events arrive with
// Qt's own, on the GUI thread, for as long as the app runs: a blur effect
// switched off, on or exchanged for another in System Settings is followed.
class WaylandBlur
{
public:
    WaylandBlur();
    ~WaylandBlur();

    // True while the compositor offers blur
    bool available() const { return m_blur; }
    // Called on the GUI thread each time that changes
    std::function<void()> onChanged;

    // Blur behind `region` (window coordinates) of a shown window. The window
    // must be asked to draw a frame afterwards: the region takes effect with
    // the surface's next commit. False when the window has no surface yet
    // (just shown, not yet exposed): ask again once it is exposed.
    bool setRegion(QWindow *window, const QRegion &region);
    // The window's surface is going away (hidden or destroyed)
    void forget(QWindow *window);

    // Wayland listener callbacks
    void global(wl_registry *registry, quint32 name, const char *interface, quint32 version);
    void globalRemoved(quint32 name);
    void capabilities(quint32 flags);

private:
    wl_display *m_display = nullptr;
    wl_registry *m_registry = nullptr;
    wl_compositor *m_compositor = nullptr;
    ext_background_effect_manager_v1 *m_manager = nullptr;
    quint32 m_managerName = 0;
    bool m_blur = false;
    QHash<QWindow *, ext_background_effect_surface_v1 *> m_surfaces;
};

#endif // WAYLANDBLUR_H
