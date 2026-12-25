package net.planetdesk.planetdesk

import android.view.Surface

/**
 * Hands the video Surface to the Rust controller, which decodes H.264 with
 * NDK MediaCodec straight into it.
 * This is the whole Kotlin side of video: no frames ever pass through here.
 */
object VideoBridge {
    init {
        System.loadLibrary("planetdesk_client")
    }

    @JvmStatic
    external fun nativeSetSurface(surface: Surface?)

    /** Tells the session which network is in use, and whether it just changed. */
    @JvmStatic
    external fun nativeSetNetwork(cellular: Boolean, changed: Boolean)
}
