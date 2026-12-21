#include "WaylandBlur.h"

#include <QGuiApplication>
#include <QWindow>
#include <qpa/qplatformnativeinterface.h>
#include <cstring>
#include <wayland-client.h>
#include "ext-background-effect-v1-client-protocol.h"

static void onGlobal(void *data, wl_registry *registry, uint32_t name, const char *interface, uint32_t version)
{
    static_cast<WaylandBlur *>(data)->global(registry, name, interface, version);
}
static void onGlobalRemove(void *data, wl_registry *, uint32_t name)
{
    static_cast<WaylandBlur *>(data)->globalRemoved(name);
}
static const wl_registry_listener registryListener = { onGlobal, onGlobalRemove };

static void onCapabilities(void *data, ext_background_effect_manager_v1 *, uint32_t flags)
{
    static_cast<WaylandBlur *>(data)->capabilities(flags);
}
static const ext_background_effect_manager_v1_listener managerListener = { onCapabilities };

WaylandBlur::WaylandBlur()
{
    if (!QGuiApplication::platformName().startsWith(QLatin1String("wayland"))) return;
    QPlatformNativeInterface *native = QGuiApplication::platformNativeInterface();
    if (!native) return;
    m_display = static_cast<wl_display *>(native->nativeResourceForIntegration("wl_display"));
    m_compositor = static_cast<wl_compositor *>(native->nativeResourceForIntegration("compositor"));
    if (!m_display || !m_compositor) { m_display = nullptr; return; }

    // A registry of our own on Qt's queue: Qt dispatches it with everything
    // else, so the globals and the capabilities arrive shortly, and so does
    // any later change.
    m_registry = wl_display_get_registry(m_display);
    wl_registry_add_listener(m_registry, &registryListener, this);
}

WaylandBlur::~WaylandBlur()
{
    // At exit Qt may already have closed the connection; the objects go with it.
}

void WaylandBlur::global(wl_registry *registry, quint32 name, const char *interface, quint32)
{
    if (m_manager || std::strcmp(interface, ext_background_effect_manager_v1_interface.name) != 0) return;
    m_manager = static_cast<ext_background_effect_manager_v1 *>(
        wl_registry_bind(registry, name, &ext_background_effect_manager_v1_interface, 1));
    m_managerName = name;
    ext_background_effect_manager_v1_add_listener(m_manager, &managerListener, this);
}

void WaylandBlur::globalRemoved(quint32 name)
{
    if (!m_manager || name != m_managerName) return;
    // The effect was switched off: the surface objects are inert from here
    for (ext_background_effect_surface_v1 *s : qAsConst(m_surfaces)) ext_background_effect_surface_v1_destroy(s);
    m_surfaces.clear();
    ext_background_effect_manager_v1_destroy(m_manager);
    m_manager = nullptr;
    if (m_blur) {
        m_blur = false;
        if (onChanged) onChanged();
    }
}

void WaylandBlur::capabilities(quint32 flags)
{
    const bool blur = flags & EXT_BACKGROUND_EFFECT_MANAGER_V1_CAPABILITY_BLUR;
    if (blur == m_blur) return;
    m_blur = blur;
    if (onChanged) onChanged();
}

bool WaylandBlur::setRegion(QWindow *window, const QRegion &region)
{
    if (!m_manager || !m_blur || !window || !window->isVisible()) return false;
    ext_background_effect_surface_v1 *effect = m_surfaces.value(window);
    if (!effect) {
        // One effect object per surface: asking twice is a protocol error
        auto *surface = static_cast<wl_surface *>(
            QGuiApplication::platformNativeInterface()->nativeResourceForWindow("surface", window));
        if (!surface) return false;
        effect = ext_background_effect_manager_v1_get_background_effect(m_manager, surface);
        m_surfaces.insert(window, effect);
    }
    wl_region *r = wl_compositor_create_region(m_compositor);
    for (const QRect &rect : region) wl_region_add(r, rect.x(), rect.y(), rect.width(), rect.height());
    ext_background_effect_surface_v1_set_blur_region(effect, r);
    wl_region_destroy(r);
    return true;
}

void WaylandBlur::forget(QWindow *window)
{
    if (ext_background_effect_surface_v1 *effect = m_surfaces.take(window))
        ext_background_effect_surface_v1_destroy(effect);
}
