package net.cnhifi.hiresdap

import android.app.Application
import android.content.ComponentCallbacks2
import net.cnhifi.hiresdap.core.NativeBridge
import net.cnhifi.hiresdap.ui.components.ThumbDiskCache

/**
 * Application entrypoint for HiResDesk Android DAP.
 *
 * Cold-boot initialization order:
 * 1. Lightweight `ThumbDiskCache` cache directory readiness on internal storage
 * 2. Dedicated high-priority `hires-native-init` background thread running `NativeBridge.initIfNeeded`
 *    (TEE `AndroidKeystoreCrypto` master key + pure-Rust `libhires_core.so` JNI/SQLite init) off
 *    the Android Main UI thread so Frame 1 renders with zero SQLite/Keystore/FUSE stall
 *
 * Single authoritative process-level memory-pressure dispatcher:
 * All `onTrimMemory` / `onLowMemory` callbacks are dispatched ONCE here to both
 * `ThumbDiskCache.trimMemory` and `NativeBridge.onTrimMemorySafe` (which shrinks the
 * locked-page ring buffer from 64 MiB -> 16 MiB under 4GB RAM pressure). Activities
 * and Services (e.g. `HiResPlaybackService`) must NOT duplicate these process-wide
 * trim calls; they should only perform component-local cleanup if needed.
 */
class HiResDapApp : Application() {

    override fun onCreate() {
        super.onCreate()
        val appCtx = applicationContext
        ThumbDiskCache.init(appCtx)
        Thread({ NativeBridge.initIfNeeded(appCtx) }, "hires-native-init").apply {
            priority = Thread.MAX_PRIORITY
            start()
        }
    }

    // Single authoritative process-level dispatch for onTrimMemory -> ThumbDiskCache + NativeBridge.
    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        ThumbDiskCache.trimMemory(level)
        NativeBridge.onTrimMemorySafe(level)
    }

    // Single authoritative process-level dispatch for onLowMemory -> ThumbDiskCache + NativeBridge.
    override fun onLowMemory() {
        super.onLowMemory()
        ThumbDiskCache.trimMemory(ComponentCallbacks2.TRIM_MEMORY_RUNNING_CRITICAL)
        NativeBridge.onTrimMemorySafe(ComponentCallbacks2.TRIM_MEMORY_RUNNING_CRITICAL)
    }
}
