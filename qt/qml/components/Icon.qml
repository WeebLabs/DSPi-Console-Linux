import QtQuick 2.15

// A stroke icon drawn in any colour. The SVG is built here with the colour
// baked in (no shader effects, so it also draws under the software renderer).
Item {
    id: icon
    property string name: ""
    property color color: Qt.rgba(1, 1, 1, 0.6)
    property int size: 18
    width: size
    height: size

    readonly property var shapes: ({
        "bassclef": '<path d="M5 9.5a5.5 5.5 0 0 1 11 0c0 5.5-5 9.5-11 11.5"/><circle cx="6.5" cy="9.5" r="1.6" fill="COLOR"/><circle cx="19.5" cy="7.5" r="0.9" fill="COLOR"/><circle cx="19.5" cy="12.5" r="0.9" fill="COLOR"/>',
        "gauge": '<path d="M3.5 17a9 9 0 1 1 17 0"/><line x1="12" y1="14" x2="16.5" y2="8.5"/><circle cx="12" cy="14" r="1.2" fill="COLOR"/>',
        "gear": '<circle cx="12" cy="12" r="3.2"/><path d="M19.4 15a1.6 1.6 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.6 1.6 0 0 0-1.8-.3 1.6 1.6 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.6 1.6 0 0 0-1-1.5 1.6 1.6 0 0 0-1.8.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.6 1.6 0 0 0 .3-1.8 1.6 1.6 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.6 1.6 0 0 0 1.5-1 1.6 1.6 0 0 0-.3-1.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.6 1.6 0 0 0 1.8.3H9a1.6 1.6 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.6 1.6 0 0 0 1 1.5 1.6 1.6 0 0 0 1.8-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.6 1.6 0 0 0-.3 1.8V9a1.6 1.6 0 0 0 1.5 1H21a2 2 0 1 1 0 4h-.1a1.6 1.6 0 0 0-1.5 1z"/>',
        "headphones": '<path d="M4 15v-3a8 8 0 0 1 16 0v3"/><rect x="2.5" y="14" width="4.5" height="7" rx="1.5"/><rect x="17" y="14" width="4.5" height="7" rx="1.5"/>',
        "info": '<circle cx="12" cy="12" r="9.5"/><line x1="12" y1="11" x2="12" y2="17"/><circle cx="12" cy="7.5" r="0.6" fill="COLOR"/>',
        "loudness": '<path d="M3 9.5h3.5L11 5.5v13l-4.5-4H3z"/><path d="M15 9.5c.9.7 1.4 1.6 1.4 2.5s-.5 1.8-1.4 2.5"/><path d="M18 7c1.7 1.3 2.6 3 2.6 5s-.9 3.7-2.6 5"/>',
        "win-min": '<line x1="6" y1="12" x2="18" y2="12"/>',
        "win-max": '<rect x="6" y="6" width="12" height="12" rx="1"/>',
        "win-restore": '<rect x="5" y="8.5" width="10.5" height="10.5" rx="1"/><path d="M8.5 8.5V6a1 1 0 0 1 1-1H18a1 1 0 0 1 1 1v8.5a1 1 0 0 1-1 1h-2.5"/>',
        "win-close": '<line x1="7" y1="7" x2="17" y2="17"/><line x1="17" y1="7" x2="7" y2="17"/>',
        "floppy": '<path d="M4.5 3.5h12l4 4v12a1 1 0 0 1-1 1h-15a1 1 0 0 1-1-1v-15a1 1 0 0 1 1-1z"/><path d="M7.5 3.5v4.5h8v-4.5"/><path d="M7 20.5v-6a.5.5 0 0 1 .5-.5h9a.5.5 0 0 1 .5.5v6"/>',
        "save": '<path d="M12 4v11"/><polyline points="7.5,10.5 12,15 16.5,10.5"/><path d="M4 15v4a1 1 0 0 0 1 1h14a1 1 0 0 0 1-1v-4"/>',
        "revert": '<path d="M4 10a8 8 0 1 1 2.3 6.2"/><polyline points="4,4 4,10 10,10"/>',
        "chip": '<rect x="6" y="6" width="12" height="12" rx="2"/><line x1="9" y1="2.5" x2="9" y2="6"/><line x1="15" y1="2.5" x2="15" y2="6"/><line x1="9" y1="18" x2="9" y2="21.5"/><line x1="15" y1="18" x2="15" y2="21.5"/><line x1="2.5" y1="9" x2="6" y2="9"/><line x1="2.5" y1="15" x2="6" y2="15"/><line x1="18" y1="9" x2="21.5" y2="9"/><line x1="18" y1="15" x2="21.5" y2="15"/>',
        "warning": '<path d="M12 3.5l9 16H3z"/><line x1="12" y1="10" x2="12" y2="14"/><circle cx="12" cy="17" r="0.6" fill="COLOR"/>',
        "chev-up": '<polyline points="6,15 12,9 18,15"/>',
        "chev-down": '<polyline points="6,9 12,15 18,9"/>',
        "chev-left": '<polyline points="15,5 8,12 15,19"/>',
        "chev-right": '<polyline points="9,5 16,12 9,19"/>',
        "search": '<circle cx="10.5" cy="10.5" r="6.5"/><line x1="15.5" y1="15.5" x2="20.5" y2="20.5"/>',
        "signal": '<path d="M2.5 12c1.6-5.3 3.6-5.3 5.2 0s3.6 5.3 5.2 0 3.6-5.3 5.2 0 2.2 3.5 3.4 2.4"/>',
        "pause": '<rect x="6.5" y="5" width="3.6" height="14" rx="1"/><rect x="13.9" y="5" width="3.6" height="14" rx="1"/>',
        "check": '<polyline points="5,12.5 10,17.5 19,7"/>',
        "play": '<path d="M7.5 5.2v13.6a.8.8 0 0 0 1.2.7l11-6.8a.8.8 0 0 0 0-1.4l-11-6.8a.8.8 0 0 0-1.2.7z"/>',
        "stop": '<rect x="6" y="6" width="12" height="12" rx="1.6"/>',
        "identify": '<circle cx="12" cy="12" r="2.2"/><path d="M7.8 7.8a6 6 0 0 0 0 8.4"/><path d="M16.2 7.8a6 6 0 0 1 0 8.4"/><path d="M5 5a10 10 0 0 0 0 14"/><path d="M19 5a10 10 0 0 1 0 14"/>',
        "spectrum": '<line x1="5" y1="20" x2="5" y2="13"/><line x1="9.67" y1="20" x2="9.67" y2="7"/><line x1="14.33" y1="20" x2="14.33" y2="10.5"/><line x1="19" y1="20" x2="19" y2="4.5"/>',
        "chart": '<polyline points="3,17 8,11 12,14 20,6"/><line x1="3" y1="21" x2="21" y2="21"/>',
        "wrench": '<path d="M14.5 4.5a4.5 4.5 0 0 0-4.3 5.8L4 16.5 7.5 20l6.2-6.2a4.5 4.5 0 0 0 5.8-4.3l-2.6 2.6-2.8-.4-.4-2.8z"/>',
        "globe": '<circle cx="12" cy="12" r="9"/><line x1="3" y1="12" x2="21" y2="12"/><path d="M12 3a14 14 0 0 1 0 18M12 3a14 14 0 0 0 0 18"/>',
        "output": '<rect x="3" y="5" width="11" height="14" rx="2"/><line x1="10" y1="12" x2="21" y2="12"/><polyline points="17.5,8.5 21,12 17.5,15.5"/>',
        "collapse": '<polyline points="14,5 14,10 19,10"/><line x1="14" y1="10" x2="20.5" y2="3.5"/><polyline points="10,19 10,14 5,14"/><line x1="10" y1="14" x2="3.5" y2="20.5"/>',
        "external": '<path d="M14 4h6v6"/><line x1="20" y1="4" x2="11" y2="13"/><path d="M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5"/>',
        "pencil": '<path d="M4 20l1-4.5L15.5 5a2.1 2.1 0 0 1 3 3L8 18.5z"/><line x1="13.5" y1="7" x2="16.5" y2="10"/>',
        "copy": '<rect x="8.5" y="8.5" width="11.5" height="11.5" rx="2"/><path d="M15.5 8.5V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v7.5a2 2 0 0 0 2 2h2.5"/>',
        "paste": '<rect x="5" y="5" width="14" height="16" rx="2"/><rect x="9" y="3" width="6" height="4" rx="1"/><line x1="9" y1="12" x2="15" y2="12"/><line x1="9" y1="16" x2="13" y2="16"/>',
        "link": '<path d="M10 14a4.5 4.5 0 0 0 6.4 0l3-3a4.5 4.5 0 0 0-6.4-6.4l-1.2 1.2"/><path d="M14 10a4.5 4.5 0 0 0-6.4 0l-3 3a4.5 4.5 0 0 0 6.4 6.4l1.2-1.2"/>',
        "menu": '<line x1="4" y1="6.5" x2="20" y2="6.5"/><line x1="4" y1="12" x2="20" y2="12"/><line x1="4" y1="17.5" x2="20" y2="17.5"/>',
        "more": '<circle cx="5" cy="12" r="1.3" fill="COLOR"/><circle cx="12" cy="12" r="1.3" fill="COLOR"/><circle cx="19" cy="12" r="1.3" fill="COLOR"/>',
        "bolt": '<path d="M13.2 3L5.5 13.4a.6.6 0 0 0 .5 1h5L9.8 21l8.2-10.6a.6.6 0 0 0-.5-1h-5.2z"/>',
        "power": '<path d="M7.8 6.3a8 8 0 1 0 8.4 0"/><line x1="12" y1="2.5" x2="12" y2="11.5"/>',
        "sliders": '<line x1="5" y1="3" x2="5" y2="21"/><line x1="12" y1="3" x2="12" y2="21"/><line x1="19" y1="3" x2="19" y2="21"/><line x1="2.5" y1="15" x2="7.5" y2="15"/><line x1="9.5" y1="8" x2="14.5" y2="8"/><line x1="16.5" y1="13" x2="21.5" y2="13"/>',
        "speaker-mute": '<path d="M3 9.5h3.5L11 5.5v13l-4.5-4H3z"/><line x1="15" y1="9" x2="21" y2="15"/><line x1="21" y1="9" x2="15" y2="15"/>',
        "speaker": '<path d="M3 9.5h3.5L11 5.5v13l-4.5-4H3z"/><path d="M15 9.5c.9.7 1.4 1.6 1.4 2.5s-.5 1.8-1.4 2.5"/>',
        "subwave": '<path d="M2 11c2.7-7.5 7.3-7.5 10 0s7.3 7.5 10 0"/><line x1="2" y1="21" x2="22" y2="21"/>',
        "tube": '<path d="M5.5 17V8.5a6.5 6.5 0 0 1 13 0V17"/><line x1="12" y1="2" x2="12" y2="0.8"/><rect x="4.5" y="16.8" width="15" height="3.6" fill="COLOR" stroke="none"/><line x1="8.5" y1="20.4" x2="8.5" y2="23.2"/><line x1="12" y1="20.4" x2="12" y2="23.2"/><line x1="15.5" y1="20.4" x2="15.5" y2="23.2"/><line x1="10.5" y1="16.8" x2="10.5" y2="11"/><line x1="13.5" y1="16.8" x2="13.5" y2="11"/><path d="M10.5 11Q12 6.5 13.5 11"/>',
        "upmix": '<rect x="3.5" y="3.5" width="17" height="17" rx="2.5"/><line x1="12" y1="3.5" x2="12" y2="20.5"/><line x1="3.5" y1="12" x2="20.5" y2="12"/>',
        "input": '<path d="M12 3.5v10.5"/><polyline points="7.5,9.5 12,14 16.5,9.5"/><line x1="5" y1="19.5" x2="19" y2="19.5"/>',
        "pins": '<circle cx="6" cy="6" r="1.6" fill="COLOR" stroke="none"/><circle cx="12" cy="6" r="1.6" fill="COLOR" stroke="none"/><circle cx="18" cy="6" r="1.6" fill="COLOR" stroke="none"/><circle cx="6" cy="12" r="1.6" fill="COLOR" stroke="none"/><circle cx="12" cy="12" r="1.6" fill="COLOR" stroke="none"/><circle cx="18" cy="12" r="1.6" fill="COLOR" stroke="none"/><circle cx="6" cy="18" r="1.6" fill="COLOR" stroke="none"/><circle cx="12" cy="18" r="1.6" fill="COLOR" stroke="none"/><circle cx="18" cy="18" r="1.6" fill="COLOR" stroke="none"/>',
        "clock": '<circle cx="12" cy="12" r="8.5"/><polyline points="12,7 12,12 15.5,14"/>',
        "waveform": '<polyline points="2,12 6,12 8.5,6 11,18 13.5,4 16,20 18,12 22,12"/>',
        "xmark": '<line x1="5" y1="5" x2="19" y2="19"/><line x1="19" y1="5" x2="5" y2="19"/>',
        "cs-button": '<path d="M7.5 14v-2.5a4.5 4.5 0 0 1 9 0V14"/><rect x="4" y="14" width="16" height="5.5" rx="1.5"/>',
        "cs-switch": '<rect x="2.5" y="7" width="19" height="10" rx="5"/><circle cx="16.5" cy="12" r="3" fill="COLOR"/>',
        "cs-pot": '<circle cx="12" cy="12" r="7"/><line x1="12" y1="12" x2="12" y2="6.5"/><line x1="5.6" y1="18.4" x2="4" y2="20"/><line x1="18.4" y1="18.4" x2="20" y2="20"/>',
        "cs-encoder": '<circle cx="12" cy="12" r="5.5"/><line x1="12" y1="12" x2="12" y2="8.5"/><line x1="12" y1="2.5" x2="12" y2="4"/><line x1="21.5" y1="12" x2="20" y2="12"/><line x1="12" y1="21.5" x2="12" y2="20"/><line x1="2.5" y1="12" x2="4" y2="12"/><line x1="18.7" y1="5.3" x2="17.6" y2="6.4"/><line x1="5.3" y1="5.3" x2="6.4" y2="6.4"/><line x1="18.7" y1="18.7" x2="17.6" y2="17.6"/><line x1="5.3" y1="18.7" x2="6.4" y2="17.6"/>',
        "cs-led": '<path d="M12 3a6 6 0 0 0-3.6 10.8c.6.5 1 1.2 1 2V16h5.2v-.2c0-.8.4-1.5 1-2A6 6 0 0 0 12 3z"/><line x1="9.4" y1="18.5" x2="14.6" y2="18.5"/><line x1="10.3" y1="21" x2="13.7" y2="21"/>',
        "sun": '<circle cx="12" cy="12" r="4"/><line x1="12" y1="2.5" x2="12" y2="4.5"/><line x1="12" y1="19.5" x2="12" y2="21.5"/><line x1="2.5" y1="12" x2="4.5" y2="12"/><line x1="19.5" y1="12" x2="21.5" y2="12"/><line x1="5.3" y1="5.3" x2="6.7" y2="6.7"/><line x1="17.3" y1="17.3" x2="18.7" y2="18.7"/><line x1="5.3" y1="18.7" x2="6.7" y2="17.3"/><line x1="17.3" y1="6.7" x2="18.7" y2="5.3"/>',
        "cs-ir": '<rect x="7" y="2.5" width="10" height="19" rx="2.5"/><circle cx="12" cy="7" r="1.7"/><circle cx="10" cy="12.5" r="0.7" fill="COLOR"/><circle cx="14" cy="12.5" r="0.7" fill="COLOR"/><circle cx="10" cy="16" r="0.7" fill="COLOR"/><circle cx="14" cy="16" r="0.7" fill="COLOR"/>',
        "cs-display": '<rect x="3" y="4.5" width="18" height="12" rx="1.5"/><line x1="12" y1="16.5" x2="12" y2="20"/><line x1="8.5" y1="20" x2="15.5" y2="20"/>',
        "group": '<rect x="3" y="4" width="18" height="6.5" rx="1.5"/><rect x="3" y="13.5" width="7.5" height="6.5" rx="1.5"/><rect x="13.5" y="13.5" width="7.5" height="6.5" rx="1.5"/>',
        "list-number": '<line x1="10" y1="6" x2="21" y2="6"/><line x1="10" y1="12" x2="21" y2="12"/><line x1="10" y1="18" x2="21" y2="18"/><polyline points="4,5 5.5,4 5.5,8.5"/><path d="M3.8 10.8a1.4 1.4 0 0 1 2.6.7c0 1-2.6 1.8-2.6 3h2.8"/><path d="M3.8 16.6h2.6l-1.3 1.5a1.3 1.3 0 1 1-1.3 1.9"/>',
        "trash": '<line x1="4" y1="6.5" x2="20" y2="6.5"/><path d="M9.5 6.5V4.5h5v2"/><path d="M6.2 6.5l.9 12.6a1.6 1.6 0 0 0 1.6 1.4h6.6a1.6 1.6 0 0 0 1.6-1.4l.9-12.6"/><line x1="10" y1="10.5" x2="10" y2="16.5"/><line x1="14" y1="10.5" x2="14" y2="16.5"/>',
        "plus": '<line x1="12" y1="5" x2="12" y2="19"/><line x1="5" y1="12" x2="19" y2="12"/>',
        "minus-circle": '<circle cx="12" cy="12" r="8.5"/><line x1="8" y1="12" x2="16" y2="12"/>',
        "arrow-up": '<line x1="12" y1="19" x2="12" y2="5"/><polyline points="6.5,10.5 12,5 17.5,10.5"/>',
        "arrow-down": '<line x1="12" y1="5" x2="12" y2="19"/><polyline points="6.5,13.5 12,19 17.5,13.5"/>',
        "eye": '<path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12z"/><circle cx="12" cy="12" r="2.8"/>',
        "arrows-h": '<line x1="4" y1="12" x2="20" y2="12"/><polyline points="8,8 4,12 8,16"/><polyline points="16,8 20,12 16,16"/>',
        "heart": '<path d="M12 20s-7.5-4.6-7.5-10.2A4.3 4.3 0 0 1 12 7.2a4.3 4.3 0 0 1 7.5 2.6C19.5 15.4 12 20 12 20z"/>',
        "heart-fill": '<path d="M12 20s-7.5-4.6-7.5-10.2A4.3 4.3 0 0 1 12 7.2a4.3 4.3 0 0 1 7.5 2.6C19.5 15.4 12 20 12 20z" fill="COLOR"/>',
        "earbuds": '<path d="M7 4.5a3.5 3.5 0 0 1 3.5 3.5v1.5A3.5 3.5 0 0 1 7 13a3.5 3.5 0 0 1-3.5-3.5V8A3.5 3.5 0 0 1 7 4.5z"/><line x1="8.5" y1="12.7" x2="8.5" y2="19.5"/><path d="M17 4.5A3.5 3.5 0 0 0 13.5 8v1.5A3.5 3.5 0 0 0 17 13a3.5 3.5 0 0 0 3.5-3.5V8A3.5 3.5 0 0 0 17 4.5z"/><line x1="15.5" y1="12.7" x2="15.5" y2="19.5"/>',
        "cap": '<path d="M2.5 9.5L12 5l9.5 4.5L12 14z"/><path d="M6.5 11.8v4c0 1.3 2.5 2.7 5.5 2.7s5.5-1.4 5.5-2.7v-4"/><line x1="21.5" y1="9.5" x2="21.5" y2="15"/>',
        "github": '<path d="M9 19c-4.3 1.4-4.3-2.5-6-3m12 5v-3.5c0-1 .1-1.4-.5-2 2.8-.3 5.5-1.4 5.5-6a4.6 4.6 0 0 0-1.3-3.2 4.2 4.2 0 0 0-.1-3.2s-1.1-.3-3.5 1.3a12.3 12.3 0 0 0-6.2 0C6.5 2.8 5.4 3.1 5.4 3.1a4.2 4.2 0 0 0-.1 3.2A4.6 4.6 0 0 0 4 9.5c0 4.6 2.7 5.7 5.5 6-.6.6-.6 1.2-.5 2V21"/>',
        "sparkles": '<path d="M12 3l1.8 4.7L18.5 9.5l-4.7 1.8L12 16l-1.8-4.7L5.5 9.5l4.7-1.8z"/><path d="M18.5 15l.8 2 2 .8-2 .8-.8 2-.8-2-2-.8 2-.8z"/>',
        "spinner": '<path d="M12 3a9 9 0 1 1-9 9"/>',
        "drive": '<rect x="3" y="7" width="18" height="10" rx="2"/><line x1="7" y1="12" x2="12" y2="12"/><circle cx="16.5" cy="12" r="0.9" fill="COLOR"/>',
        "plug": '<path d="M9 3v5M15 3v5"/><path d="M6.5 8h11v3a5.5 5.5 0 0 1-11 0z"/><line x1="12" y1="16.5" x2="12" y2="21"/>',
        "check-circle": '<circle cx="12" cy="12" r="9"/><polyline points="7.8,12.3 10.7,15.2 16.4,9.3"/>',
        "grid-2x2": '<rect x="4" y="4" width="6.5" height="6.5" rx="1.6"/><rect x="13.5" y="4" width="6.5" height="6.5" rx="1.6"/><rect x="4" y="13.5" width="6.5" height="6.5" rx="1.6"/><rect x="13.5" y="13.5" width="6.5" height="6.5" rx="1.6"/>',
        "fibre": '<line x1="4" y1="6.5" x2="20" y2="6.5"/><line x1="4" y1="17.5" x2="20" y2="17.5"/><path d="M9.2 9.3 6.5 12h11l-2.7 2.7"/>',
        "connector": '<rect x="10.4" y="3.5" width="3.2" height="3" rx="0.6" fill="COLOR" stroke="none" opacity="0.6"/><rect x="9.2" y="7" width="5.6" height="8.5" rx="1" fill="COLOR" stroke="none"/><line x1="12" y1="15.5" x2="12" y2="21"/>',
        "gears": '<g transform="translate(0.6 0.6) scale(0.6)" stroke-width="2.7"><circle cx="12" cy="12" r="3.2"/><path d="M19.4 15a1.6 1.6 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.6 1.6 0 0 0-1.8-.3 1.6 1.6 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.6 1.6 0 0 0-1-1.5 1.6 1.6 0 0 0-1.8.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.6 1.6 0 0 0 .3-1.8 1.6 1.6 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.6 1.6 0 0 0 1.5-1 1.6 1.6 0 0 0-.3-1.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.6 1.6 0 0 0 1.8.3H9a1.6 1.6 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.6 1.6 0 0 0 1 1.5 1.6 1.6 0 0 0 1.8-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.6 1.6 0 0 0-.3 1.8V9a1.6 1.6 0 0 0 1.5 1H21a2 2 0 1 1 0 4h-.1a1.6 1.6 0 0 0-1.5 1z"/></g><g transform="translate(10.2 10.2) scale(0.55)" stroke-width="2.9"><circle cx="12" cy="12" r="3.2"/><path d="M19.4 15a1.6 1.6 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.6 1.6 0 0 0-1.8-.3 1.6 1.6 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.6 1.6 0 0 0-1-1.5 1.6 1.6 0 0 0-1.8.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.6 1.6 0 0 0 .3-1.8 1.6 1.6 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.6 1.6 0 0 0 1.5-1 1.6 1.6 0 0 0-.3-1.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.6 1.6 0 0 0 1.8.3H9a1.6 1.6 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.6 1.6 0 0 0 1 1.5 1.6 1.6 0 0 0 1.8-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.6 1.6 0 0 0-.3 1.8V9a1.6 1.6 0 0 0 1.5 1H21a2 2 0 1 1 0 4h-.1a1.6 1.6 0 0 0-1.5 1z"/></g>',
        "ecg": '<polyline points="2.5,12.5 7,12.5 9,8 12,17.5 14.5,6.5 16.5,12.5 21.5,12.5"/>',
        "wave-search": '<line x1="3" y1="10" x2="3" y2="14"/><line x1="6" y1="6.5" x2="6" y2="17.5"/><line x1="9" y1="3.5" x2="9" y2="20.5"/><line x1="12" y1="8" x2="12" y2="12.5"/><circle cx="16" cy="15.5" r="3.6"/><line x1="18.6" y1="18.1" x2="21" y2="20.5"/>',
        "chip-fill": '<rect x="6" y="6" width="12" height="12" rx="2"/><rect x="9" y="9" width="6" height="6" rx="1" fill="COLOR" stroke="none"/><line x1="9" y1="2.5" x2="9" y2="6"/><line x1="15" y1="2.5" x2="15" y2="6"/><line x1="9" y1="18" x2="9" y2="21.5"/><line x1="15" y1="18" x2="15" y2="21.5"/><line x1="2.5" y1="9" x2="6" y2="9"/><line x1="2.5" y1="15" x2="6" y2="15"/><line x1="18" y1="9" x2="21.5" y2="9"/><line x1="18" y1="15" x2="21.5" y2="15"/>',
        "dial": '<circle cx="12" cy="12" r="4.5"/><line x1="12" y1="12" x2="12" y2="9"/><line x1="12" y1="2.5" x2="12" y2="4"/><line x1="12" y1="20" x2="12" y2="21.5"/><line x1="2.5" y1="12" x2="4" y2="12"/><line x1="20" y1="12" x2="21.5" y2="12"/><line x1="5.3" y1="5.3" x2="6.3" y2="6.3"/><line x1="17.7" y1="17.7" x2="18.7" y2="18.7"/><line x1="18.7" y1="5.3" x2="17.7" y2="6.3"/><line x1="6.3" y1="17.7" x2="5.3" y2="18.7"/>',
        "question-circle": '<circle cx="12" cy="12" r="9"/><path d="M9.6 9.3a2.5 2.5 0 0 1 4.8.9c0 1.7-2.4 2.2-2.4 3.8"/><circle cx="12" cy="17" r="0.7" fill="COLOR"/>',
        "hifispeaker2": '<rect x="9.5" y="3.5" width="11" height="17" rx="2"/><circle cx="15" cy="14.5" r="3"/><circle cx="15" cy="7.8" r="1.1"/><path d="M6.8 5.5H5a1.5 1.5 0 0 0-1.5 1.5v10A1.5 1.5 0 0 0 5 18.5h1.8"/>',
        "bubble": '<path d="M4.5 4.5h15A1.5 1.5 0 0 1 21 6v9a1.5 1.5 0 0 1-1.5 1.5H10.5l-4.5 3.5v-3.5H4.5A1.5 1.5 0 0 1 3 15V6a1.5 1.5 0 0 1 1.5-1.5z"/><line x1="7" y1="8.5" x2="17" y2="8.5"/><line x1="7" y1="12.2" x2="13.5" y2="12.2"/>',
        "spatial": '<circle cx="12" cy="12" r="9.5"/><line x1="7" y1="12" x2="17" y2="12"/><polyline points="9.5,9.5 7,12 9.5,14.5"/><polyline points="14.5,9.5 17,12 14.5,14.5"/>',
        "cursor-click": '<path d="M10 10l3.2 10 1.9-4.2 4.2-1.9z"/><line x1="4" y1="9.5" x2="6.5" y2="9.5"/><line x1="9.5" y1="4" x2="9.5" y2="6.5"/><line x1="5.6" y1="5.6" x2="7.3" y2="7.3"/><line x1="13.4" y1="5.6" x2="11.9" y2="7.1"/>',
        "lock": '<rect x="5" y="10.5" width="14" height="10" rx="2"/><path d="M8 10.5V7.5a4 4 0 0 1 8 0v3"/>',
        "lock-open": '<rect x="5" y="10.5" width="14" height="10" rx="2"/><path d="M8 10.5V7.5a4 4 0 0 1 7.6-1.7"/>',
        "waveform-circle": '<circle cx="12" cy="12" r="9.5"/><polyline points="6,12 8,12 9.4,8.5 11,15.5 12.6,7 14.2,17 15.6,12 18,12"/>',
        "network": '<circle cx="12" cy="5" r="2.2"/><circle cx="5" cy="18.5" r="2.2"/><circle cx="19" cy="18.5" r="2.2"/><path d="M12 7.2v5.3"/><path d="M12 12.5l-5.4 4.4"/><path d="M12 12.5l5.4 4.4"/>',
        "desktop": '<rect x="3" y="4" width="18" height="12.5" rx="1.5"/><line x1="8.5" y1="20.5" x2="15.5" y2="20.5"/><line x1="12" y1="16.5" x2="12" y2="20.5"/>',
        "bridge": '<circle cx="12" cy="5" r="2"/><circle cx="5" cy="18.5" r="2"/><circle cx="19" cy="18.5" r="2"/><path d="M11 6.8l-5 9.9" stroke-dasharray="1.6 2.4"/><path d="M13 6.8l5 9.9" stroke-dasharray="1.6 2.4"/><path d="M7.2 18.5h9.6" stroke-dasharray="1.6 2.4"/>',
        "people": '<circle cx="9" cy="8.5" r="3.2"/><path d="M3 19.5a6 6 0 0 1 12 0"/><circle cx="16.5" cy="9" r="2.6"/><path d="M16.5 14a5 5 0 0 1 4.8 5.5"/>',
        "person": '<circle cx="12" cy="12" r="9.5"/><circle cx="12" cy="10" r="3.2"/><path d="M6.4 18.6a7 7 0 0 1 11.2 0"/>',
        "arrow-down-circle": '<circle cx="12" cy="12" r="9"/><line x1="12" y1="7.5" x2="12" y2="16"/><polyline points="8.2,12.5 12,16.3 15.8,12.5"/>',
        "wifi": '<path d="M2.5 9.2a13.5 13.5 0 0 1 19 0"/><path d="M5.6 12.6a9 9 0 0 1 12.8 0"/><path d="M8.7 16a4.6 4.6 0 0 1 6.6 0"/><circle cx="12" cy="19.2" r="1.1" fill="COLOR" stroke="none"/>',
        "wifi-slash": '<path d="M2.5 9.2a13.5 13.5 0 0 1 19 0"/><path d="M5.6 12.6a9 9 0 0 1 12.8 0"/><path d="M8.7 16a4.6 4.6 0 0 1 6.6 0"/><circle cx="12" cy="19.2" r="1.1" fill="COLOR" stroke="none"/><line x1="4" y1="3.5" x2="20" y2="21"/>',
        "wifi-exclamation": '<path d="M2.5 9.2a13.5 13.5 0 0 1 16.5-2"/><path d="M5.6 12.6a9 9 0 0 1 10.2-1.8"/><path d="M8.7 16a4.6 4.6 0 0 1 5.2-1"/><circle cx="11.3" cy="19.2" r="1.1" fill="COLOR" stroke="none"/><line x1="20" y1="10.5" x2="20" y2="16"/><circle cx="20" cy="19.2" r="0.6" fill="COLOR"/>',
        "airplay": '<path d="M6 16.5H5A2.5 2.5 0 0 1 2.5 14V6.5A2.5 2.5 0 0 1 5 4h14a2.5 2.5 0 0 1 2.5 2.5V14a2.5 2.5 0 0 1-2.5 2.5h-1"/><path d="M12 14l5.2 6.5H6.8z"/>',
        "vban": '<circle cx="12" cy="5.5" r="2.5"/><circle cx="5" cy="18" r="2.5"/><circle cx="19" cy="18" r="2.5"/><line x1="10.7" y1="7.8" x2="6.3" y2="15.7"/><line x1="13.3" y1="7.8" x2="17.7" y2="15.7"/><line x1="7.7" y1="18" x2="16.3" y2="18"/>',
        "flag": '<line x1="5" y1="3.5" x2="5" y2="21"/><path d="M5 4.8c4.5-2.3 9 2 14 .2v9c-5 1.8-9.5-2.5-14-.2"/>',
        "half": '<circle cx="12" cy="12" r="9"/><path d="M12 3a9 9 0 0 0 0 18z" fill="COLOR"/>',
        "bluetooth-slash": '<polyline points="6.5,7.5 17,16.5 12,21 12,3 17,7.5 6.5,16.5"/><line x1="4" y1="3.5" x2="20" y2="21"/>',
        "bluetooth": '<polyline points="6.5,7.5 17,16.5 12,21 12,3 17,7.5 6.5,16.5"/>',
        "radiowaves": '<circle cx="12" cy="12" r="1.4" fill="COLOR" stroke="none"/><path d="M8.6 8.6a4.8 4.8 0 0 0 0 6.8"/><path d="M15.4 8.6a4.8 4.8 0 0 1 0 6.8"/><path d="M5.6 5.6a9 9 0 0 0 0 12.8"/><path d="M18.4 5.6a9 9 0 0 1 0 12.8"/>',
        "swap": '<polyline points="16,3.5 20,7.5 16,11.5"/><line x1="4" y1="7.5" x2="20" y2="7.5"/><polyline points="8,12.5 4,16.5 8,20.5"/><line x1="20" y1="16.5" x2="4" y2="16.5"/>',
        "person-alert": '<circle cx="11" cy="12" r="8.5"/><circle cx="11" cy="10" r="2.8"/><path d="M6 17.6a6.2 6.2 0 0 1 10 0"/><line x1="21" y1="2.5" x2="21" y2="7"/><circle cx="21" cy="9.8" r="0.6" fill="COLOR"/>',
        "cable": '<path d="M7 21v-5"/><rect x="4" y="9" width="6" height="7" rx="1.2"/><path d="M5.6 9V5.5M8.4 9V5.5"/><path d="M17 3v5"/><rect x="14" y="8" width="6" height="7" rx="1.2"/><path d="M15.6 15v3.5M18.4 15v3.5"/>'
    })

    function svgColor(c) {
        function hex(v) { var h = Math.round(v * 255).toString(16); return h.length < 2 ? "0" + h : h }
        return "#" + hex(c.r) + hex(c.g) + hex(c.b)
    }

    Image {
        anchors.fill: parent
        opacity: icon.color.a
        sourceSize: Qt.size(icon.size * 2, icon.size * 2)
        smooth: true
        source: {
            var body = icon.shapes[icon.name]
            if (!body) return ""
            var c = icon.svgColor(icon.color)
            var svg = '<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" '
                    + 'stroke="' + c + '" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">'
                    + body.replace(/COLOR/g, c) + '</svg>'
            return "data:image/svg+xml;utf8," + encodeURIComponent(svg)
        }
    }
}
