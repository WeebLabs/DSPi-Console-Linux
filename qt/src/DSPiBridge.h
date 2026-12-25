#ifndef DSPIBRIDGE_H
#define DSPIBRIDGE_H

#include <QElapsedTimer>
#include <QJSValue>
#include <QJsonObject>
#include <QObject>
#include <QTimer>
#include <QVariantList>
#include <QVariantMap>
#include <QVector>
#include <QString>
#include <QStringList>

extern "C" {
#include "dspi_core.h"
}

class BodePlotItem; // forward
class DeviceOperations;

// The QML speaks stable app channel ids; the core speaks firmware wire
// channel indices. App ids (same scheme as the Windows Console):
//   0, 1    inputs 1-2 (USB L/R)
//   2..10   outputs 1-9
//   11..16  inputs 3-8 (RP2350 multichannel inputs)
// Output-indexed calls (matrix, output gain/mute/delay) take an output
// index 0..numOutputChannels-1, and input-indexed calls an input index.
static constexpr int kAppChannelCount = 17;
static constexpr int kAppExtraInputFirst = 11;

class DSPiBridge : public QObject
{
    Q_OBJECT

    // Connection / device
    Q_PROPERTY(bool connected READ connected NOTIFY statusChanged)
    // A board is open over USB, whatever it speaks. `connected` is only a
    // board this Console can drive (paged protocol); a 1.1.6 board is open
    // but never connected, so only the firmware update reaches it.
    Q_PROPERTY(bool deviceOpen READ deviceOpen NOTIFY statusChanged)
    // A board is being opened and read; neither of the two above until it is
    Q_PROPERTY(bool connecting READ connecting NOTIFY statusChanged)
    // The live settings differ from the active preset (the `*` after its name)
    Q_PROPERTY(bool presetDirty READ presetDirty NOTIFY presetDirtyChanged)
    // Why the last connection attempt failed ("" if it didn't)
    Q_PROPERTY(QString connectionError READ connectionError NOTIFY statusChanged)
    Q_PROPERTY(QString selectedSerial READ selectedSerial NOTIFY stateChanged)
    Q_PROPERTY(QStringList availableSerials READ availableSerials NOTIFY devicesChanged)
    // DSPis on the bus this user can't open (the udev rule is missing)
    Q_PROPERTY(int inaccessibleDevices READ inaccessibleDevices NOTIFY inaccessibleDevicesChanged)
    Q_PROPERTY(QString platformName READ platformName NOTIFY stateChanged)
    // Highest preamp the chip applies correctly: +18 dB on RP2040, +24 on RP2350
    Q_PROPERTY(float preampMaxDB READ preampMaxDB NOTIFY stateChanged)
    Q_PROPERTY(int numInputChannels READ numInputChannels NOTIFY stateChanged)
    Q_PROPERTY(int numOutputChannels READ numOutputChannels NOTIFY stateChanged)
    // Bumped when a channel's name changed: what a binding that shows names
    // depends on
    Q_PROPERTY(int namesRevision READ namesRevision NOTIFY namesChanged)
    Q_PROPERTY(QString firmwareVersion READ firmwareVersion NOTIFY stateChanged)
    Q_PROPERTY(int compat READ compat NOTIFY stateChanged)
    Q_PROPERTY(QString compatMessage READ compatMessage NOTIFY stateChanged)
    Q_PROPERTY(float maxDelayMs READ maxDelayMs NOTIFY stateChanged)

    // Global
    Q_PROPERTY(float preampDB READ preampDB NOTIFY stateChanged)
    Q_PROPERTY(bool bypass READ bypass NOTIFY stateChanged)

    // Volume
    Q_PROPERTY(float masterVolumeDB READ masterVolumeDB NOTIFY stateChanged)
    Q_PROPERTY(float userVolumeDB READ userVolumeDB NOTIFY stateChanged)

    // Loudness
    Q_PROPERTY(bool loudnessEnabled READ loudnessEnabled NOTIFY stateChanged)
    Q_PROPERTY(float loudnessRefSPL READ loudnessRefSPL NOTIFY stateChanged)
    Q_PROPERTY(float loudnessIntensity READ loudnessIntensity NOTIFY stateChanged)
    Q_PROPERTY(int loudnessOutputMask READ loudnessOutputMask NOTIFY stateChanged)
    Q_PROPERTY(bool loudnessTreble READ loudnessTreble NOTIFY stateChanged)

    // Crossfeed
    Q_PROPERTY(bool crossfeedEnabled READ crossfeedEnabled NOTIFY stateChanged)
    Q_PROPERTY(int crossfeedPreset READ crossfeedPreset NOTIFY stateChanged)
    Q_PROPERTY(float crossfeedFreq READ crossfeedFreq NOTIFY stateChanged)
    Q_PROPERTY(float crossfeedFeed READ crossfeedFeed NOTIFY stateChanged)
    Q_PROPERTY(bool crossfeedITD READ crossfeedITD NOTIFY stateChanged)
    Q_PROPERTY(int crossfeedOutputPairMask READ crossfeedOutputPairMask NOTIFY stateChanged)

    // CPU / Status
    Q_PROPERTY(int cpu0 READ cpu0 NOTIFY statusChanged)
    Q_PROPERTY(int cpu1 READ cpu1 NOTIFY statusChanged)
    Q_PROPERTY(int activeInputChannels READ activeInputChannels NOTIFY statusChanged)

    // Presets
    Q_PROPERTY(int activePresetSlot READ activePresetSlot NOTIFY stateChanged)
    Q_PROPERTY(int presetOccupied READ presetOccupied NOTIFY stateChanged)
    Q_PROPERTY(int presetStartupMode READ presetStartupMode NOTIFY stateChanged)
    Q_PROPERTY(int presetDefaultSlot READ presetDefaultSlot NOTIFY stateChanged)
    // 0 = output (pin/IO) config stored independently, 1 = saved with presets.

    // Input source / quick-access feature toggles
    Q_PROPERTY(int inputSource READ inputSource NOTIFY stateChanged)
    Q_PROPERTY(QVariantList inputSources READ inputSources NOTIFY stateChanged)
    Q_PROPERTY(bool levellerEnabled READ levellerEnabled NOTIFY stateChanged)
    Q_PROPERTY(bool psybassEnabled READ psybassEnabled NOTIFY stateChanged)
    // Upmixer / subharmonic synth / tube modeller parameters, indexed by the
    // core's UPMIX_PARAM_* / SUBHARM_PARAM_* / TUBE_PARAM_* ids
    Q_PROPERTY(bool upmixSupported READ upmixSupported NOTIFY stateChanged)
    // Both upmixer profiles: [{params: [18 by UPMIX_PARAM_*], routes: [7 x
    // {mask, trimDb, invert}]}]
    Q_PROPERTY(QVariantList upmixProfiles READ upmixProfiles NOTIFY stateChanged)
    // Stereo spatializer (both platforms): values by SPATIAL_PARAM_* id
    Q_PROPERTY(bool spatialSupported READ spatialSupported NOTIFY stateChanged)
    Q_PROPERTY(QVariantList spatialParams READ spatialParams NOTIFY stateChanged)
    Q_PROPERTY(int spatialPairCount READ spatialPairCount NOTIFY stateChanged)
    // AC-3 / DTS decoding on the S/PDIF input: settings, the live bitstream
    // view and the strings the Inputs page and Stats show
    Q_PROPERTY(QVariantMap decode READ decode NOTIFY stateChanged)
    Q_PROPERTY(QVariantList subharmParams READ subharmParams NOTIFY stateChanged)
    Q_PROPERTY(bool subharmSolo READ subharmSolo NOTIFY stateChanged)
    Q_PROPERTY(QVariantList tubeParams READ tubeParams NOTIFY stateChanged)
    // Hardware IO (Settings): every pin, type, clock, input and control
    // interface setting in one map, and the GPIOs a user may assign
    Q_PROPERTY(QVariantMap hardware READ hardware NOTIFY stateChanged)
    // The operation the device is busy with ("savePreset", "importConfig",
    // "moveOutputPins", ...; see DeviceOperations), "" when none: what would
    // conflict with it waits. The progress is an import's, 0..1
    Q_PROPERTY(QString operation READ operation NOTIFY operationChanged)
    Q_PROPERTY(double operationProgress READ operationProgress NOTIFY operationProgressChanged)
    // The rate the pipeline runs at now, in Hz (0: unknown), as of the last
    // refreshRunningRate()
    Q_PROPERTY(int runningRate READ runningRate NOTIFY runningRateChanged)
    // The board's pin map (dspi_pin_map_json): support, GPIOs, named claims
    // and each function's availability header. Changes only when the device's
    // pin generation moves or a sweep completes, with pinMapChanged alone.
    Q_PROPERTY(QVariantMap pinMap READ pinMap NOTIFY pinMapChanged)
    // The device's saving state, apart from stateChanged: the seconds to the
    // next save move twice a second while `watchSaving` is on
    Q_PROPERTY(QVariantMap saving READ saving NOTIFY savingChanged)
    // Something on screen shows the countdown
    Q_PROPERTY(bool watchSaving READ watchSaving WRITE setWatchSaving NOTIFY watchSavingChanged)

    // Volume leveller parameters
    Q_PROPERTY(float levellerAmount READ levellerAmount NOTIFY stateChanged)
    Q_PROPERTY(int levellerSpeed READ levellerSpeed NOTIFY stateChanged)
    Q_PROPERTY(float levellerMaxGain READ levellerMaxGain NOTIFY stateChanged)
    Q_PROPERTY(float levellerGate READ levellerGate NOTIFY stateChanged)
    Q_PROPERTY(bool levellerLookahead READ levellerLookahead NOTIFY stateChanged)
    Q_PROPERTY(int levellerDetectorMask READ levellerDetectorMask NOTIFY stateChanged)
    Q_PROPERTY(int levellerApplyMask READ levellerApplyMask NOTIFY stateChanged)

    // Psychoacoustic bass parameters
    Q_PROPERTY(float psybassCutoff READ psybassCutoff NOTIFY stateChanged)
    Q_PROPERTY(float psybassHarmonics READ psybassHarmonics NOTIFY stateChanged)
    Q_PROPERTY(float psybassDrive READ psybassDrive NOTIFY stateChanged)
    Q_PROPERTY(float psybassCharacter READ psybassCharacter NOTIFY stateChanged)
    Q_PROPERTY(float psybassOriginal READ psybassOriginal NOTIFY stateChanged)
    Q_PROPERTY(int psybassOutputMask READ psybassOutputMask NOTIFY stateChanged)

    // Core1

    // Transient notice (macOS DeviceRefusalNotice): a refused write, or
    // another outcome worth a few seconds in the status area
    Q_PROPERTY(QString noticeText READ noticeText NOTIFY noticeChanged)
    Q_PROPERTY(QString noticeDetail READ noticeDetail NOTIFY noticeChanged)
    Q_PROPERTY(int noticeLines READ noticeLines NOTIFY noticeChanged)
    // "lock" for another console's device lock (macOS lock.fill), else ""
    Q_PROPERTY(QString noticeIcon READ noticeIcon NOTIFY noticeChanged)

    // Board and input source names (device-global, firmware 1.1.7)
    Q_PROPERTY(bool deviceNameSupported READ deviceNameSupported NOTIFY stateChanged)
    Q_PROPERTY(QString deviceName READ deviceName NOTIFY stateChanged)
    Q_PROPERTY(QVariantMap knownDeviceNames READ knownDeviceNames NOTIFY stateChanged)
    Q_PROPERTY(bool sourceNamesSupported READ sourceNamesSupported NOTIFY stateChanged)
    Q_PROPERTY(QStringList sourceNames READ sourceNames NOTIFY stateChanged)
    Q_PROPERTY(QVariantList allInputSources READ allInputSources NOTIFY stateChanged)

    // Output latency (OUTPUT.LATENCY*): {supported, requestedId, effectiveId,
    // effectiveUs, targetFrames, batchFrames, pending, anySlotPwm, options:
    // [{id, flags, latencyUs, batchUs, effectiveUs}]}
    Q_PROPERTY(QVariantMap latency READ latency NOTIFY stateChanged)
    // DSPi Link: the board in use is reached through another Console's hub
    // (or a bridge). Wired-only settings and firmware updates are off then.
    Q_PROPERTY(bool isRemote READ isRemote NOTIFY linkSelectionChanged)
    Q_PROPERTY(QString remoteHubName READ remoteHubName NOTIFY linkSelectionChanged)
    // "via USB (Direct)" / "via Studio (Hub)": the route of the board in use
    Q_PROPERTY(QString routeLabel READ routeLabel NOTIFY linkSelectionChanged)
    // The board in use is reached over Wi-Fi: wired-only settings and
    // firmware install are off
    Q_PROPERTY(bool onWifi READ onWifi NOTIFY linkSelectionChanged)
    // The same over Bluetooth, and either of the two
    Q_PROPERTY(bool onBluetooth READ onBluetooth NOTIFY linkSelectionChanged)
    Q_PROPERTY(bool onWireless READ onWireless NOTIFY linkSelectionChanged)
    // The device's own link: "usb", "wifi" or "ble"; for a board on a hub,
    // the hub's link to it
    Q_PROPERTY(QString deviceLink READ deviceLink NOTIFY linkSelectionChanged)
    // RADIO.PRESENCE: the board has a radio (Settings > Wireless, Bluetooth)
    Q_PROPERTY(bool radioPresent READ radioPresent NOTIFY stateChanged)
    // RADIO.BT_CONFIG answers (the Bluetooth input exists) / its sink is on
    // (input source 7 is selectable)
    Q_PROPERTY(bool bluetoothSupported READ bluetoothSupported NOTIFY stateChanged)
    // A Bluetooth input whose settings this firmware can't take from here
    Q_PROPERTY(bool bluetoothNeedsUpdate READ bluetoothNeedsUpdate NOTIFY stateChanged)

public:
    explicit DSPiBridge(QObject *parent = nullptr);
    ~DSPiBridge();

    // Property getters
    bool connected() const;
    bool deviceOpen() const;
    bool connecting() const { return m_loading && !m_quietRetry; }
    QString selectedSerial() const;
    QStringList availableSerials() const;
    int inaccessibleDevices() const { return m_inaccessible; }
    QString platformName() const;
    int numInputChannels() const;
    int numOutputChannels() const;
    QString firmwareVersion() const;
    int compat() const;
    QString compatMessage() const;
    float maxDelayMs() const;

    float preampDB() const;
    bool bypass() const;

    float masterVolumeDB() const;
    float userVolumeDB() const;

    bool loudnessEnabled() const;
    float loudnessRefSPL() const;
    float loudnessIntensity() const;
    int loudnessOutputMask() const;
    bool loudnessTreble() const;

    bool crossfeedEnabled() const;
    int crossfeedPreset() const;
    float crossfeedFreq() const;
    float crossfeedFeed() const;
    bool crossfeedITD() const;
    int crossfeedOutputPairMask() const;

    int cpu0() const;
    int cpu1() const;
    int activeInputChannels() const { return liveInputCount(); }

    int activePresetSlot() const;
    int presetOccupied() const;
    int presetStartupMode() const;
    int presetDefaultSlot() const;

    QString noticeText() const { return m_noticeText; }
    QString noticeDetail() const { return m_noticeDetail; }
    int noticeLines() const { return m_noticeLines; }
    bool deviceNameSupported() const { return usable() && state()->device_name_supported; }
    QString deviceName() const;
    QVariantMap knownDeviceNames() const { return m_knownNames; }
    bool sourceNamesSupported() const { return usable() && state()->source_names_supported; }
    QStringList sourceNames() const;
    QVariantList allInputSources() const;   // [{id, title, builtIn, detail, icon}] for the Source Names section
    QVariantMap latency() const;
    int inputSource() const;
    QVariantList inputSources() const;   // [{id, name}] available and enabled
    bool levellerEnabled() const;
    bool psybassEnabled() const;
    float levellerAmount() const { return state()->leveller_amount; }
    int levellerSpeed() const { return state()->leveller_speed; }
    float levellerMaxGain() const { return state()->leveller_max_gain_db; }
    float levellerGate() const { return state()->leveller_gate_db; }
    bool levellerLookahead() const { return state()->leveller_lookahead; }
    int levellerDetectorMask() const { return state()->leveller_detector_mask; }
    int levellerApplyMask() const { return state()->leveller_apply_mask; }
    // Upmixer v2 (two profiles, routes) on RP2350 from wire V35, the
    // spatializer on both platforms from V36 (macOS firmwareSupports*)
    bool upmixSupported() const { return usable() && state()->platform_id == 1 && state()->format_version >= 35; }
    QVariantList upmixProfiles() const;
    bool spatialSupported() const { return usable() && state()->format_version >= 36; }
    QVariantList spatialParams() const;
    int spatialPairCount() const;
    QVariantMap decode() const;
    // A decoded stream fills inputs 1-6 (L R C LFE Ls Rs)
    bool decodeActive() const {
        const auto *s = state();
        bool spdif = s->input_source == 1 || (s->input_source >= 4 && s->input_source <= 6);
        return usable() && spdif && s->bitstream_supported && (s->bitstream.flags & SPDIF_BS_FLAG_DECODE_ACTIVE);
    }
    QVariantList subharmParams() const { return floatList(state()->subharm, SUBHARM_PARAM_COUNT); }
    bool subharmSolo() const { return state()->subharm_solo; }
    QVariantList tubeParams() const { return floatList(state()->tube, TUBE_PARAM_COUNT); }
    float psybassCutoff() const { return state()->psybass_cutoff_hz; }
    float psybassHarmonics() const { return state()->psybass_harmonics_db; }
    float psybassDrive() const { return state()->psybass_drive_db; }
    float psybassCharacter() const { return state()->psybass_character_pct; }
    float psybassOriginal() const { return state()->psybass_original_db; }
    int psybassOutputMask() const { return state()->psybass_output_mask; }

    // Channel identity (app ids)
    Q_INVOKABLE bool channelExists(int ch) const;
    Q_INVOKABLE bool isInputChannel(int ch) const;
    Q_INVOKABLE int inputAppId(int input) const;   // input index -> app id
    Q_INVOKABLE float peakLevel(int ch) const;
    Q_INVOKABLE bool isClipping(int ch) const;
    Q_INVOKABLE QString channelName(int ch) const;
    Q_INVOKABLE QString channelColor(int ch) const;
    Q_INVOKABLE QString channelDescriptor(int ch) const;

    // PEQ bands (app id, band 0..9)
    Q_INVOKABLE int filterType(int ch, int band) const;
    Q_INVOKABLE float filterFreq(int ch, int band) const;
    Q_INVOKABLE float filterGain(int ch, int band) const;
    Q_INVOKABLE float filterQ(int ch, int band) const;
    Q_INVOKABLE float filterQp(int ch, int band) const;
    Q_INVOKABLE bool filterBypass(int ch, int band) const;

    // Crossover bands (output app id, band 0..3)
    Q_INVOKABLE int crossoverType(int ch, int band) const;
    Q_INVOKABLE float crossoverFreq(int ch, int band) const;
    Q_INVOKABLE bool crossoverBypass(int ch, int band) const;

    // Inputs (input index)
    Q_INVOKABLE float inputPreampDB(int input) const;
    float preampMaxDB() const { return dspi_preamp_max_db(m_core); }

    // Outputs (output index)
    Q_INVOKABLE bool outputEnabled(int idx) const;
    Q_INVOKABLE bool outputMuted(int idx) const;
    Q_INVOKABLE float outputGainDB(int idx) const;
    Q_INVOKABLE float outputDelayMS(int idx) const;

    // Matrix (input index, output index)
    Q_INVOKABLE bool matrixRouting(int input, int output) const;
    Q_INVOKABLE float matrixGain(int input, int output) const;
    Q_INVOKABLE bool matrixInvert(int input, int output) const;
    Q_INVOKABLE int numPinOutputs() const;

    Q_INVOKABLE QString presetName(int slot) const;
    Q_INVOKABLE bool isPresetOccupied(int slot) const;


    // Setters
    // alone: an Alt drag, which leaves the channels linked with this one where
    // they are. Where the link holds one value for all it has no effect.
    Q_INVOKABLE void setInputPreamp(int input, float db, bool sendOnly = false, bool alone = false);
    Q_INVOKABLE void setBypass(bool en);

    Q_INVOKABLE void setMasterVolume(float db, bool sendOnly = false);
    Q_INVOKABLE void setUserVolume(float db, bool sendOnly = false);

    Q_INVOKABLE void setFilter(int ch, int band, int type, float freq, float gain, float q);
    // Another type for the band, keeping its frequency, Q and gain (macOS retyped)
    Q_INVOKABLE void retypeBand(int ch, int band, int type);
    Q_INVOKABLE void setLinkwitzTransform(int ch, int band, float f0, float q0, float fp, float qp);
    Q_INVOKABLE void setBandBypass(int ch, int band, bool bypass);
    Q_INVOKABLE void setCrossover(int ch, int band, int type, float freq);
    Q_INVOKABLE void setCrossoverBypass(int ch, int band, bool bypass);

    Q_INVOKABLE void setLoudness(bool en);
    Q_INVOKABLE void setLoudnessRef(float spl, bool sendOnly = false);
    Q_INVOKABLE void setLoudnessIntensity(float pct, bool sendOnly = false);
    Q_INVOKABLE void setLoudnessOutputMask(int mask);
    Q_INVOKABLE void setLoudnessTreble(bool en);

    Q_INVOKABLE void setCrossfeed(bool en);
    Q_INVOKABLE void setCrossfeedPreset(int p);
    Q_INVOKABLE void setCrossfeedFreq(float freq, bool sendOnly = false);
    Q_INVOKABLE void setCrossfeedFeed(float feed, bool sendOnly = false);
    Q_INVOKABLE void setCrossfeedITD(bool en);
    Q_INVOKABLE void setCrossfeedOutputPairMask(int mask);

    Q_INVOKABLE void setMatrixRoute(int input, int output, bool enabled, float gain, bool invert);
    Q_INVOKABLE bool setOutputEnable(int output, bool enabled);
    Q_INVOKABLE void setOutputGain(int output, float db, bool alone = false);
    Q_INVOKABLE void sendOutputGainToDevice(int output, float db, bool alone = false);
    Q_INVOKABLE void setOutputMute(int output, bool muted);
    Q_INVOKABLE void setOutputDelay(int output, float ms, bool alone = false);
    Q_INVOKABLE void sendOutputDelayToDevice(int output, float ms, bool alone = false);
    Q_INVOKABLE int setOutputPin(int output, int pin);

    Q_INVOKABLE void setChannelName(int ch, const QString &name);
    Q_INVOKABLE void resetChannelNames();   // every channel back to its default name

    // These run on a worker, in the order asked; `done(status)` has the
    // PRESET_* / FLASH_* status, 0xFF when the device left or did not answer
    Q_INVOKABLE void savePreset(int slot, const QJSValue &done = QJSValue());
    bool presetDirty() const { return m_presetDirty; }
    QString connectionError() const { return m_connectionError; }
    // Drop the connection, rescan USB and reconnect (the same device if it's
    // still there)
    Q_INVOKABLE void rescan();
    // Install the udev rule through pkexec (asks for a password); answers
    // with udevRuleInstalled. The hot-plug poll then finds the device.
    Q_INVOKABLE void installUdevRule();
    // What differs from the active preset, one sentence each
    Q_INVOKABLE QStringList presetChanges() const;
    Q_INVOKABLE void loadPreset(int slot, const QJSValue &done = QJSValue());
    Q_INVOKABLE void deletePreset(int slot, const QJSValue &done = QJSValue());
    Q_INVOKABLE void copyPreset(int fromSlot, int toSlot, const QJSValue &done = QJSValue());
    Q_INVOKABLE void setPresetName(int slot, const QString &name);
    Q_INVOKABLE void setPresetStartup(int mode, int slot);

    Q_INVOKABLE void loadParams(const QJSValue &done = QJSValue());
    // The sound back to its defaults, not saved; presets and device settings stay
    Q_INVOKABLE void resetSound(const QJSValue &done = QJSValue());
    // False when the request did not go out (another console holds the device)
    Q_INVOKABLE bool enterBootloader();


    Q_INVOKABLE void scanDevices();
    Q_INVOKABLE void selectDevice(const QString &serial);
    // DSPi Link put another board or route in the core's slot (or the one
    // in use came back online): reload as after selectDevice when it differs
    // from what is loaded. `sel` is dspi_link_selection_json.
    void adoptLinkSelection(const QVariantMap &sel, const QString &routeLabel, bool reattached = false);
    bool isRemote() const { return m_isRemote; }
    bool onWifi() const { return m_onWifi; }
    bool onBluetooth() const { return m_onBluetooth; }
    bool onWireless() const { return m_onWifi || m_onBluetooth; }
    QString deviceLink() const;
    bool radioPresent() const { return usable() && state()->radio_present; }
    bool bluetoothSupported() const { return usable() && state()->bluetooth_supported; }
    bool bluetoothNeedsUpdate() const { return usable() && state()->bluetooth_needs_update; }
    // The wireless link's status (dspi_wifi_status_json), from
    // WifiController: follows the link kind, and gives up a board that was
    // expected back and did not come
    void setWifiStatus(const QVariantMap &status);
    // Bluetooth's switches were written: the input source list follows
    Q_INVOKABLE void refreshBluetoothConfig();
    QString remoteHubName() const { return m_remoteHubName; }
    QString routeLabel() const { return m_routeLabel; }
    // --no-usb: this instance never opens a USB board (a second instance
    // for testing DSPi Link on one machine). Set before constructing.
    static void setUsbDisabled(bool off) { s_usbDisabled = off; }
    static bool usbDisabled() { return s_usbDisabled; }
    Q_INVOKABLE void disconnectDevice();
    Q_INVOKABLE void reconnect();

    Q_INVOKABLE void setInputSource(int source);

    // Show a transient message where refusals show (macOS notice.show)
    // An outcome that went well, neutral with a check mark
    Q_INVOKABLE void showSuccess(const QString &text, int seconds = 3);
    Q_INVOKABLE void showNotice(const QString &text, const QString &detail = QString(), int seconds = 8, int lines = 1);
    // A command or flow refused because another console holds the device
    // lock: shown for a few seconds with a lock (macOS DeviceLock.notice)
    void showLockNotice(const QString &text);
    // A Wi-Fi link change ("USB disconnected. Continuing over Wi-Fi."):
    // informational, for 6 s (macOS DeviceLinkStatus notice)
    void showLinkNotice(const QString &text);
    QString noticeIcon() const { return m_noticeIcon; }

    // Names: the user's name when set, else the built-in one
    Q_INVOKABLE QString inputSourceTitle(int source) const;
    Q_INVOKABLE QString builtInSourceTitle(int source) const;
    Q_INVOKABLE QString deviceTitle(const QString &serial) const;   // picker title
    Q_INVOKABLE QString sanitizeName(const QString &name) const;    // printable ASCII, 31 chars
    Q_INVOKABLE void setDeviceName(const QString &name);
    Q_INVOKABLE void setSourceName(int source, const QString &name);

    // Output latency
    Q_INVOKABLE void refreshOutputLatency();
    Q_INVOKABLE void setOutputLatency(int id);
    Q_INVOKABLE void setLevellerEnabled(bool en);
    Q_INVOKABLE void setPsybassEnabled(bool en);

    // Leveller (sendOnly = live drag: no stateChanged, avoids feedback)
    Q_INVOKABLE void setLevellerAmount(float pct, bool sendOnly = false);
    Q_INVOKABLE void setLevellerSpeed(int speed);
    Q_INVOKABLE void setLevellerMaxGain(float db, bool sendOnly = false);
    Q_INVOKABLE void setLevellerGate(float db, bool sendOnly = false);
    Q_INVOKABLE void setLevellerLookahead(bool en);
    Q_INVOKABLE void setLevellerMasks(int detector, int apply);

    // Psybass: param 0 cutoff, 1 harmonics, 2 drive, 3 character, 4 original
    Q_INVOKABLE void setPsybassParam(int param, float value, bool sendOnly = false);
    Q_INVOKABLE void setPsybassOutputMask(int mask);
    // ── Hardware IO. Setters return the PIN_CONFIG_* status (255 = no reply)
    QVariantMap hardware() const;
    // How and when the device stores its settings (STORE.SAVE_STATE and
    // friends): {supported, status (SAVE_STATUS_*), seconds, lastResult,
    // policyMode, policySeconds, undoKind, undoSlot, ledMode, changesPredate,
    // temporaryByAutomation, automaticText, temporaryText}
    QVariantMap saving() const;
    bool watchSaving() const { return m_watchSaving; }
    void setWatchSaving(bool on);
    // ── Pin map (macOS PinMap / PinOwnership / PinPicker). The device owns
    // every pin rule; these read its answers.
    QVariantMap pinMap() const { return m_pinMap; }
    int namesRevision() const { return m_namesRevision; }
    // A pin view appeared (on) or went away: while any is on screen the
    // refresh sweeps every function's availability
    Q_INVOKABLE void watchPinMap(bool on);
    Q_INVOKABLE void watchCsPins(int slot, bool on);
    // Re-read the map if its generation moved (force: whatever it says)
    // on a worker, one at a time. pinMapChanged says when it is in
    Q_INVOKABLE void refreshPinMap(bool force = false);
    // Picker rows [{pin, enabled, note}] for an availability key ("output:0",
    // "pwm:1", "bck:0", "mck", "spdif:2", "i2s:0", "dac", "adatTx", "adatRx",
    // "uart", "i2c", "cs:<slot>:<type>"). mode -1 follows the in-use flag,
    // 0 claim, 1 store; group -1 = every group; current 255 = none.
    Q_INVOKABLE QVariantList pinChoices(const QString &key, int function, int index, int role = 0, int group = -1,
                                        int current = 255, int mode = -1, bool shareable = false) const;
    // Active owners of a pin other than (function, index); "" when free
    Q_INVOKABLE QString pinOwner(int pin, int function = 0, int index = 0) const;
    // "GPIO n is held by X. Free it before enabling." for a function that is off
    Q_INVOKABLE QString pinStartWarning(const QString &key, int function, int index, int pin) const;
    // ". Held by X; free it before enabling" after storing a held pin
    Q_INVOKABLE QString pinStoredNote(int pin, int function, int index) const;
    // "GPIO n is held by X; ..." from a fresh claim list; "" when nobody holds them
    Q_INVOKABLE QString pinConflict(int function, int index, const QVariantList &pins) const;
    // Move output data pins through the pin I/O routine (pins[slot], 255 =
    // leave); resetRight restores the PWM right pins too. done({problems, notes})
    Q_INVOKABLE void moveOutputPins(const QVariantList &pins, bool resetRight, const QJSValue &done = QJSValue());
    Q_INVOKABLE void setPwmLevel(int slot, int level);
    // INPUT.SPDIF_RX_COUNT: how many S/PDIF inputs the block holds (1-4)
    Q_INVOKABLE int setSpdifRxCount(int count);
    Q_INVOKABLE int setOutputType(int slot, int kind);
    Q_INVOKABLE int setI2sBckPin(int role, int pin);
    Q_INVOKABLE int setI2sClockPinMode(int mode);
    Q_INVOKABLE int setMckEnabled(bool enabled);
    Q_INVOKABLE int setMckPin(int pin);
    Q_INVOKABLE int setMckMultiplier(int mult);
    Q_INVOKABLE int setAdatOutEnabled(bool enabled);
    Q_INVOKABLE int setAdatOutPin(int pin);
    Q_INVOKABLE int setSpdifRxPin(int index, int pin);
    Q_INVOKABLE int setI2sRxPin(int pair, int pin);
    Q_INVOKABLE int setI2sInputChannels(int channels);
    Q_INVOKABLE int setAdatInputEnabled(bool enabled);
    // Input block switches (INPUT.SPDIF_RX_ENABLE / I2S_RX_ENABLE): a source
    // is selectable only while its block is on. PIN_CONFIG_* status.
    Q_INVOKABLE int setSpdifRxEnabled(bool enabled);
    Q_INVOKABLE int setI2sInputEnabled(bool enabled);
    Q_INVOKABLE int setAdatInputPin(int pin);
    Q_INVOKABLE int setAdatInputClockMode(int mode);
    Q_INVOKABLE void setInputRate(int index);
    Q_INVOKABLE void setI2sClockMode(int mode);
    Q_INVOKABLE void setLgSoundSync(bool enabled);
    // DAC mute: applied by the device later; dacMuteApplied reports the outcome
    Q_INVOKABLE void setDacMute(bool enabled, bool activeLow, int pin, int holdMs, int releaseMs);
    Q_INVOKABLE int testDacMute();
    // Control interfaces: ctrlIfaceApplied(which 0 = UART / 1 = I2C, status)
    Q_INVOKABLE void setUart(bool enabled, int txPin, int rxPin, bool notify, int baud);
    Q_INVOKABLE void setI2c(bool enabled, int sdaPin, int sclPin, int address);
    Q_INVOKABLE void refreshCtrlIfaces();
    // Live readings for the pages that show them
    // Read on a worker, then done(status), {} when the device did not answer
    Q_INVOKABLE void fetchInputLock(int which, const QJSValue &done);   // 0 I2S slave, 1 ADAT in
    Q_INVOKABLE void fetchAdatOutStatus(const QJSValue &done);
    int runningRate() const { return m_runningRate; }
    Q_INVOKABLE void refreshRunningRate();

    // Upmixer v2: any of the 18 parameters of either profile, one route,
    // a whole profile (a layout), and a fresh read when the window opens
    Q_INVOKABLE void setUpmixProfileParam(int profile, int id, float value, bool sendOnly = false);
    Q_INVOKABLE void setUpmixRoute(int profile, int gen, int mask, float trimDb, bool invert);
    Q_INVOKABLE void applyUpmixProfile(int profile, const QVariantMap &p);
    Q_INVOKABLE void refreshUpmixConfig();
    Q_INVOKABLE void refreshSpatialConfig();
    // Stereo spatializer
    Q_INVOKABLE void setSpatialParam(int id, float value, bool sendOnly = false);
    Q_INVOKABLE void applySpatialConfig(bool enabled, int mode, int pairs, const QVariantList &floats);
    // AC-3 / DTS decode settings (a device setting, like the limiter)
    Q_INVOKABLE void setDecodeConfig(bool enabled, int drc, int dialnorm);
    Q_INVOKABLE void refreshBitstreamStatus();
    // After anyone read the bitstream view into the core (Stats does)
    void bitstreamFetched();
    Q_INVOKABLE void setSubharmParam(int id, float value, bool sendOnly = false);
    Q_INVOKABLE void setSubharmSolo(bool solo);
    Q_INVOKABLE void setTubeParam(int idx, float value, bool sendOnly = false);
    // Live readings, polled by the tool windows while they are open
    Q_INVOKABLE QVariantMap fetchUpmixStatus();
    Q_INVOKABLE void fetchSubharmHeadroom(const QJSValue &done);   // done(dB), 0 on failure
    Q_INVOKABLE QVariantList fetchSubharmMeter();         // 0..1 per output

    // Matrix helpers
    Q_INVOKABLE void directRouting();          // input k -> output k at 0 dB
    Q_INVOKABLE void clearRouting();           // disconnect all, keep gains/polarity

    Q_INVOKABLE int liveInputCount() const;

    // Whole-list band operations (crossover = the XO tab of an output)
    Q_INVOKABLE void clearPeq(int ch);
    Q_INVOKABLE void clearAllBands(int ch, bool crossover);
    Q_INVOKABLE void setAllBandsBypass(int ch, bool bypass, bool crossover);
    Q_INVOKABLE bool canSetAllBypass(int ch, bool bypass, bool crossover) const;

    // Output limiter (output index)
    Q_INVOKABLE bool limiterEnabled(int out) const;
    Q_INVOKABLE float limiterThreshold(int out) const;
    Q_INVOKABLE float limiterRelease(int out) const;
    Q_INVOKABLE int limiterLinkGroup(int out) const;
    Q_INVOKABLE float limiterReduction(int out) const;   // dB, > 0 while limiting
    // A gauge on screen: the gain reduction is read only for those
    Q_INVOKABLE void watchLimiters(bool on) { m_limiterWatchers = qMax(0, m_limiterWatchers + (on ? 1 : -1)); }
    Q_INVOKABLE void setLimiterEnabled(int out, bool en);
    Q_INVOKABLE void setLimiterThreshold(int out, float db, bool sendOnly = false);
    Q_INVOKABLE void setLimiterRelease(int out, float ms, bool sendOnly = false);
    Q_INVOKABLE void setLimiterLinkGroup(int out, int group);
    Q_INVOKABLE void copyLimiterToAll(int out);
    Q_INVOKABLE void linkAllLimiterPairs();
    Q_INVOKABLE void unlinkAllLimiters();
    Q_INVOKABLE void disableAllLimiters();

    // Channel clipboard (Copy / Paste Parameters)
    Q_INVOKABLE void copyChannel(int ch);
    Q_INVOKABLE bool canPaste() const;
    Q_INVOKABLE void pasteChannel(int ch);

    // The core, for the spectrum analyser controller
    FfiCore *core() const { return m_core; }
    // The core's state, for the other controllers
    const DspState *state() const;
    // A main output's slot that does not run. The first one keeps running,
    // with no pin, while the switch is off
    bool outputSlotStopped(int slot) const;
    // Settings were written without the setters here: refresh what shows them
    void settingsWritten();

    // For configuration and filter file imports
    // Everything changed outside the setters: redraw from the core's state
    void refreshAll();
    // Preset, import, pin and undo operations, one at a time on a worker
    DeviceOperations *operations() const { return m_operations; }
    QString operation() const;
    double operationProgress() const;
    // Call a QML callback, if there is one
    void answer(const QJSValue &callback, const QJSValueList &args);
    QJSValue scriptValue(const QVariantMap &map);
    // The engine the callbacks come from (a context property has none itself)
    void setScriptEngine(QJSEngine *engine) { m_engine = engine; }
    // From DeviceOperations: an operation ended (its result was delivered),
    // or the whole state was read again
    void operationEnded();
    void reloaded(const QJsonObject &result);
    // A device backup or restore holds the core (an apply keeps its lock for
    // up to ~0.5 s): the periodic reads wait until it ends rather than stall
    // the UI thread on the lock
    bool deviceFlowRunning() const { return m_deviceFlowRunning || m_loading; }
    void setDeviceFlowRunning(bool on);

    // Magnitude curve access for C++ BodePlotItem (app ids)
    void getMagnitudeCurve(int ch, double *out);
    // Phase (degrees) of a channel's PEQ and crossover bands, 201 points
    void getPhaseCurve(int ch, bool unwrap, double *out);

    // ── On-graph editor support (C++ only) ──
    // The channel's PEQ bands (BANDS_PER_CHANNEL) and, for an output, its
    // crossover bands; false if the channel doesn't exist
    bool channelBands(int ch, FilterParams *bands, FilterParams *xover, int *xoverCount) const;
    // dB the graph adds to the channel's curve (output gain, input preamp)
    float channelGainOffset(int ch) const;
    // Bypass Master EQ switches this channel's bands off (inputs 1-2): its curve is flat
    bool channelEqBypassed(int ch) const;
    // Mid-drag: device (and linked partner) only, no signals
    void sendBandLive(int ch, int band, const FilterParams &p);
    // Release: write the bands once, then refresh everything
    void commitBands(int ch, const QVector<int> &bands, const QVector<FilterParams> &params);
    bool isMagnitudeDirty(int ch) const;
    void clearMagnitudeDirty(int ch);

    // Channel visibility for graph (app ids)
    Q_INVOKABLE bool channelVisible(int ch) const;
    // The dashboard's default curves (macOS applyDefaultVisibility): every
    // active input and every enabled output
    Q_INVOKABLE void applyDefaultVisibility();
    Q_INVOKABLE void setChannelVisible(int ch, bool visible);

signals:
    void operationChanged();
    void operationProgressChanged();
    void stateChanged();
    void statusChanged();
    void devicesChanged();
    void inaccessibleDevicesChanged();
    void udevRuleInstalled(bool ok, const QString &message);
    // The signal generator started or stopped (on the device or elsewhere)
    void siggenNotified();
    void presetDirtyChanged();
    void savingChanged();
    void watchSavingChanged();
    // An aux output changed, or IR learning finished
    void csNotified(bool aux, bool learn, bool automation);
    // A batch of device notifications arrived (the Interrupt Monitor reads them)
    void notificationsArrived();
    void deviceArrived(const QString &serial);
    void deviceDeparted(const QString &serial);
    void magnitudesChanged();
    // The input channel set changed (S/PDIF decoding, the host's USB format):
    // the dashboard re-derives its curves, a channel page drops its snapshot
    void defaultVisibilityReset();
    void runningRateChanged();
    // An output was switched on or off, here or elsewhere
    void outputEnableChanged(int output, bool enabled);
    void dacMuteApplied(bool accepted);
    // An edit of this kind (HISTORY_*) is about to be sent: undo notes what
    // the device holds first
    void aboutToEdit(int kind);
    // An accepted output count or switch change runs now, or never came
    void outputBlockSettled(bool landed);
    void noticeChanged();
    void ctrlIfaceApplied(int which, int status);
    void pinMapChanged();
    void namesChanged();
    // A value shown on the graph changed mid-drag (output gain): redraw
    // straight away, without the full stateChanged refresh
    void previewChanged();
    // The USB side changed (opened, closed, plugged, unplugged): the hub
    // re-reads what it shares
    void usbChanged();
    void linkSelectionChanged();
    // A RADIO (0x12) or Bluetooth (0x13 state, 0x14 now playing)
    // notification arrived: NOTIFY_RADIO / NOTIFY_BT_STATE / NOTIFY_BT_NOW_PLAYING
    void radioNotified(int flags);

private slots:
    void pollStatus();
    void pollHotplug();
    void processNotifications();

private:
    friend class ChannelLinksController;   // the channel numbering
    static bool s_usbDisabled;
    bool m_isRemote = false;
    bool m_onWifi = false;             // the core's slot holds the Wi-Fi link
    bool m_onBluetooth = false;        // or the Bluetooth one
    // The board in use is restarting (or the computer slept) and expected
    // back: the selection stays until it is, or the wait ends
    QString m_awaited;
    quint64 m_stateEpoch = 0;          // dspi_state_epoch when the state was loaded
    void dropSelection();
    void updateAvailable();
    void pickUsbBoard();
    QVariantMap wifiStatus() const;
    QString m_remoteHubName, m_routeLabel;
    QString m_hubLink;                 // the hub's link to the board
    QString m_linkKey;                 // what is loaded: "local:<serial>" / "<hub>:<serial>"
    bool m_loadOk = false;             // its state was read
    quint64 m_loadGeneration = 0;      // bumps on every load: stale async reads are dropped
    bool m_statusInFlight = false;     // a meter read is running
    int m_dacMuteEdit = 0;             // which DAC mute edit is being confirmed
    bool m_deviceFlowRunning = false;  // a backup or restore holds the core
    bool m_staleNotifications = false; // the next batch is what the run held back
    bool m_loading = false;            // a worker opens or reads the board
    bool m_quietRetry = false;         // the poll tries a board again that did not open
    QString m_unopened;                // that board
    FfiJob *m_loadJob = nullptr;
    bool m_notifyDeferred = false;     // notifications waited for the gate above
    void endLoading();
    void openBoard(const QString &serial, bool quiet);
    void beginLoad(const QString &serial, bool worker);
    void runLoad(FfiJob *job, bool opening, bool overNetwork);
    void loaded(FfiJob *job, bool opening, quint64 generation);
    void showNothingYet();
    // `read` false: a hub board whose session is not up yet (pairing): its
    // state arrives with the session, so nothing is read or reported now
    // `overNetwork`: a hub or Wi-Fi route, read on a worker
    void loadSelectedDevice(const QString &serial, bool read = true, bool overNetwork = false);
    void finishLoad(const QString &serial, bool ok, bool attempted);
    void applyStatus(SystemStatus newStatus, bool limiterRead, const float *gr, bool limiterTick);
    FfiCore *m_core = nullptr;
    SystemStatus m_status = {};
    QString m_selectedSerial;
    QStringList m_availableSerials;
    int m_inaccessible = 0;
    void updateInaccessible();
    QTimer *m_statusTimer = nullptr;
    QTimer *m_hotplugTimer = nullptr;
    // Device notifications are applied at most every 30 ms (a turning
    // hardware knob sends many), each batch with one stateChanged
    QTimer *m_notifyTimer = nullptr;
    QTimer *m_heldTimer = nullptr;        // partner values held back during a local edit
    QTimer *m_saveTimer = nullptr;        // the seconds to a save, while shown
    QTimer *m_outputBlockTimer = nullptr; // an accepted slot count or switch not running yet
    int m_outputBlockPolls = 0;
    bool m_watchSaving = false;
    bool m_linkDrag = false;
    bool m_presetDirty = false;
    QString m_connectionError;
    void updatePresetDirty();
    int hardwareEdited(int status);   // emits, returns status
    QElapsedTimer m_lastNotify;

    // Magnitude caching (app ids)
    bool m_magnitudeDirty[kAppChannelCount] = {};
    double m_magnitudeCache[kAppChannelCount][MAGNITUDE_POINTS] = {};
    bool m_magnitudeValid[kAppChannelCount] = {};

    // Channel visibility (app ids)
    bool m_channelVisible[kAppChannelCount];

    static QVariantList floatList(const float *v, int n);
    bool usable() const;              // connected to compatible firmware
    int wire(int appCh) const;        // app id -> wire channel, -1 if absent
    int appId(int wireCh) const;      // wire channel -> app id, -1 if absent
    int outputOf(int appCh) const;    // output index of an output app id, else -1
    int inputOf(int appCh) const;     // input index of an input app id, else -1
    void markAllDirty();
    void syncBypassCurves();
    void noteEnabledOutputs(bool announce);
    uint32_t m_enabledOutputs = 0;      // as last announced by outputEnableChanged
    int m_liveInputs = 2;               // as last shown by the default curves
    // What this computer last played to the open USB board (HostAudioFormat),
    // kept per board: 0 = never seen, or not a board on this computer
    void readHostInputs();
    int m_hostInputs = 0;
    QString m_hostSerial, m_hostStream;
    bool m_curvesBypassed = false;      // the cached input curves were computed bypassed
    void markDirty(int appCh);
    void markLinkedDirty(int appCh);
    void writeOutputGain(int output, float db, bool alone);
    void writeOutputDelay(int output, float ms, bool alone);
    void noteLinkDrag(bool active);
    void savingUpdated();
    void updateSavePoll();
    void awaitOutputBlock();
    void adoptStoredLinks();
    void computeCurve(int appCh);

    void applyFilter(int ch, int band, const FilterParams &p);
    float m_limiterGR[MAX_OUTPUTS] = {};
    qint64 m_lastClipMs[MAX_CHANNELS] = {};      // per wire channel, 0 = never
    int m_limiterWatchers = 0;
    QStringList m_namesShown;
    int m_namesRevision = 0;
    int m_pollTick = 0;
    int m_decodeTick = 0;      // decimates the bitstream re-read (16 polls)
    bool m_wasDecoding = false;
    // The decode flag the curve defaults last followed (macOS
    // publishBitstreamStatus): two inputs become six or back
    bool m_layoutDecoding = false;
    QByteArray m_bitstreamShown;  // the bitstream fields the pages last showed

    struct ChannelClip {
        bool valid = false;
        bool output = false;
        FilterParams filters[BANDS_PER_CHANNEL];
        FilterParams xover[MAX_XOVER_BANDS];
        float gain = 0, delay = 0;
        bool mute = false;
    } m_clip;

    static void hotplugCallback(uint8_t event, const char *serial, void *userData);
    static void notifyCallback(void *userData);
    void scheduleNotifications();
    static void refusalCallback(void *userData);
    void processRefusals();
    bool m_resyncPending = false;

    void setNotice(const QString &text, const QString &detail, int ms, int lines);
    QString m_noticeText, m_noticeDetail, m_noticeIcon;
    int m_noticeLines = 1;
    QTimer *m_noticeTimer = nullptr;

    QVariantMap m_knownNames;          // serial -> board name read this session
    void rememberDeviceName();
    static QString nameString(const uint8_t *name);

    QVariantMap m_pinMap;
    void loadPinMap();
    void reportPinSubstitutions();
    int m_pinRetrySoon = 0;            // BUSY retries in a row (limit 20)
    int m_pinRetryLater = 0;           // lock / timeout retries in a row (limit 5)
    bool m_pinRetryPending = false;
    bool m_pinWatchRefresh = false;
    void scheduleWatchRefresh();

    QTimer *m_latencyTimer = nullptr;  // polls a latency change until applied
    int m_latencyPolls = 0;
    QString m_latencySerial;
    // Reads a window's timer asks for over a hub or Wi-Fi: on a worker, one
    // at a time per kind, their results dropped when the board changed
    struct AsyncRead {
        bool inFlight = false;
        quint64 generation = 0;
        bool busy(quint64 g) const { return inFlight && generation == g; }
    };
    AsyncRead m_pinRead;               // the pin map
    int m_pinAgain = 0;                // asked for during a read: 1, or 2 forced
    bool m_pinReport = false;          // say which pins the device replaced once it is in
    void pinMapRead(uint32_t result);
    AsyncRead m_upmixRead, m_subharmRead, m_latencyRead, m_rateRead;
    int m_runningRate = 0;
    QVariantMap m_upmixStatus;          // the last upmixer telemetry read that way
    QVariantList m_subharmMeter;        // and the last synth meter
    // One read of a kind at a time, on a worker; asked for again meanwhile, it
    // reads once more. `then` gets the value here, for the same board only.
    struct WorkerRead {
        AsyncRead read;
        bool again = false;
    };
    QHash<QString, WorkerRead> m_workerReads;
    void readOnWorker(const QString &kind, std::function<QVariant()> fetch, std::function<void(const QVariant &)> then);
    bool slowLink() const { return m_isRemote || onWireless(); }
    // Reads that would wait on the device behind something else run on a worker
    bool readsWait() const;
    DeviceOperations *m_operations = nullptr;
    QJSEngine *m_engine = nullptr;
    // An operation or a flow changes the state: what follows it waits
    bool stateHeld() const;
    void runPresetOperation(const QJsonObject &op, const QJSValue &done);
    void latencyPolled(bool read, bool pending);
};

#endif // DSPIBRIDGE_H
