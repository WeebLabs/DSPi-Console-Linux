cmake_minimum_required(VERSION 3.16)
project(DSPiConsole VERSION 1.0 LANGUAGES CXX)
set(CMAKE_CXX_STANDARD 17)
set(CMAKE_AUTOMOC ON)
set(CMAKE_AUTORCC ON)

# Platform-specific Qt5 path hints
if(APPLE)
    set(Qt5_DIR "/opt/homebrew/opt/qt@5/lib/cmake/Qt5")
endif()
find_package(Qt5 5.15 REQUIRED COMPONENTS Core Gui Widgets Quick QuickControls2 Qml Network)

set(DSPI_CORE_DIR "${CMAKE_SOURCE_DIR}/..")

add_executable(DSPiConsole
    src/main.cpp
    src/DSPiBridge.cpp
    src/BodePlotItem.cpp
    src/PeqEditorItem.cpp
    src/RtaController.cpp
    src/RtaViews.cpp
    src/PointerTracker.cpp
    src/SiggenController.cpp
    src/CsController.cpp
    src/ToneController.cpp
    src/ChannelLinksController.cpp
    src/DeviceSaving.cpp
    src/DeviceOperations.cpp
    src/FirmwareUpdater.cpp
    src/AutoEqLibrary.cpp
    src/StatsController.cpp
    src/LinkController.cpp
    src/WifiController.cpp
    src/MonitorModel.cpp
    src/ConfigFiles.cpp
    src/MeterItem.cpp
    src/WindowEffects.cpp
    src/AppUpdater.cpp
    src/UpdateFeed.cpp
    src/Ed25519.cpp
    src/BackupController.cpp
    src/BackgroundMode.cpp
    src/SaveFileDialog.cpp
    resources.qrc
)

target_include_directories(DSPiConsole PRIVATE
    ${DSPI_CORE_DIR}/include
    src/
)

target_link_libraries(DSPiConsole PRIVATE
    Qt5::Core Qt5::Gui Qt5::Widgets Qt5::Quick Qt5::QuickControls2 Qt5::Qml Qt5::Network
    ${DSPI_CORE_DIR}/target/release/libdspi_core.a
)

if(APPLE)
    # The native Console's system colours, read from AppKit
    enable_language(OBJCXX)
    target_sources(DSPiConsole PRIVATE src/MacSystemColors.mm)
    set_source_files_properties(src/MacSystemColors.mm PROPERTIES COMPILE_OPTIONS -fobjc-arc)
    target_link_libraries(DSPiConsole PRIVATE "-framework AppKit")

    # libusb from Homebrew
    find_library(LIBUSB usb-1.0 HINTS /opt/homebrew/opt/libusb/lib)
    target_include_directories(DSPiConsole PRIVATE /opt/homebrew/opt/libusb/include)
    target_link_libraries(DSPiConsole PRIVATE ${LIBUSB})

    # macOS frameworks required by rusb/libusb
    find_library(IOKIT IOKit)
    find_library(CF CoreFoundation)
    find_library(SEC Security)
    find_library(OBJC objc)
    target_link_libraries(DSPiConsole PRIVATE ${IOKIT} ${CF} ${SEC} ${OBJC}
        "-framework SystemConfiguration")
elseif(UNIX)
    # Linux: libusb via pkg-config, plus pthreads and dl
    find_package(PkgConfig REQUIRED)
    pkg_check_modules(LIBUSB REQUIRED libusb-1.0)
    target_include_directories(DSPiConsole PRIVATE ${LIBUSB_INCLUDE_DIRS})
    target_link_libraries(DSPiConsole PRIVATE ${LIBUSB_LIBRARIES} pthread dl udev)

    # Optional: KDE blur-behind support
    find_package(KF5WindowSystem QUIET)
    if(KF5WindowSystem_FOUND)
        target_link_libraries(DSPiConsole PRIVATE KF5::WindowSystem)
        target_compile_definitions(DSPiConsole PRIVATE HAS_KDE_BLUR)
        message(STATUS "KDE blur-behind support enabled")
    else()
        message(STATUS "KDE Frameworks not found — blur-behind disabled")
    endif()

    # Optional: blur through ext-background-effect-v1 (KWin 6.5 and later;
    # KWin 6.8 dropped the older protocol KF5 uses). Needs Qt's private
    # headers for the window's wl_surface.
    find_package(Qt5 QUIET COMPONENTS Gui)
    pkg_check_modules(WAYLAND_CLIENT QUIET wayland-client)
    find_program(WAYLAND_SCANNER wayland-scanner)
    if(KF5WindowSystem_FOUND AND WAYLAND_CLIENT_FOUND AND WAYLAND_SCANNER AND TARGET Qt5::GuiPrivate)
        enable_language(C)
        set(BGFX_XML ${CMAKE_CURRENT_SOURCE_DIR}/protocols/ext-background-effect-v1.xml)
        set(BGFX_H ${CMAKE_CURRENT_BINARY_DIR}/ext-background-effect-v1-client-protocol.h)
        set(BGFX_C ${CMAKE_CURRENT_BINARY_DIR}/ext-background-effect-v1-protocol.c)
        add_custom_command(OUTPUT ${BGFX_H} ${BGFX_C}
            COMMAND ${WAYLAND_SCANNER} client-header ${BGFX_XML} ${BGFX_H}
            COMMAND ${WAYLAND_SCANNER} private-code ${BGFX_XML} ${BGFX_C}
            DEPENDS ${BGFX_XML} VERBATIM)
        target_sources(DSPiConsole PRIVATE src/WaylandBlur.cpp ${BGFX_H} ${BGFX_C})
        set_source_files_properties(${BGFX_H} ${BGFX_C} PROPERTIES SKIP_AUTOMOC ON)
        target_include_directories(DSPiConsole PRIVATE ${WAYLAND_CLIENT_INCLUDE_DIRS} ${CMAKE_CURRENT_BINARY_DIR})
        target_link_libraries(DSPiConsole PRIVATE ${WAYLAND_CLIENT_LIBRARIES} Qt5::GuiPrivate)
        target_compile_definitions(DSPiConsole PRIVATE HAS_EXT_BLUR)
        message(STATUS "ext-background-effect blur support enabled")
    else()
        message(STATUS "ext-background-effect blur disabled (needs wayland-client, wayland-scanner and Qt private headers)")
    endif()
endif()

# ── Unit tests (ctest) ──
# Software Update: version ordering, the release offered, the signature
# check and the AppImage install against a local feed
enable_testing()
add_executable(update_tests tests/update_tests.cpp src/AppUpdater.cpp src/UpdateFeed.cpp src/Ed25519.cpp)
target_include_directories(update_tests PRIVATE src/)
target_link_libraries(update_tests PRIVATE Qt5::Core Qt5::Network)
add_test(NAME update_tests COMMAND update_tests)

add_executable(exec_quote_tests tests/exec_quote_tests.cpp)
target_include_directories(exec_quote_tests PRIVATE src/)
target_link_libraries(exec_quote_tests PRIVATE Qt5::Core)
add_test(NAME exec_quote_tests COMMAND exec_quote_tests)

add_executable(host_audio_tests tests/host_audio_tests.cpp)
target_include_directories(host_audio_tests PRIVATE src/)
target_link_libraries(host_audio_tests PRIVATE Qt5::Core)
add_test(NAME host_audio_tests COMMAND host_audio_tests)

# The QML components and pages, against a stand-in bridge
find_package(Qt5 QUIET COMPONENTS QuickTest)
if(Qt5QuickTest_FOUND)
    add_executable(qml_tests tests/qml_tests.cpp)
    target_compile_definitions(qml_tests PRIVATE
        QUICK_TEST_SOURCE_DIR="${CMAKE_CURRENT_SOURCE_DIR}/tests/qml"
        QML_DIR="${CMAKE_CURRENT_SOURCE_DIR}/qml")
    target_link_libraries(qml_tests PRIVATE Qt5::Core Qt5::Quick Qt5::QuickControls2 Qt5::QuickTest)
    add_test(NAME qml_tests COMMAND qml_tests)
    set_tests_properties(qml_tests PROPERTIES ENVIRONMENT
        "QT_QPA_PLATFORM=offscreen;QT_QUICK_BACKEND=software;QT_FORCE_STDERR_LOGGING=1;XDG_CONFIG_HOME=${CMAKE_CURRENT_BINARY_DIR}/test-config")
endif()

# ── Install and packages (Linux) ──
# `cmake --install` lays out a system install; `cpack -G DEB` / `cpack -G RPM`
# build the packages (packaging/linux/build-release.sh runs them).
if(UNIX AND NOT APPLE)
    # The version the app reports, e.g. 1.1.7-beta3
    file(STRINGS ${CMAKE_CURRENT_SOURCE_DIR}/src/main.cpp _ver REGEX "setApplicationVersion\\(\"[^\"]+\"\\)")
    string(REGEX REPLACE ".*setApplicationVersion\\(\"([^\"]+)\"\\).*" "\\1" DSPI_VERSION "${_ver}")
    # Packages sort a pre-release before its release with ~: 1.1.7~beta3 < 1.1.7
    string(REPLACE "-" "~" DSPI_PKG_VERSION "${DSPI_VERSION}")

    set(PKG ${CMAKE_SOURCE_DIR}/../packaging/linux)
    install(PROGRAMS $<TARGET_FILE:DSPiConsole> DESTINATION bin RENAME dspi-console)
    install(FILES ${PKG}/dspi-console.desktop DESTINATION share/applications)
    install(FILES ${CMAKE_SOURCE_DIR}/dspi-console.svg DESTINATION share/icons/hicolor/scalable/apps)
    install(FILES ${PKG}/io.github.weeblabs.DSPiConsole.metainfo.xml DESTINATION share/metainfo)
    install(FILES ${PKG}/70-dspi.rules DESTINATION lib/udev/rules.d)

    set(CPACK_PACKAGE_NAME dspi-console)
    set(CPACK_PACKAGE_VERSION ${DSPI_PKG_VERSION})
    set(CPACK_PACKAGE_VENDOR "WeebLabs")
    set(CPACK_PACKAGE_CONTACT "WeebLabs <https://github.com/WeebLabs/DSPi-Console-Linux>")
    set(CPACK_PACKAGE_DESCRIPTION_SUMMARY "Control application for the DSPi audio processor")
    set(CPACK_PACKAGE_DESCRIPTION "DSPi Console configures and tunes a DSPi, open source DSP firmware for the Raspberry Pi Pico: parametric EQ, crossovers, routing, delay, effects, limiters, control surfaces and firmware updates, applied live over USB, Wi-Fi or Bluetooth. DSPi Link shares a DSPi with other Consoles, phones and browsers on the local network.")
    set(CPACK_PACKAGE_HOMEPAGE_URL "https://github.com/WeebLabs/DSPi-Console-Linux")
    set(CPACK_PACKAGING_INSTALL_PREFIX /usr)
    set(CPACK_STRIP_FILES ON)

    # Debian / Ubuntu: library dependencies from dpkg-shlibdeps, plus the QML
    # modules and plugins the binary loads at run time
    set(CPACK_DEBIAN_FILE_NAME DEB-DEFAULT)
    set(CPACK_DEBIAN_PACKAGE_SECTION sound)
    set(CPACK_DEBIAN_PACKAGE_SHLIBDEPS ON)
    set(CPACK_DEBIAN_PACKAGE_DEPENDS "qml-module-qtquick2, qml-module-qtquick-window2, qml-module-qtquick-layouts, qml-module-qtquick-controls2, qml-module-qtquick-templates2, qml-module-qtqml, qml-module-qt-labs-settings, qml-module-qt-labs-platform, libqt5svg5 | libqt5svg5t64, qtwayland5")
    # Avahi: DSPi Link advertises and finds hubs through the system's mDNS
    # responder (over D-Bus), and falls back to its own where none runs.
    # The tray needs a StatusNotifierItem host; GNOME has one only with the
    # AppIndicator extension. BlueZ: control over Bluetooth.
    set(CPACK_DEBIAN_PACKAGE_RECOMMENDS "kwayland-integration, xdg-desktop-portal, udisks2, avahi-daemon, bluez")
    set(CPACK_DEBIAN_PACKAGE_SUGGESTS "gnome-shell-extension-appindicator")
    set(CPACK_DEBIAN_PACKAGE_CONTROL_EXTRA "${PKG}/postinst;${PKG}/postrm")

    # Fedora: library dependencies are found automatically
    set(CPACK_RPM_FILE_NAME RPM-DEFAULT)
    set(CPACK_RPM_PACKAGE_RELEASE 1)
    set(CPACK_RPM_PACKAGE_LICENSE "Unspecified")
    set(CPACK_RPM_PACKAGE_GROUP "Applications/Multimedia")
    set(CPACK_RPM_PACKAGE_URL "https://github.com/WeebLabs/DSPi-Console-Linux")
    set(CPACK_RPM_PACKAGE_REQUIRES "qt5-qtdeclarative, qt5-qtquickcontrols2, qt5-qtsvg, qt5-qtwayland")
    # Fedora 42's CMake (3.31) has no CPACK_RPM_PACKAGE_RECOMMENDS; this
    # line lands in the spec's preamble on every version
    set(CPACK_RPM_SPEC_MORE_DEFINE "Recommends: avahi, bluez")
    set(CPACK_RPM_PACKAGE_SUGGESTS "kwayland-integration, xdg-desktop-portal, udisks2, gnome-shell-extension-appindicator")
    set(CPACK_RPM_POST_INSTALL_SCRIPT_FILE ${PKG}/postinst)
    set(CPACK_RPM_POST_UNINSTALL_SCRIPT_FILE ${PKG}/postrm)
    # Don't claim ownership of system directories
    set(CPACK_RPM_EXCLUDE_FROM_AUTO_FILELIST_ADDITION
        /usr/share/applications /usr/share/icons /usr/share/icons/hicolor /usr/share/icons/hicolor/scalable
        /usr/share/icons/hicolor/scalable/apps /usr/share/metainfo /usr/lib/udev /usr/lib/udev/rules.d)

    include(CPack)
endif()
