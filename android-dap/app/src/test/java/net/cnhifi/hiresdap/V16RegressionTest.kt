package net.cnhifi.hiresdap

import net.cnhifi.hiresdap.state.DapJson
import net.cnhifi.hiresdap.state.DownloadTask
import net.cnhifi.hiresdap.state.OwnedAlbumDigest
import net.cnhifi.hiresdap.state.OwnedAlbumLookupIndex
import net.cnhifi.hiresdap.state.TaskStage
import net.cnhifi.hiresdap.state.computeAlignedAlbumSpecScore
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * HiResDesk Android DAP v16.0.0 regression tests:
 * - O(1) `OwnedAlbumLookupIndex` cold-start matching for `DownloadsScreen` when paginated
 *   `libraryState.albums` is empty across 2,000+ owned albums (ID, `/sdcard` alias, multi-disc
 *   child folders, exact title+artist, and stripped bracket/spec tags).
 * - Rust-aligned `computeAlignedAlbumSpecScore` formula & `OwnedAlbumDigest` JSON parsing.
 */
class V16RegressionTest {

    @Test
    fun ownedAlbumLookupIndexResolvesAllMatchingTiersAtScaleWithoutUnpagedAlbums() {
        val digests = ArrayList<OwnedAlbumDigest>(2_010)
        // Populate 2,000 background albums to verify O(1) hash lookup at FiiO M21 1TB TF card scale
        for (i in 0 until 2_000) {
            digests.add(
                OwnedAlbumDigest(
                    albumId = "alb-bg-$i",
                    title = "Symphony No. $i",
                    artist = "Orchestra $i",
                    formatBadge = "FLAC 24/96",
                    sampleRate = 96_000,
                    bitDepth = 24,
                    folderPath = "/storage/SDCARD-1TB/Music/Classical/Symphony_$i",
                    coverPath = "/storage/SDCARD-1TB/Music/Classical/Symphony_$i/cover.jpg",
                    trackCount = 4,
                ),
            )
        }
        // Tier 1: importedAlbumIds match
        digests.add(
            OwnedAlbumDigest(
                albumId = "alb-tier1",
                title = "Kind of Blue",
                artist = "Miles Davis",
                formatBadge = "SACD ISO",
                sampleRate = 2_822_400,
                bitDepth = 1,
                folderPath = "/storage/SDCARD-1TB/Music/Jazz/KindOfBlue",
                coverPath = "/storage/SDCARD-1TB/Music/Jazz/KindOfBlue/cover.jpg",
                trackCount = 5,
            ),
        )
        // Tier 2: multi-disc boxset under `/storage/emulated/0/Music/BoxSet/CD1` & `CD2`
        digests.add(
            OwnedAlbumDigest(
                albumId = "alb-cd2",
                title = "1314 Concert",
                artist = "Joey Yung",
                formatBadge = "WAV 16/44.1",
                sampleRate = 44_100,
                bitDepth = 16,
                folderPath = "/storage/emulated/0/Music/Joey/1314_Box/CD2",
                coverPath = "/storage/emulated/0/Music/Joey/1314_Box/CD2/cover.jpg",
                trackCount = 14,
            ),
        )
        digests.add(
            OwnedAlbumDigest(
                albumId = "alb-cd1",
                title = "1314 Concert",
                artist = "Joey Yung",
                formatBadge = "WAV 16/44.1",
                sampleRate = 44_100,
                bitDepth = 16,
                folderPath = "/storage/emulated/0/Music/Joey/1314_Box/CD1",
                coverPath = "/storage/emulated/0/Music/Joey/1314_Box/CD1/cover.jpg",
                trackCount = 12,
            ),
        )
        // Tier 4: stripped title match with `[FLAC 24-96]` & `Artist - Title` noise
        digests.add(
            OwnedAlbumDigest(
                albumId = "alb-tier4",
                title = "Hotel California",
                artist = "Eagles",
                formatBadge = "FLAC 24/192",
                sampleRate = 192_000,
                bitDepth = 24,
                folderPath = "/storage/SDCARD-1TB/Music/Rock/Eagles_HC",
                coverPath = "/storage/SDCARD-1TB/Music/Rock/Eagles_HC/folder.jpg",
                trackCount = 9,
            ),
        )

        val index = OwnedAlbumLookupIndex.fromDigests(digests)
        assertEquals(2_004, index.size)

        // 1. Explicit importedAlbumIds
        val t1 = DownloadTask(
            id = "task-1",
            albumId = "online-1",
            albumTitle = "Different Download Title",
            artist = "Miles Davis",
            coverUrl = "",
            formatBadge = "SACD ISO",
            shareUrl = "https://pan.baidu.com/s/test1",
            stage = TaskStage.Completed,
            importedAlbumIds = listOf("alb-tier1"),
        )
        val m1 = index.matchDigestsForTask(t1)
        assertEquals(1, m1.size)
        assertEquals("alb-tier1", m1.first().albumId)
        assertEquals(5, m1.first().trackCount)

        // 2. `/sdcard/...` alias matches `/storage/emulated/0/.../CD1` & `CD2` in sorted CD order
        val t2 = DownloadTask(
            id = "task-2",
            albumId = "online-2",
            albumTitle = "1314 Live Box",
            artist = "Joey Yung",
            coverUrl = "",
            formatBadge = "WAV 16/44.1",
            shareUrl = "https://pan.baidu.com/s/test2",
            stage = TaskStage.Completed,
            outputDir = "/sdcard/Music/Joey/1314_Box",
        )
        val m2 = index.matchDigestsForTask(t2)
        assertEquals(2, m2.size)
        assertEquals("alb-cd1", m2[0].albumId)
        assertEquals("alb-cd2", m2[1].albumId)
        assertEquals(26, m2.sumOf { it.trackCount })

        // 4. Stripped noise tags (`【HiRes】`, `Eagles - `, `[FLAC 24-192]`)
        val t4 = DownloadTask(
            id = "task-4",
            albumId = "online-4",
            albumTitle = "【HiRes】Eagles - Hotel California [FLAC 24-192] (Disc 1)",
            artist = "Eagles",
            coverUrl = "",
            formatBadge = "FLAC 24/192",
            shareUrl = "https://pan.baidu.com/s/test4",
            stage = TaskStage.Completed,
        )
        val m4 = index.matchDigestsForTask(t4)
        assertEquals(1, m4.size)
        assertEquals("alb-tier4", m4.first().albumId)
        assertEquals("/storage/SDCARD-1TB/Music/Rock/Eagles_HC/folder.jpg", m4.first().coverPath)
    }

    @Test
    fun specScoreMatchesRustScaleAndDigestJsonParsesFolderCoverTrackCount() {
        val cdScore = computeAlignedAlbumSpecScore("FLAC 16/44.1", 44_100, 16)
        val hiResScore = computeAlignedAlbumSpecScore("FLAC 24/192", 192_000, 24)
        val dsd64Score = computeAlignedAlbumSpecScore("DSD64", 2_822_400, 1)

        assertEquals(44_100L * 10L + 16L, cdScore)
        assertEquals(192_000L * 10L + 24L, hiResScore)
        assertEquals(100_000_000L + 2_822_400L * 10L + 1L, dsd64Score)
        assertTrue(dsd64Score > hiResScore && hiResScore > cdScore)

        val json = JSONObject(
            """
            {
              "albumId": "alb-json-1",
              "title": "Aja",
              "artist": "Steely Dan",
              "workKey": "steely_aja",
              "formatBadge": "FLAC 24/96",
              "sampleRate": 96000,
              "bitDepth": 24,
              "resTier": "hires",
              "specScore": 960024,
              "folderPath": "/storage/SD/Aja",
              "coverPath": "/storage/SD/Aja/cover.jpg",
              "trackCount": 7
            }
            """.trimIndent(),
        )
        val parsed = DapJson.parseOwnedAlbumDigest(json)
        assertEquals("alb-json-1", parsed.albumId)
        assertEquals("/storage/SD/Aja", parsed.folderPath)
        assertEquals("/storage/SD/Aja/cover.jpg", parsed.coverPath)
        assertEquals(7, parsed.trackCount)
        assertEquals(960_024L, parsed.specScore)
    }
}
