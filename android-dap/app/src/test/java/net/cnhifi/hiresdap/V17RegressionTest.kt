package net.cnhifi.hiresdap

import net.cnhifi.hiresdap.audio.BoundedLruMap
import net.cnhifi.hiresdap.audio.BoundedLruSet
import net.cnhifi.hiresdap.state.AlbumCard
import net.cnhifi.hiresdap.state.AlbumDetail
import net.cnhifi.hiresdap.state.AudioSignalPath
import net.cnhifi.hiresdap.state.LocalTrack
import net.cnhifi.hiresdap.state.OwnedAlbumDigest
import net.cnhifi.hiresdap.state.PlaybackMeta
import net.cnhifi.hiresdap.ui.catalog.buildLocalOwnedLookupIndex
import net.cnhifi.hiresdap.ui.catalog.computeOwnedDigestCatalogScore
import net.cnhifi.hiresdap.ui.catalog.resolveLiveLocalOwnership
import net.cnhifi.hiresdap.ui.catalog.resolveLocalMatchBadge
import net.cnhifi.hiresdap.ui.components.ThumbDiskCache
import net.cnhifi.hiresdap.ui.nowplaying.toMiniPlayerDockSlice
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * HiResDesk Android DAP v17.0.0 regression tests:
 * - Pillar 3A: `@Immutable MiniPlayerDockSlice` ignores non-visual `PlaybackMeta` updates.
 * - Pillar 3B + Bug 5.3: Unified O(1) `LocalOwnedLookupIndex` & `computeOwnedDigestCatalogScore`
 *   consistency across `CatalogScreen` and `OnlineAlbumDetailSheet` at 2,000-album scale.
 * - Pillar 4A/4B: `ThumbDiskCache.computeUiHiddenTargetBytes` 1/4 trim & `BoundedLruMap` /
 *   `BoundedLruSet` O(1) LRU eviction with zero `.clear()` cache cliffs.
 */
class V17RegressionTest {

    @Test
    fun miniPlayerDockSliceIgnoresNonVisualPlaybackMetaMutations() {
        val track = LocalTrack(
            id = "trk-1",
            albumId = "alb-1",
            title = "Take Five",
            artist = "The Dave Brubeck Quartet",
            filePath = "/storage/SD/Jazz/TimeOut/03 Take Five.flac",
            format = "FLAC",
            sampleRate = 96_000,
            bitDepth = 24,
            durationSecs = 324.0,
            coverPath = "/storage/SD/Jazz/TimeOut/cover.jpg",
        )
        val base = PlaybackMeta(
            isPlaying = true,
            currentTrack = track,
            sampleRate = 96_000,
            bitDepth = 24,
            codecInfo = "FLAC",
            directHardwareActive = true,
            exclusiveActive = true,
            ramPreloadActive = true,
            ramPreloadBytes = 16L * 1024L * 1024L,
            gracefulStopMode = "off",
            gracefulStopTargetAt = null,
            channelGuardEnabled = true,
            channelGuardActive = false,
            signalPath = AudioSignalPath(
                sourceCodec = "FLAC",
                sourceSampleRate = 96_000,
                sourceBitDepth = 24,
                exclusiveActive = true,
                quality = "bitPerfect",
            ),
        )
        val baseSlice = base.toMiniPlayerDockSlice()
        assertTrue(baseSlice.hasTrack)
        assertTrue(baseSlice.isPlaying)
        assertTrue(baseSlice.bypassActive)
        assertTrue(baseSlice.useMonospaceSecondary)
        assertEquals("Take Five", baseSlice.primaryTitle)

        // Mutating non-visual telemetry / preload / timer / channel-guard fields MUST produce an equal slice
        val mutatedNonVisual = base.copy(
            positionSecs = 142.5,
            ramPreloadBytes = 64L * 1024L * 1024L,
            gracefulStopMode = "endOfTrack",
            gracefulStopTargetAt = 1_750_000_000L,
            channelGuardActive = true,
            channelGuardNote = "L/R verified",
            loopMode = "single",
        )
        assertEquals(baseSlice, mutatedNonVisual.toMiniPlayerDockSlice())

        // Mutating visual playback state MUST produce a distinct slice
        val pausedSlice = base.copy(isPlaying = false).toMiniPlayerDockSlice()
        assertNotEquals(baseSlice, pausedSlice)
        assertFalse(pausedSlice.isPlaying)

        val bufferingSlice = base.copy(buffering = true, bufferingText = "缓冲中 42%").toMiniPlayerDockSlice()
        assertNotEquals(baseSlice, bufferingSlice)
        assertTrue(bufferingSlice.isBuffering)
        assertEquals("缓冲中 42%", bufferingSlice.secondaryText)
    }

    @Test
    fun catalogAndDetailSheetUnifiedOwnedLookupMatches2000AlbumsWithoutFalseUpgrade() {
        val digests = ArrayList<OwnedAlbumDigest>(2_005)
        for (i in 0 until 2_000) {
            digests.add(
                OwnedAlbumDigest(
                    albumId = "alb-$i",
                    title = "Symphony No. $i [24bit/96kHz]",
                    artist = "Philharmonic $i",
                    workKey = "philharmonic$i::symphonyno$i",
                    formatBadge = "FLAC 24/96",
                    sampleRate = 96_000,
                    bitDepth = 24,
                    resTier = "hires",
                    specScore = 960_024L,
                ),
            )
        }
        // Bug 5.3 regression target: local Hi-Res album whose digest carries `formatBadge = "FLAC"`,
        // `resTier = "hires"`, `sampleRate = 0`, `bitDepth = 0` (must score >= 600, NOT 400!)
        digests.add(
            OwnedAlbumDigest(
                albumId = "alb-hires-tier",
                title = "《黃金時代》[頭版無損]",
                artist = "陳奕迅",
                workKey = "陈奕迅::黄金时代",
                formatBadge = "FLAC",
                sampleRate = 0,
                bitDepth = 0,
                resTier = "hires",
                specScore = 960_024L,
            ),
        )

        val index = buildLocalOwnedLookupIndex(digests)
        assertTrue(computeOwnedDigestCatalogScore(digests.last()) >= 600)

        val onlineCard = AlbumCard(
            id = "online-eason",
            title = "陈奕迅 - 《黄金时代》 (24bit/48kHz Hi-Res)",
            artist = "陈奕迅",
            coverUrl = "https://example.invalid/cover.jpg",
            formatBadge = "24bit/48kHz FLAC",
            isHires = true,
        )
        val cardBadge = resolveLocalMatchBadge(
            album = onlineCard,
            localLookup = index,
            liveLookupAuthoritative = true,
        )
        assertTrue("CatalogScreen must recognize Trad/Simp CJK owned album", cardBadge.owned)
        assertFalse(
            "CatalogScreen must NOT falsely mark local Hi-Res album as upgradeable vs 24/48",
            cardBadge.upgradeable,
        )

        val detail = AlbumDetail(
            id = "online-eason",
            title = "陈奕迅 - 《黄金时代》 (24bit/48kHz Hi-Res)",
            artist = "陈奕迅",
            coverUrl = "https://example.invalid/cover.jpg",
            formatSpec = "24bit/48kHz FLAC",
        )
        val detailOwnership = resolveLiveLocalOwnership(
            detail = detail,
            snapshotLocalMatch = null,
            localLookupIndex = index,
            hadOwnedDigests = true,
        )
        assertTrue("OnlineAlbumDetailSheet must recognize owned album in O(1)", detailOwnership.owned)
        assertEquals("alb-hires-tier", detailOwnership.localAlbumId)
        assertFalse(
            "OnlineAlbumDetailSheet must agree with CatalogScreen (no false 可洗版)",
            detailOwnership.upgradeable,
        )

        // Genuine upgrade (e.g., DSD64 = 800 > 600 + 40) MUST still be marked upgradeable on both screens
        val dsdDetail = detail.copy(formatSpec = "SACD DSD64 ISO")
        val dsdOwnership = resolveLiveLocalOwnership(
            detail = dsdDetail,
            snapshotLocalMatch = null,
            localLookupIndex = index,
            hadOwnedDigests = true,
        )
        assertTrue(dsdOwnership.owned)
        assertTrue(dsdOwnership.upgradeable)
    }

    @Test
    fun thumbDiskCacheUiHiddenQuarterTrimAndBoundedLruNoClearCliffs() {
        // Pillar 4A: 18 MiB -> 1/4 = 4.5 MiB (4,718,592 B); small heap floors at 2 MiB
        assertEquals(4 * 1024 * 1024 + 512 * 1024, ThumbDiskCache.computeUiHiddenTargetBytes(18 * 1024 * 1024))
        assertEquals(2 * 1024 * 1024, ThumbDiskCache.computeUiHiddenTargetBytes(6 * 1024 * 1024))

        // Pillar 4B: BoundedLruMap evicts strictly 1 oldest entry at capacity (NO `.clear()` cliff!)
        val map = BoundedLruMap<String, String>(512)
        for (i in 0 until 512) {
            map["k$i"] = "Album $i"
        }
        // Touch k0 so k1 becomes the least-recently-used entry
        assertEquals("Album 0", map["k0"])
        map["k512"] = "Album 512"
        assertEquals(512, map.size)
        assertEquals("Album 0", map["k0"])
        assertNull("LRU entry k1 must be evicted instead of wiping all 512 entries", map["k1"])
        assertEquals("Album 512", map["k512"])

        // Gradual trimToSize(256) retains the 256 hottest entries
        map.trimToSize(256)
        assertEquals(256, map.size)
        assertEquals("Album 512", map["k512"])

        // BoundedLruSet mirrors O(1) LRU eviction without `.clear()` cliff
        val set = BoundedLruSet<String>(512)
        for (i in 0 until 512) {
            set.add("missing-$i")
        }
        assertTrue("missing-0" in set)
        set.add("missing-512")
        assertEquals(512, set.size)
        assertTrue("missing-0" in set)
        assertFalse("missing-1" in set)
        set.trimToSize(256)
        assertEquals(256, set.size)
        assertTrue("missing-512" in set)
    }
}
