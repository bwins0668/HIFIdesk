package net.cnhifi.hiresdap

import android.media.AudioDeviceInfo
import android.media.AudioTrack
import androidx.compose.ui.graphics.Color
import net.cnhifi.hiresdap.audio.DirectAudioTrackEngine
import net.cnhifi.hiresdap.audio.OutputPcmFormat
import net.cnhifi.hiresdap.state.AppSettings
import net.cnhifi.hiresdap.audio.PlaybackNotificationMeta
import net.cnhifi.hiresdap.state.AppViewModel
import net.cnhifi.hiresdap.state.BoundedNativeEventQueue
import net.cnhifi.hiresdap.state.DapJson
import net.cnhifi.hiresdap.state.removePrefixIgnoreCaseSafe
import net.cnhifi.hiresdap.state.stripPrefixIgnoreCaseSafe
import net.cnhifi.hiresdap.widget.HiResPlayerAppWidget
import net.cnhifi.hiresdap.state.DapTab
import net.cnhifi.hiresdap.state.HardwareAudioCapabilities
import net.cnhifi.hiresdap.state.TaskStage
import net.cnhifi.hiresdap.ui.components.formatGracefulStopLabel
import net.cnhifi.hiresdap.ui.components.localizeAudioPipelineLabel
import net.cnhifi.hiresdap.ui.theme.PureBlackColors
import net.cnhifi.hiresdap.ui.theme.ReferenceGraphiteColors
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import kotlin.math.max
import kotlin.math.min
import kotlin.math.pow

class V7RegressionTest {

    @Test
    fun v7_parsePlaybackMeta_routeHonesty_neverMislabellingMixerFallbackAsExclusive() {
        // 1. User preference `wasapiExclusive = true` & `bitPerfectMode = true` while Android
        //    falls back to shared system mixer (`directHardwareActive = false`, `usbUac2Active = false`)
        val fallbackJson = """
            {
                "isPlaying": true,
                "wasapiExclusive": true,
                "bitPerfectMode": true,
                "directHardwareActive": false,
                "usbUac2Active": false,
                "signalPath": {
                    "dspState": "DISABLED",
                    "exclusiveActive": false,
                    "osMixerResampled": true
                }
            }
        """.trimIndent()
        val fallbackMeta = DapJson.parsePlaybackMeta(fallbackJson)
        assertFalse(fallbackMeta.exclusiveActive)
        assertFalse(fallbackMeta.directHardwareActive)
        assertFalse(fallbackMeta.usbUac2Active)
        assertEquals("androidTrackFallback", fallbackMeta.activeOutputChannel)
        assertEquals("DISABLED", fallbackMeta.signalPath.dspState)

        // 2. Verified Built-in Direct Hardware PCM (`AudioOut_1D` / API 34 `MIXER_BEHAVIOR_BIT_PERFECT`)
        val directHwJson = """
            {
                "isPlaying": true,
                "wasapiExclusive": true,
                "directHardwareActive": true,
                "usbUac2Active": false,
                "signalPath": {
                    "dspState": "DISABLED",
                    "exclusiveActive": true
                }
            }
        """.trimIndent()
        val directMeta = DapJson.parsePlaybackMeta(directHwJson)
        assertTrue(directMeta.exclusiveActive)
        assertTrue(directMeta.directHardwareActive)
        assertFalse(directMeta.usbUac2Active)
        assertEquals("builtinDirect", directMeta.activeOutputChannel)

        // 3. Kernel-bypass USB UAC2 Exclusive mode
        val uac2Json = """
            {
                "isPlaying": true,
                "directHardwareActive": true,
                "usbUac2Active": true,
                "dopActive": true,
                "signalPath": {
                    "dspState": "DISABLED",
                    "exclusiveActive": true
                }
            }
        """.trimIndent()
        val uac2Meta = DapJson.parsePlaybackMeta(uac2Json)
        assertTrue(uac2Meta.exclusiveActive)
        assertTrue(uac2Meta.usbUac2Active)
        assertTrue(uac2Meta.dopActive)
        assertEquals("usbUac2", uac2Meta.activeOutputChannel)
    }

    @Test
    fun v7_parseFullLibraryDedupReport_and_progress_rustWireKeyParity() {
        val rustWireReportJson = """
            {
                "scannedTracks": 120,
                "scannedAlbums": 18,
                "includeSimilar": true,
                "preferOriginalDropLive": true,
                "includeStandaloneLive": false,
                "trackRecoverableBytes": 52428800,
                "albumRecoverableBytes": 629145600,
                "elapsedMs": 142,
                "trackGroups": [
                    {
                        "groupKey": "grp-track-1",
                        "displayTitle": "晴天",
                        "displayArtist": "周杰伦",
                        "matchKind": "live_variant",
                        "recoverableBytes": 52428800,
                        "members": [
                            {
                                "sizeBytes": 36700160,
                                "qualityScore": 900,
                                "recommendedKeep": true,
                                "isLive": false,
                                "track": {
                                    "id": "trk-studio",
                                    "albumId": "alb-1",
                                    "title": "晴天",
                                    "artist": "周杰伦",
                                    "format": "WAV",
                                    "sampleRate": 44100,
                                    "bitDepth": 16
                                }
                            },
                            {
                                "sizeBytes": 52428800,
                                "qualityScore": 850,
                                "recommendedKeep": false,
                                "isLive": true,
                                "track": {
                                    "id": "trk-live",
                                    "albumId": "alb-2",
                                    "title": "晴天 (Live)",
                                    "artist": "周杰伦",
                                    "format": "FLAC",
                                    "sampleRate": 96000,
                                    "bitDepth": 24
                                }
                            }
                        ]
                    }
                ],
                "albumGroups": [
                    {
                        "groupKey": "grp-alb-1",
                        "displayTitle": "Kind of Blue",
                        "artist": "Miles Davis",
                        "matchKind": "similar",
                        "recoverableBytes": 629145600,
                        "editions": [
                            {
                                "totalBytes": 1258291200,
                                "qualityScore": 1800,
                                "recommendedKeep": true,
                                "album": {
                                    "id": "alb-hr",
                                    "title": "Columbia Jazz Masterpiece",
                                    "artist": "Miles Davis",
                                    "container": "FLAC",
                                    "sampleRate": 96000,
                                    "bitDepth": 24,
                                    "trackCount": 5
                                }
                            },
                            {
                                "totalBytes": 629145600,
                                "qualityScore": 950,
                                "recommendedKeep": false,
                                "album": {
                                    "id": "alb-cd",
                                    "title": "Kind of Blue",
                                    "artist": "Miles Davis",
                                    "container": "WAV",
                                    "sampleRate": 44100,
                                    "bitDepth": 16,
                                    "trackCount": 5
                                }
                            }
                        ]
                    }
                ]
            }
        """.trimIndent()

        val report = DapJson.parseFullLibraryDedupReport(rustWireReportJson)
        assertEquals(120, report.scannedTracks)
        assertEquals(18, report.scannedAlbums)
        assertEquals(1, report.trackGroups.size)
        val tg = report.trackGroups[0]
        assertEquals("晴天", tg.normalizedTitle)
        assertEquals("周杰伦", tg.normalizedArtist)
        assertTrue(tg.members[0].specLabel.isNotBlank())
        assertTrue(tg.members[1].specLabel.contains("96"))

        assertEquals(1, report.albumGroups.size)
        val ag = report.albumGroups[0]
        assertEquals("Kind of Blue", ag.normalizedTitle)
        assertEquals("Miles Davis", ag.normalizedArtist)
        assertEquals(1258291200L, ag.editions[0].sizeBytes)
        assertEquals(629145600L, ag.editions[1].sizeBytes)
        assertTrue(ag.editions[0].specLabel.isNotBlank())

        val progress = DapJson.parseDedupScanProgress(
            """{"stage":"clustering","done":60,"total":120,"progress":0.5,"running":true,"message":"聚类比对中"}"""
        )
        assertEquals("clustering", progress.phase)
        assertEquals(60, progress.done)
        assertTrue(progress.running)
    }

    @Test
    fun v7_hardwareAudioCapabilities_builtinDefaultsNeverAdvertiseRawDop() {
        val defCaps = HardwareAudioCapabilities()
        assertFalse(defCaps.usbUac2Connected)
        assertFalse(defCaps.dop64Supported)
        assertFalse(defCaps.dop128Supported)
        assertFalse(defCaps.dop256Supported)
        assertFalse(defCaps.nativeDsdSupported)

        val parsedBuiltin = DapJson.parseHardwareAudioCapabilities("""{"activeOutputMode":"builtInDirectDac","directPcmSupported":true}""")
        assertEquals("builtinDirect", parsedBuiltin.activeRouteType)
        assertTrue(parsedBuiltin.directPcmSupported)
        assertFalse(parsedBuiltin.usbUac2Connected)
        assertFalse(parsedBuiltin.dop64Supported)
        assertFalse(parsedBuiltin.dop128Supported)
        assertFalse(parsedBuiltin.dop256Supported)
        assertFalse(parsedBuiltin.nativeDsdSupported)

        val parsedUac2 = DapJson.parseHardwareAudioCapabilities(
            """{"activeOutputMode":"usbUac2Exclusive","isUsbDacConnected":true,"deviceName":"XMOS UAC2","usbVendorId":8369,"usbProductId":12296,"dop64Supported":true,"dop128Supported":true,"nativeDsdSupported":true}"""
        )
        assertEquals("usbUac2", parsedUac2.activeRouteType)
        assertTrue(parsedUac2.usbUac2Connected)
        assertEquals("XMOS UAC2", parsedUac2.usbDacName)
        assertEquals(8369, parsedUac2.usbDacVid)
        assertTrue(parsedUac2.dop64Supported)
        assertTrue(parsedUac2.dop128Supported)
        assertTrue(parsedUac2.nativeDsdSupported)
    }

    @Test
    fun v7_graphiteAndPureBlack_wcagContrastCompliance() {
        fun srgbChannelToLinear(c: Float): Double {
            val v = c.toDouble().coerceIn(0.0, 1.0)
            return if (v <= 0.04045) v / 12.92 else ((v + 0.055) / 1.055).pow(2.4)
        }

        fun relativeLuminance(color: Color): Double {
            val r = srgbChannelToLinear(color.red)
            val g = srgbChannelToLinear(color.green)
            val b = srgbChannelToLinear(color.blue)
            return 0.2126 * r + 0.7152 * g + 0.0722 * b
        }

        fun contrastRatio(fg: Color, bg: Color): Double {
            val l1 = relativeLuminance(fg)
            val l2 = relativeLuminance(bg)
            return (max(l1, l2) + 0.05) / (min(l1, l2) + 0.05)
        }

        // Reference Graphite WCAG AA (>= 4.5:1) for textMuted and WCAG AAA (>= 7.0:1) for textSecondary
        assertTrue(contrastRatio(ReferenceGraphiteColors.textMuted, ReferenceGraphiteColors.elevated) >= 4.5)
        assertTrue(contrastRatio(ReferenceGraphiteColors.textMuted, ReferenceGraphiteColors.bg) >= 5.0)
        assertTrue(contrastRatio(ReferenceGraphiteColors.textSecondary, ReferenceGraphiteColors.bg) >= 7.0)
        assertTrue(contrastRatio(ReferenceGraphiteColors.textPrimary, ReferenceGraphiteColors.bg) >= 12.0)
        assertFalse(ReferenceGraphiteColors.isPureBlack)

        // Pure Black OLED (#000000) WCAG AA/AAA compliance
        assertEquals(Color(0xFF000000), PureBlackColors.bg)
        assertTrue(PureBlackColors.isPureBlack)
        assertTrue(contrastRatio(PureBlackColors.textMuted, PureBlackColors.elevated) >= 4.5)
        assertTrue(contrastRatio(PureBlackColors.textMuted, PureBlackColors.bg) >= 5.5)
        assertTrue(contrastRatio(PureBlackColors.textSecondary, PureBlackColors.bg) >= 7.5)
    }

    @Test
    fun v71_shellNavigation_cleanCopy_and_pipelineLabels() {
        assertEquals(
            listOf("精选", "下载", "曲库", "存储", "设置"),
            DapTab.entries.map { it.label },
        )
        assertEquals("设置", DapTab.SETTINGS.label)
        assertEquals("整理入库", TaskStage.Cleaning.label)

        assertEquals("无损 PCM 解码", localizeAudioPipelineLabel("Symphonia"))
        assertEquals("64 阶线性相位 FIR", localizeAudioPipelineLabel("64-tap linear-phase"))
        assertEquals("DoP v1.1 封装", localizeAudioPipelineLabel("DoP32LE"))
        assertEquals("原生 1-bit DSD", localizeAudioPipelineLabel("DsdNativeUac32"))
        assertEquals("Android 系统混音器", localizeAudioPipelineLabel("shared"))
    }

    @Test
    fun v71_directRouteLock_fiioDapMultiRate_and_stockPhoneHonesty() {
        val fiioDummyDeviceRates = intArrayOf(48_000)
        val fiioDummyDeviceEncs = intArrayOf(2) // ENCODING_PCM_16BIT

        // 1. FiiO M21 / DAP scenario: AudioDeviceInfo.TYPE_BUILTIN_SPEAKER with dummy [48000]
        //    devicePort profile while AudioManager.getDirectPlaybackSupport (halDirectSupported)
        //    confirms direct_pcm across 44.1..384 kHz -> MUST stay locked to direct hardware!
        val dapRates = intArrayOf(44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000)
        for (rate in dapRates) {
            val (direct, reason) = DirectAudioTrackEngine.evaluateTrackRouteHonestyDecision(
                rawRequestedSampleRateHz = rate,
                configuredSampleRateHz = rate,
                actualTrackSampleRateHz = rate,
                targetFormat = OutputPcmFormat.PCM_32BIT,
                routedDeviceType = AudioDeviceInfo.TYPE_BUILTIN_SPEAKER,
                routedDeviceSampleRates = fiioDummyDeviceRates,
                routedDeviceEncodings = fiioDummyDeviceEncs,
                performanceMode = AudioTrack.PERFORMANCE_MODE_NONE,
                bluetoothRouteActive = false,
                directAttemptFellBackToMixer = false,
                vendorFlagApplied = false,
                halDirectSupported = true,
                liveApi34BitPerfect = false,
                dapGlobalDirectHal = true,
                promotedFrom16Bit = (rate == 44_100),
                nativeMixerSampleRateHz = 48_000,
            )
            assertTrue("Expected direct hardware lock at ${rate}Hz, got reason=$reason", direct)
            assertEquals(
                if (rate == 44_100) "hal_direct_pcm_promoted_32bit" else "hal_direct_pcm",
                reason,
            )
        }

        // 2. Paired/idle Bluetooth device present (bluetoothRouteActive=true) while active
        //    routedDevice is built-in DAC -> authoritative routedDevice MUST win!
        val (directWithIdleBt, idleBtReason) = DirectAudioTrackEngine.evaluateTrackRouteHonestyDecision(
            rawRequestedSampleRateHz = 96_000,
            configuredSampleRateHz = 96_000,
            actualTrackSampleRateHz = 96_000,
            targetFormat = OutputPcmFormat.PCM_32BIT,
            routedDeviceType = AudioDeviceInfo.TYPE_BUILTIN_SPEAKER,
            routedDeviceSampleRates = fiioDummyDeviceRates,
            routedDeviceEncodings = fiioDummyDeviceEncs,
            performanceMode = AudioTrack.PERFORMANCE_MODE_NONE,
            bluetoothRouteActive = true,
            directAttemptFellBackToMixer = false,
            vendorFlagApplied = false,
            halDirectSupported = true,
            liveApi34BitPerfect = false,
            dapGlobalDirectHal = false,
            promotedFrom16Bit = false,
            nativeMixerSampleRateHz = 48_000,
        )
        assertTrue(directWithIdleBt)
        assertEquals("hal_direct_pcm", idleBtReason)

        // 3. Real Bluetooth A2DP playback MUST honestly report fallback (wireless cannot be direct)
        val (btDirect, btReason) = DirectAudioTrackEngine.evaluateTrackRouteHonestyDecision(
            rawRequestedSampleRateHz = 48_000,
            configuredSampleRateHz = 48_000,
            actualTrackSampleRateHz = 48_000,
            targetFormat = OutputPcmFormat.PCM_32BIT,
            routedDeviceType = AudioDeviceInfo.TYPE_BLUETOOTH_A2DP,
            routedDeviceSampleRates = intArrayOf(48_000),
            routedDeviceEncodings = fiioDummyDeviceEncs,
            performanceMode = AudioTrack.PERFORMANCE_MODE_NONE,
            bluetoothRouteActive = true,
            directAttemptFellBackToMixer = false,
            vendorFlagApplied = false,
            halDirectSupported = true,
            liveApi34BitPerfect = false,
            dapGlobalDirectHal = true,
            promotedFrom16Bit = false,
            nativeMixerSampleRateHz = 48_000,
        )
        assertFalse(btDirect)
        assertEquals("bluetooth_a2dp_fallback", btReason)

        // 4. Stock phone without Direct HAL / Bit-Perfect Mixer / DAP bypass at 96kHz -> honest mixer fallback
        val (stockPhoneDirect, stockPhoneReason) = DirectAudioTrackEngine.evaluateTrackRouteHonestyDecision(
            rawRequestedSampleRateHz = 96_000,
            configuredSampleRateHz = 96_000,
            actualTrackSampleRateHz = 96_000,
            targetFormat = OutputPcmFormat.PCM_32BIT,
            routedDeviceType = AudioDeviceInfo.TYPE_WIRED_HEADPHONES,
            routedDeviceSampleRates = intArrayOf(48_000),
            routedDeviceEncodings = fiioDummyDeviceEncs,
            performanceMode = AudioTrack.PERFORMANCE_MODE_NONE,
            bluetoothRouteActive = false,
            directAttemptFellBackToMixer = false,
            vendorFlagApplied = false,
            halDirectSupported = false,
            liveApi34BitPerfect = false,
            dapGlobalDirectHal = false,
            promotedFrom16Bit = false,
            nativeMixerSampleRateHz = 48_000,
        )
        assertFalse(stockPhoneDirect)
        assertEquals("device_rate_unsupported_src", stockPhoneReason)

        // 5. Android 14+ MIXER_BEHAVIOR_BIT_PERFECT takes top priority
        val (api34Direct, api34Reason) = DirectAudioTrackEngine.evaluateTrackRouteHonestyDecision(
            rawRequestedSampleRateHz = 192_000,
            configuredSampleRateHz = 192_000,
            actualTrackSampleRateHz = 192_000,
            targetFormat = OutputPcmFormat.PCM_32BIT,
            routedDeviceType = AudioDeviceInfo.TYPE_WIRED_HEADPHONES,
            routedDeviceSampleRates = intArrayOf(48_000),
            routedDeviceEncodings = fiioDummyDeviceEncs,
            performanceMode = AudioTrack.PERFORMANCE_MODE_NONE,
            bluetoothRouteActive = false,
            directAttemptFellBackToMixer = false,
            vendorFlagApplied = false,
            halDirectSupported = false,
            liveApi34BitPerfect = true,
            dapGlobalDirectHal = false,
            promotedFrom16Bit = false,
            nativeMixerSampleRateHz = 48_000,
        )
        assertTrue(api34Direct)
        assertEquals("android14_bitperfect_mixer", api34Reason)

        // 6. FastMixer low-latency track MUST always fail honesty gate
        val (fastDirect, fastReason) = DirectAudioTrackEngine.evaluateTrackRouteHonestyDecision(
            rawRequestedSampleRateHz = 48_000,
            configuredSampleRateHz = 48_000,
            actualTrackSampleRateHz = 48_000,
            targetFormat = OutputPcmFormat.PCM_32BIT,
            routedDeviceType = AudioDeviceInfo.TYPE_BUILTIN_SPEAKER,
            routedDeviceSampleRates = intArrayOf(48_000),
            routedDeviceEncodings = fiioDummyDeviceEncs,
            performanceMode = AudioTrack.PERFORMANCE_MODE_LOW_LATENCY,
            bluetoothRouteActive = false,
            directAttemptFellBackToMixer = false,
            vendorFlagApplied = false,
            halDirectSupported = true,
            liveApi34BitPerfect = true,
            dapGlobalDirectHal = true,
            promotedFrom16Bit = false,
            nativeMixerSampleRateHz = 48_000,
        )
        assertFalse(fastDirect)
        assertEquals("fastmixer_low_latency_fallback", fastReason)

        // 7. Verified DAP global SRC-bypass HAL (FiiODPA) backstop locks direct hardware
        val (dapGlobalDirect, dapGlobalReason) = DirectAudioTrackEngine.evaluateTrackRouteHonestyDecision(
            rawRequestedSampleRateHz = 176_400,
            configuredSampleRateHz = 176_400,
            actualTrackSampleRateHz = 176_400,
            targetFormat = OutputPcmFormat.PCM_32BIT,
            routedDeviceType = AudioDeviceInfo.TYPE_BUILTIN_SPEAKER,
            routedDeviceSampleRates = fiioDummyDeviceRates,
            routedDeviceEncodings = fiioDummyDeviceEncs,
            performanceMode = AudioTrack.PERFORMANCE_MODE_NONE,
            bluetoothRouteActive = false,
            directAttemptFellBackToMixer = false,
            vendorFlagApplied = false,
            halDirectSupported = false,
            liveApi34BitPerfect = false,
            dapGlobalDirectHal = true,
            promotedFrom16Bit = false,
            nativeMixerSampleRateHz = 48_000,
        )
        assertTrue(dapGlobalDirect)
        assertEquals("dap_global_direct_hal", dapGlobalReason)
    }

    @Test
    fun v80_uacHardwareVolume_omniSearch_bookletPdf_and_sleepTimerLabels() {
        // 1. UAC1/UAC2 hardware volume wire parsing
        val hwVol = DapJson.parseUsbHardwareVolumeState(
            JSONObject(
                """
                {
                    "supported": true,
                    "muteSupported": true,
                    "muted": false,
                    "unitId": 2,
                    "channels": [0],
                    "minRaw": -16384,
                    "maxRaw": 0,
                    "resRaw": 128,
                    "currentRaw": -6144,
                    "minDb": -64.0,
                    "maxDb": 0.0,
                    "stepDb": 0.5,
                    "currentDb": -24.0,
                    "safetyClampedOnAttach": true
                }
                """.trimIndent(),
            ),
        )
        assertTrue(hwVol.supported)
        assertTrue(hwVol.muteSupported)
        assertFalse(hwVol.muted)
        assertEquals(2, hwVol.unitId)
        assertEquals(-24.0f, hwVol.currentDb, 0.01f)
        assertTrue(hwVol.safetyClampedOnAttach)

        // 2. TrackMediaAssets with Booklet.pdf + lyric offset + album .lrc export flag
        val assets = DapJson.parseTrackMediaAssets(
            """
            {
                "trackId": "trk-1",
                "lyricSource": "onlineCache",
                "lyricOffsetMs": 1500,
                "canSaveLrcToAlbum": true,
                "syncedLyrics": [{"timeSecs": 1.25, "text": "So What"}],
                "bookletPdfs": [{"path": "/sdcard/Music/Album/Booklet.pdf", "fileName": "Booklet.pdf", "sizeBytes": 4096}]
            }
            """.trimIndent(),
        )
        assertEquals("onlineCache", assets.lyricSource)
        assertEquals(1500L, assets.lyricOffsetMs)
        assertTrue(assets.canSaveLrcToAlbum)
        assertEquals(1, assets.bookletPdfs.size)
        assertEquals("Booklet.pdf", assets.bookletPdfs[0].fileName)

        // 3. Cross-dimensional omni search wire parsing
        val omni = DapJson.parseOmniSearchResult(
            JSONObject(
                """
                {
                    "query": "Miles",
                    "artistsTotal": 1,
                    "albumsTotal": 2,
                    "tracksTotal": 5,
                    "artists": [{"name": "Miles Davis", "albumCount": 2, "trackCount": 5}],
                    "albums": [{"id": "alb-1", "title": "Kind of Blue", "artist": "Miles Davis", "trackCount": 5}],
                    "tracks": [{"id": "trk-1", "albumId": "alb-1", "title": "So What", "artist": "Miles Davis", "filePath": "/sdcard/Music/01.flac"}]
                }
                """.trimIndent(),
            ),
        )
        assertEquals("Miles", omni.query)
        assertEquals(1, omni.artistsTotal)
        assertEquals(2, omni.albumsTotal)
        assertEquals(5, omni.tracksTotal)
        assertEquals("Miles Davis", omni.artists.first().name)
        assertEquals("Kind of Blue", omni.albums.first().title)
        assertEquals("So What", omni.tracks.first().title)

        // 4. AppSettings hearing guard serialization round-trip
        val settings = AppSettings(
            usbHwVolumeGuardEnabled = true,
            usbHwVolumeSafeCeilingDb = -18.0f,
        )
        val roundTrip = DapJson.parseAppSettings(DapJson.toJson(settings))
        assertTrue(roundTrip.usbHwVolumeGuardEnabled)
        assertEquals(-18.0f, roundTrip.usbHwVolumeSafeCeilingDb, 0.01f)

        // 5. Upgraded sleep timer labels
        assertEquals("播完本曲", formatGracefulStopLabel("afterTrack", null))
        assertEquals("播完本专", formatGracefulStopLabel("afterAlbum", null))
        assertEquals("15 分钟", formatGracefulStopLabel("timer15", null))
        assertEquals("45 分钟", formatGracefulStopLabel("timer45", null))
        assertEquals("90 分钟", formatGracefulStopLabel("timer90", null))
    }

    @Test
    fun v9_widgetDarkPreview_pcHomeLibrary_abxAndRipLogContracts() {
        val projectRoot = java.io.File(System.getProperty("user.dir") ?: ".")
        val resRoot = java.io.File(projectRoot, "src/main/res").takeIf { it.isDirectory }
            ?: java.io.File(projectRoot, "app/src/main/res")

        // 1. AppWidget 4x1 dark preview & clean Chinese caption
        val widgetInfoXml = java.io.File(resRoot, "xml/hires_player_widget_info.xml").readText()
        assertTrue(widgetInfoXml.contains("android:previewImage=\"@drawable/preview_widget_hires_4x1\""))
        assertTrue(widgetInfoXml.contains("android:previewLayout=\"@layout/widget_hires_player_4x1\""))
        assertTrue(widgetInfoXml.contains("android:minHeight=\"40dp\""))
        assertTrue(widgetInfoXml.contains("android:targetCellWidth=\"4\""))
        assertTrue(widgetInfoXml.contains("android:targetCellHeight=\"1\""))
        assertTrue(java.io.File(resRoot, "drawable/preview_widget_hires_4x1.xml").isFile)

        val stringsXml = java.io.File(resRoot, "values/strings.xml").readText()
        assertTrue(stringsXml.contains("<string name=\"widget_description\">桌面播放控制</string>"))
        assertFalse(stringsXml.contains("极简无损"))

        // 2. ABX blind state wire parsing
        val abx = DapJson.parseAbCompareState(
            JSONObject(
                """
                {
                    "active": true,
                    "currentSlot": "B",
                    "displayChannel": "X",
                    "blindMode": false,
                    "blindRevealed": true,
                    "blindSwapped": false,
                    "abxMode": true,
                    "abxActiveSource": "X",
                    "abxTrials": 8,
                    "abxHits": 7,
                    "abxRevealedX": "B",
                    "abxLastGuessCorrect": true
                }
                """.trimIndent(),
            ),
        )
        assertTrue(abx.abxMode)
        assertEquals("X", abx.abxActiveSource)
        assertEquals(8, abx.abxTrials)
        assertEquals(7, abx.abxHits)
        assertEquals("B", abx.abxRevealedX)
        assertEquals(true, abx.abxLastGuessCorrect)

        // 3. RipLogEntry & PcLibrarySnapshot wire parsing
        val ripLog = DapJson.parseRipLogEntry(
            JSONObject(
                """{"fileName":"EAC.log","path":"/sdcard/Music/EAC.log","sizeBytes":2048,"ripper":"EAC","encoding":"UTF-16LE","content":"Exact Audio Copy V1.6"}"""
            ),
        )
        assertEquals("EAC", ripLog.ripper)
        assertEquals("UTF-16LE", ripLog.encoding)
        assertTrue(ripLog.content.contains("Exact Audio Copy"))

        val pcSnap = DapJson.parsePcLibrarySnapshot(
            JSONObject(
                """
                {
                    "connected": true,
                    "host": "192.168.1.50",
                    "httpPort": 28930,
                    "deviceName": "Studio PC",
                    "hasSavedPairing": true,
                    "trackCount": 12,
                    "albums": [{
                        "id": "pc-1",
                        "title": "Kind of Blue",
                        "artist": "Miles Davis",
                        "formatSpec": "FLAC · 24-bit / 96 kHz",
                        "relativePath": "Miles Davis/Kind of Blue",
                        "folderName": "Kind of Blue",
                        "hasCover": true,
                        "coverUrl": "http://192.168.1.50:28930/api/cover?albumId=pc-1&pin=1234",
                        "trackCount": 5
                    }]
                }
                """.trimIndent(),
            ),
        )
        assertTrue(pcSnap.connected)
        assertEquals("Studio PC", pcSnap.deviceName)
        assertEquals(1, pcSnap.albums.size)
        assertEquals("Kind of Blue", pcSnap.albums[0].title)
        assertTrue(pcSnap.albums[0].hasCover)
    }

    @Test
    fun v10_handoff_albumDr_dffRemux_playlists_and_curationContracts() {
        // 1. PcLibrarySnapshot with playlists array
        val pcSnap = DapJson.parsePcLibrarySnapshot(
            JSONObject(
                """
                {
                    "connected": true,
                    "host": "192.168.1.133",
                    "httpPort": 28930,
                    "deviceName": "HiResDesk Studio",
                    "hasSavedPairing": true,
                    "trackCount": 4,
                    "albums": [],
                    "playlists": [{
                        "id": "pl-dsd",
                        "name": "Late Night DSD",
                        "trackCount": 2,
                        "tracks": [{
                            "id": "t1",
                            "title": "So What",
                            "artist": "Miles Davis",
                            "format": "DSF",
                            "sampleRate": 2822400,
                            "bitDepth": 1,
                            "streamUrl": "http://192.168.1.133:28930/api/stream?trackId=t1&pin=2026"
                        }]
                    }]
                }
                """.trimIndent(),
            ),
        )
        assertTrue(pcSnap.connected)
        assertEquals(1, pcSnap.playlists.size)
        assertEquals("Late Night DSD", pcSnap.playlists[0].name)
        assertEquals("DSF", pcSnap.playlists[0].tracks[0].format)

        // 2. AlbumDrReport wire parsing
        val drReport = DapJson.parseAlbumDrReport(
            JSONObject(
                """
                {
                    "albumId": "alb-dr-1",
                    "albumTitle": "Kind of Blue",
                    "artist": "Miles Davis",
                    "folderPath": "/sdcard/Music/Kind of Blue",
                    "formatSummary": "24-bit / 96 kHz FLAC",
                    "officialAlbumDr": 13,
                    "meanDr": 13.2,
                    "minDr": 12,
                    "maxDr": 14,
                    "scannedTracks": 2,
                    "totalTracks": 2,
                    "cancelled": false,
                    "reportText": "Official Album DR: DR13",
                    "tracks": [{
                        "trackId": "t1",
                        "discNo": 1,
                        "trackNo": 1,
                        "title": "So What",
                        "durationSecs": 562.0,
                        "format": "FLAC",
                        "sampleRate": 96000,
                        "containerBitDepth": 24,
                        "effectiveBitDepth": 24,
                        "drValue": 13,
                        "peakDbfs": -0.45,
                        "rmsDbfs": -16.20,
                        "clippedSamples": 0
                    }]
                }
                """.trimIndent(),
            ),
        )
        assertEquals(13, drReport.officialAlbumDr)
        assertEquals(1, drReport.tracks.size)
        assertEquals(13, drReport.tracks[0].drValue)
        assertEquals(24, drReport.tracks[0].effectiveBitDepth)
        assertTrue(drReport.reportText.contains("DR13"))

        // 3. DffRemuxPreview & DffRemuxResult wire parsing
        val dffPreview = DapJson.parseDffRemuxPreview(
            JSONObject(
                """
                {
                    "inputPath": "/sdcard/Music/DSD",
                    "outputDir": "/sdcard/Music/DSD [DSF]",
                    "albumTitle": "DSD Master",
                    "artist": "Studio",
                    "hasCover": true,
                    "coverPath": "/sdcard/Music/DSD/cover.jpg",
                    "totalSourceBytes": 12345678,
                    "tracks": [{
                        "trackNo": 1,
                        "sourcePath": "/sdcard/Music/DSD/01.dff",
                        "fileName": "01.dff",
                        "title": "Prelude",
                        "dsdSampleRate": 2822400,
                        "dsdTier": "DSD64",
                        "channels": 2,
                        "durationSecs": 180.0,
                        "sizeBytes": 12345678
                    }]
                }
                """.trimIndent(),
            ),
        )
        assertTrue(dffPreview.hasCover)
        assertEquals("DSD64", dffPreview.tracks[0].dsdTier)

        val dffRes = DapJson.parseDffRemuxResult(
            JSONObject(
                """
                {
                    "inputPath": "/sdcard/Music/DSD",
                    "outputDir": "/sdcard/Music/DSD [DSF]",
                    "tracksConverted": 1,
                    "tracksTotal": 1,
                    "totalBytesWritten": 12349999,
                    "coverEmbedded": true,
                    "allVerifiedBitExact": true,
                    "cancelled": false,
                    "tracks": [{
                        "title": "Prelude",
                        "bitstreamHashHex": "0123456789abcdef0123456789abcdef",
                        "verifiedBitExact": true,
                        "coverEmbedded": true
                    }]
                }
                """.trimIndent(),
            ),
        )
        assertTrue(dffRes.allVerifiedBitExact)
        assertTrue(dffRes.coverEmbedded)
        assertEquals(1, dffRes.tracksConverted)
        assertEquals(32, dffRes.tracks[0].bitstreamHashHex.length)
    }

    @Test
    fun v11_remote_classical_norm_journal_contracts() {
        // 1. v6 HiRes Remote NowPlaying snapshot parsing (including volumeLockedBitPerfect = true)
        val remote = DapJson.parsePcRemoteNowPlaying(
            JSONObject(
                """
                {
                    "ok": true,
                    "isPlaying": true,
                    "positionSecs": 42.5,
                    "durationSecs": 318.0,
                    "loopMode": "single",
                    "queueIndex": 1,
                    "deviceName": "HiResDesk Studio PC",
                    "outputDevice": "WASAPI Exclusive DAC",
                    "bitPerfect": true,
                    "signalSummary": "DSF · 1-bit / 2.8 MHz · 硬件直通",
                    "coverUrl": "http://192.168.1.133:28930/api/cover?albumId=a1&pin=1234",
                    "volumeScalar": 1.0,
                    "volumeLockedBitPerfect": true,
                    "currentTrack": {
                        "id": "t2",
                        "albumId": "a1",
                        "title": "Adagietto",
                        "artist": "Wiener Philharmoniker",
                        "album": "Mahler Symphony No. 5",
                        "format": "DSF",
                        "sampleRate": 2822400,
                        "bitDepth": 1,
                        "durationSecs": 318.0
                    },
                    "queue": [{ "id": "t1", "title": "Trauermarsch" }, { "id": "t2", "title": "Adagietto" }]
                }
                """.trimIndent(),
            ),
        )
        assertTrue(remote.isPlaying)
        assertTrue(remote.bitPerfect)
        assertTrue(remote.volumeLockedBitPerfect)
        assertEquals(1.0, remote.volumeScalar ?: 0.0, 1e-6)
        assertEquals("WASAPI Exclusive DAC", remote.outputDevice)
        assertEquals("Adagietto", remote.currentTrack?.title)
        assertEquals(2, remote.queue.size)

        // 2. Classical multi-dimensional album fields (composer / label / catalogNo / releaseYear)
        val classicalAlbum = DapJson.parseLocalAlbum(
            JSONObject(
                """
                {
                    "id": "alb-dg-1",
                    "title": "Symphony No. 9",
                    "artist": "Herbert von Karajan",
                    "formatBadge": "FLAC 24/96",
                    "sampleRate": 96000,
                    "bitDepth": 24,
                    "releaseYear": 1963,
                    "composer": "Ludwig van Beethoven",
                    "label": "Deutsche Grammophon",
                    "catalogNo": "4790555"
                }
                """.trimIndent(),
            ),
        )
        assertEquals("Ludwig van Beethoven", classicalAlbum.composer)
        assertEquals("Deutsche Grammophon", classicalAlbum.label)
        assertEquals("4790555", classicalAlbum.catalogNo)
        assertEquals(1963, classicalAlbum.releaseYear)

        // 3. Tag <-> Filename normalization preview parsing
        val normPreview = DapJson.parseTagFilenameNormPreview(
            JSONObject(
                """
                {
                    "albumId": "alb-dg-1",
                    "direction": "tags_to_filename",
                    "template": "{track:02} {title}",
                    "totalTracks": 2,
                    "changedCount": 1,
                    "skippedCount": 1,
                    "conflictCount": 0,
                    "items": [
                        {
                            "trackId": "t1",
                            "discNo": 1,
                            "trackNo": 1,
                            "beforeLabel": "track01.flac",
                            "afterLabel": "01 Allegro.flac",
                            "willChange": true
                        },
                        {
                            "trackId": "t2",
                            "discNo": 1,
                            "trackNo": 2,
                            "beforeLabel": "02.dff",
                            "afterLabel": "02.dff",
                            "willChange": false,
                            "skippedReason": "DSDIFF (.dff) 容器不支持写回，建议先无损转为 DSF"
                        }
                    ]
                }
                """.trimIndent(),
            ),
        )
        assertEquals(1, normPreview.changedCount)
        assertEquals(1, normPreview.skippedCount)
        assertTrue(normPreview.items[0].willChange)
        assertTrue(!normPreview.items[1].skippedReason.isNullOrBlank())
    }

    @Test
    fun v12_integrity_smart_collections_remote_v2_and_stereo_telemetry_contracts() {
        // 1. Track & Album Integrity Verifier parsers
        val trackInt = DapJson.parseTrackIntegrityReport(
            JSONObject(
                """
                {
                    "trackId": "trk-flac-1",
                    "trackNo": 1,
                    "title": "01 Opening",
                    "filePath": "/sdcard/Music/01.flac",
                    "container": "FLAC",
                    "status": "md5_match",
                    "verdict": "FLAC 流 MD5 校验通过",
                    "sampleRate": 96000,
                    "bitDepth": 24,
                    "channels": 2,
                    "declaredFrames": 480000,
                    "decodedFrames": 480000,
                    "corruptPackets": 0,
                    "embeddedMd5": "d41d8cd98f00b204e9800998ecf8427e",
                    "computedMd5": "d41d8cd98f00b204e9800998ecf8427e",
                    "computedCrc32": "ABCDEF01",
                    "computedCrc32NoNulls": "12345678",
                    "expectedRipCrc": "ABCDEF01",
                    "ripCrcStatus": "match",
                    "ripCrcLabel": "EAC/XLD 抓轨 CRC 吻合"
                }
                """.trimIndent(),
            ),
        )
        assertEquals("md5_match", trackInt.status)
        assertEquals("ABCDEF01", trackInt.computedCrc32)
        assertEquals("match", trackInt.ripCrcStatus)

        val albInt = DapJson.parseAlbumIntegrityReport(
            JSONObject(
                """
                {
                    "albumId": "alb-1",
                    "albumTitle": "Test Master",
                    "totalTracks": 1,
                    "verifiedCount": 1,
                    "cleanDecodeCount": 0,
                    "ripCrcMatchedCount": 1,
                    "failedCount": 0,
                    "cancelled": false,
                    "tracks": [
                        { "trackId": "trk-flac-1", "status": "md5_match", "container": "FLAC" }
                    ]
                }
                """.trimIndent(),
            ),
        )
        assertEquals(1, albInt.verifiedCount)
        assertEquals(0, albInt.failedCount)
        assertEquals(1, albInt.tracks.size)

        // 2. Persistent LocalAlbum.officialDr + Smart Collection rule roundtrip
        val drAlbum = DapJson.parseLocalAlbum(
            JSONObject("""{"id":"a-dr","title":"Audiophile Jazz","officialDr":14}"""),
        )
        assertEquals(14, drAlbum.officialDr)

        val smart = DapJson.parseSmartCollectionSummary(
            JSONObject(
                """
                {
                    "id": "preset:high_dr",
                    "name": "高动态典藏 (DR12+)",
                    "subtitle": "已测官方 DR >= 12",
                    "builtIn": true,
                    "matchingAlbums": 12,
                    "matchingTracks": 108,
                    "rules": {
                        "presetKey": "high_dr",
                        "minDr": 12,
                        "minSampleRate": 96000,
                        "includeDsd": true,
                        "sortBy": "dr_desc"
                    }
                }
                """.trimIndent(),
            ),
        )
        assertTrue(smart.builtIn)
        assertEquals(12, smart.rules.minDr)
        assertEquals(12, smart.matchingAlbums)
        assertEquals(12, smart.rules.toJson().getInt("minDr"))

        // 3. HiRes Remote v2 Lyrics & Booklet Manifest parsers
        val lyrics = DapJson.parsePcRemoteLyrics(
            JSONObject(
                """
                {
                    "trackId": "pc-trk-1",
                    "hasLyrics": true,
                    "lyricSource": "embedded",
                    "lyricOffsetMs": -500,
                    "syncedLyrics": [
                        { "timeSecs": 12.5, "text": "Hello World\n你好世界" }
                    ]
                }
                """.trimIndent(),
            ),
        )
        assertTrue(lyrics.hasLyrics)
        assertEquals(-500L, lyrics.lyricOffsetMs)
        assertEquals(1, lyrics.syncedLyrics.size)
        assertTrue(lyrics.syncedLyrics[0].text.contains("你好世界"))

        val booklet = DapJson.parsePcRemoteBookletManifest(
            JSONObject(
                """
                {
                    "albumId": "pc-alb-1",
                    "booklets": [
                        { "index": 0, "fileName": "Booklet.pdf", "kind": "pdf", "mimeType": "application/pdf", "sizeBytes": 1048576 }
                    ],
                    "ripLogs": [
                        { "fileName": "EAC.log", "ripper": "Exact Audio Copy", "content": "TOC of the extracted CD" }
                    ]
                }
                """.trimIndent(),
            ),
        )
        assertEquals(1, booklet.booklets.size)
        assertEquals("Booklet.pdf", booklet.booklets[0].fileName)
        assertEquals(1, booklet.ripLogs.size)

        // 4. Lock-free stereo telemetry bit-packing roundtrip (bit63=active, bits16..31=crest*100, bits0..15=(phase+1)*1000)
        val packedActive = (1L shl 63) or (1450L shl 16) or 1850L // active=true, crest=14.50dB, phase=+0.85
        val (active, phase, crest) = DapJson.unpackLiveStereoTelemetry(packedActive)
        assertTrue(active)
        assertEquals(0.85f, phase, 0.002f)
        assertEquals(14.5f, crest, 0.02f)

        val (inactive, negPhase, zeroCrest) = DapJson.unpackLiveStereoTelemetry(0L)
        assertFalse(inactive)
        assertEquals(-1.0f, negPhase, 0.002f)
        assertEquals(0.0f, zeroCrest, 0.02f)
    }

    @Test
    fun v13_booklet_files_alias_edition_diff_bookmarks_clock_coalesce_and_pc_upload_contracts() {
        // 1. Desktop :28930 GET /api/booklet using `"files"` + `"toolHint"` + `/api/lyrics` using `"timeMs"`
        val desktopBooklet = DapJson.parsePcRemoteBookletManifest(
            JSONObject(
                """
                {
                    "ok": true,
                    "albumId": "pc-alb-13",
                    "files": [
                        { "index": 0, "fileName": "DesktopScan.pdf", "kind": "pdf", "mimeType": "application/pdf", "sizeBytes": 4096 }
                    ],
                    "ripLogs": [
                        { "fileName": "Rip.log", "toolHint": "XLD 2025", "content": "All tracks accurately ripped" }
                    ]
                }
                """.trimIndent(),
            ),
        )
        assertEquals(1, desktopBooklet.booklets.size)
        assertEquals("DesktopScan.pdf", desktopBooklet.booklets[0].fileName)
        assertEquals("XLD 2025", desktopBooklet.ripLogs[0].ripper)

        val desktopLyrics = DapJson.parsePcRemoteLyrics(
            JSONObject(
                """
                {
                    "trackId": "pc-t-13",
                    "hasLyrics": true,
                    "syncedLyrics": [
                        { "timeMs": 15250, "text": "Line from timeMs" }
                    ]
                }
                """.trimIndent(),
            ),
        )
        assertEquals(1, desktopLyrics.syncedLyrics.size)
        assertEquals(15.25, desktopLyrics.syncedLyrics[0].timeSecs, 0.001)

        // 2. Edition Diff report parsing (fake zero-padded 24-bit + 48-bin coaxial overlay + clipping)
        val ed = DapJson.parseEditionDiffReport(
            JSONObject(
                """
                {
                    "sharedMaxFreqHz": 48000,
                    "alignedBinsA": [-20.0, -30.0, -120.0],
                    "alignedBinsB": [-18.0, -25.0, -55.0],
                    "drDelta": 5,
                    "rmsDeltaDb": -3.2,
                    "clipDelta": -142,
                    "summaryVerdict": "版本 A 动态范围更高",
                    "slotA": { "label": "首版 CD", "containerBitDepth": 16, "effectiveBitDepth": 16, "isZeroPaddedFakeBitDepth": false, "drValue": 14, "clippedSamples": 0 },
                    "slotB": { "label": "重制版", "containerBitDepth": 24, "effectiveBitDepth": 16, "isZeroPaddedFakeBitDepth": true, "drValue": 9, "clippedSamples": 142 }
                }
                """.trimIndent(),
            ),
        )
        assertEquals(48000, ed.sharedMaxFreqHz)
        assertEquals(3, ed.alignedBinsA.size)
        assertFalse(ed.slotA.isZeroPaddedFakeBitDepth)
        assertTrue(ed.slotB.isZeroPaddedFakeBitDepth)
        assertEquals(142L, ed.slotB.clippedSamples)
        assertEquals(5, ed.drDelta)

        // 3. TrackBookmark + QueueWindowState clock switch count + PcAlbumUploadProgress
        val bm = DapJson.parseTrackBookmark(
            JSONObject("""{"id":"bm-1","trackId":"trk-1","positionSecs":84.35,"label":"华彩段","createdAt":100,"updatedAt":100}"""),
        )
        assertEquals(84.35, bm.positionSecs, 0.001)
        assertEquals("华彩段", bm.label)

        val qWin = DapJson.parseQueueWindowState(
            JSONObject("""{"total":12,"windowOffset":0,"items":[],"upcomingClockSwitches":6,"upcomingDomainSwitches":3}"""),
        )
        assertEquals(6, qWin.upcomingClockSwitches)
        assertEquals(3, qWin.upcomingDomainSwitches)

        val up = DapJson.parsePcAlbumUploadProgress(
            JSONObject("""{"albumId":"alb-1","albumTitle":"Kind of Blue","currentFile":"01.flac","uploadedFiles":2,"totalFiles":5,"skippedFiles":1,"uploadedBytes":1048576,"totalBytes":5242880,"running":true,"cancelled":false}"""),
        )
        assertTrue(up.running)
        assertEquals(2, up.uploadedFiles)
        assertEquals(1, up.skippedFiles)
    }

    @Test
    fun v14_lifecycle_meter_gate_staggered_bootstrap_and_rapid_skip_cancellation_contracts() {
        // 1. Verify rapid waveform skipping cancels stale requests and only applies the final track
        val invokedWaveforms = java.util.concurrent.CopyOnWriteArrayList<String>()
        val vm = AppViewModel(
            context = null,
            nativeInvoker = { cmd, argsJson ->
                if (cmd == "forensic_waveform") {
                    val fp = JSONObject(argsJson).optString("filePath", "")
                    invokedWaveforms.add(fp)
                    val idx = fp.substringAfterLast('_').substringBefore('.').toIntOrNull() ?: 0
                    val peakVal = if (idx == 19) 0.88 else 0.11
                    JSONObject()
                        .put("ok", true)
                        .put("data", JSONObject().put("peaks", org.json.JSONArray(List(8) { peakVal })))
                        .toString()
                } else {
                    JSONObject().put("ok", true).put("data", JSONObject()).toString()
                }
            },
            trimMemoryBridge = {},
            mainDispatcher = kotlinx.coroutines.Dispatchers.Default,
        )
        try {
            for (i in 0..19) {
                vm.loadWaveform("/sdcard/Music/track_$i.flac")
            }
            Thread.sleep(220)
            val peaks = vm.waveformPeaks.value
            assertTrue("Final settled track waveform must populate", peaks.isNotEmpty())
            assertEquals(0.88f, peaks.first(), 0.01f)
            assertTrue(
                "Rapid 20x skips must cancel intermediate decoders (ran ${invokedWaveforms.size} instead of 20)",
                invokedWaveforms.size < 10,
            )

            // 2. Verify closing Purity dialog cancels/suppresses stale forensic callbacks
            vm.inspectPurity("/sdcard/Music/slow_track.flac", trackTitle = "Slow Track")
            assertTrue(vm.purityState.value.open)
            vm.closePurityDialog()
            assertFalse(vm.purityState.value.open)
            assertFalse(vm.purityState.value.loading)
        } finally {
            vm.dispose()
        }
    }

    @Test
    fun v15_unicode_case_fold_prefix_safety_widget_dedup_bounded_events_and_pc_probe_cooldown() {
        // 1. Unicode case-folding safe prefix stripping (İ / ß / K / astral surrogate pairs / mixed-case schemes)
        assertEquals("Album", "İzmir - Album".stripPrefixIgnoreCaseSafe("i\u0307zmir - "))
        assertEquals("Album", "i\u0307zmir - Album".stripPrefixIgnoreCaseSafe("İzmir - "))
        assertEquals("Live", "Straßburg - Live".stripPrefixIgnoreCaseSafe("STRASSBURG - "))
        assertEquals("Live", "STRASSBURG - Live".stripPrefixIgnoreCaseSafe("Straßburg - "))
        assertEquals("Mahler", "Karajan - Mahler".stripPrefixIgnoreCaseSafe("karajan - "))
        assertEquals("Sym", "\uD801\uDC00 - Sym".stripPrefixIgnoreCaseSafe("\uD801\uDC28 - "))
        assertEquals("/storage/emulated/0/cover.jpg", "FILE:///storage/emulated/0/cover.jpg".removePrefixIgnoreCaseSafe("file://"))
        assertEquals("/mnt/sd/a.iso", "Sacd-Iso:///mnt/sd/a.iso".stripPrefixIgnoreCaseSafe("sacd-iso://"))
        assertEquals(null, "ß".stripPrefixIgnoreCaseSafe("s"))
        assertEquals(null, "I\u0307zmir".stripPrefixIgnoreCaseSafe("I"))

        // 2. HiResPlayerAppWidget fingerprint dedup skips unchanged Binder pushes
        HiResPlayerAppWidget.resetDedupCacheForTest()
        val ids = intArrayOf(101, 102)
        val metaA = PlaybackNotificationMeta(
            title = "Adagietto",
            artist = "Wiener Philharmoniker",
            album = "Mahler No. 5",
            formatBadge = "DSD64 · 源码直通",
            isPlaying = true,
            positionMs = 1000L,
        )
        assertTrue(HiResPlayerAppWidget.shouldPushAndRecordFingerprint(ids, metaA))
        assertFalse(
            "Position-only change must NOT re-push widget RemoteViews",
            HiResPlayerAppWidget.shouldPushAndRecordFingerprint(ids, metaA.copy(positionMs = 9500L)),
        )
        assertTrue(
            "Play/pause transition MUST push widget RemoteViews",
            HiResPlayerAppWidget.shouldPushAndRecordFingerprint(ids, metaA.copy(isPlaying = false)),
        )

        // 3. BoundedNativeEventQueue stays O(1) bounded under 5,000-event flood while preserving terminal events
        val q = BoundedNativeEventQueue(maxOrderedEvents = 64)
        for (i in 0 until 5_000) {
            q.offer("playback:progress", """{"positionSecs":$i}""")
            q.offer("playback:peaks", """{"l":-6.0,"r":-6.0}""")
            q.offer("library:scan-progress", """{"running":true,"stage":"indexing","filesDone":$i}""")
        }
        assertEquals("5,000x3 transient flood must coalesce into exactly 3 slots", 3, q.pendingCount())
        for (i in 0 until 200) {
            q.offer("playback:state", """{"isPlaying":true,"rev":$i}""")
        }
        q.offer("library:scan-progress", """{"running":false,"stage":"completed","albumsIndexed":1947}""")
        assertTrue("Ordered + coalesced count must stay strictly bounded", q.pendingCount() <= 64 + 3)
        val drained = ArrayList<Pair<String, String>>()
        q.drainInto(drained)
        assertTrue(
            "Terminal scan completed event must survive ordered flood",
            drained.any { it.first == "library:scan-progress" && it.second.contains("\"completed\"") },
        )

        // 4. AppViewModel autoReconnectOrDiscoverPcLibrary 15s cooldown vs manual discover bypass
        val pcCalls = java.util.concurrent.CopyOnWriteArrayList<String>()
        val vm = AppViewModel(
            context = null,
            nativeInvoker = { cmd, _ ->
                if (cmd == "pc_library_auto_reconnect" || cmd == "pc_library_discover") {
                    pcCalls.add(cmd)
                }
                JSONObject().put("ok", true).put("data", JSONObject().put("connected", false)).toString()
            },
            trimMemoryBridge = {},
            mainDispatcher = kotlinx.coroutines.Dispatchers.Default,
        )
        try {
            vm.autoReconnectOrDiscoverPcLibrary(nowElapsedMs = 100_000L)
            Thread.sleep(150)
            val afterFirst = pcCalls.size
            assertTrue("First auto-probe should invoke reconnect/discover", afterFirst >= 1)

            // Repeated tab switches within 15s cooldown MUST be short-circuited
            vm.autoReconnectOrDiscoverPcLibrary(nowElapsedMs = 102_000L)
            vm.autoReconnectOrDiscoverPcLibrary(nowElapsedMs = 110_000L)
            Thread.sleep(120)
            assertEquals("Auto-probe inside 15s cooldown must fire 0 extra probes", afterFirst, pcCalls.size)

            // Manual discover button bypasses cooldown immediately
            vm.discoverPcLibraries()
            Thread.sleep(150)
            assertTrue("Manual discoverPcLibraries must bypass cooldown", pcCalls.size > afterFirst)
        } finally {
            vm.dispose()
        }
    }
}
