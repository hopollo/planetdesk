package net.planetdesk.planetdesk

import android.content.Intent
import android.content.ClipData
import android.content.ClipboardManager
import android.graphics.Color
import android.graphics.drawable.ColorDrawable
import android.hardware.input.InputManager
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.AudioTrack
import android.media.MediaRecorder
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.Bundle
import android.provider.OpenableColumns
import android.view.Gravity
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import io.flutter.embedding.android.FlutterActivityLaunchConfigs
import io.flutter.view.TextureRegistry
import java.io.File
import com.google.android.gms.auth.api.signin.GoogleSignIn
import com.google.android.gms.auth.api.signin.GoogleSignInOptions
import com.google.android.gms.common.api.ApiException
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel
import androidx.core.content.FileProvider

/**
 * Streams host system audio into an AudioTrack and hosts native Google
 * Sign-In, which hands an ID token back to Dart for Firebase sign-in.
 *
 * The Rust client hands out already-mixed PCM, so the only job here is to feed
 * AudioTrack in streaming mode and keep latency low (small buffer, no jitter
 * buffering beyond what the app layer adds).
 */
class MainActivity : FlutterActivity() {
    private var track: AudioTrack? = null
    private var sampleRate = 0
    private var channels = 0
    private var underruns = 0

    private var authChannel: MethodChannel? = null
    private var pendingAuthResult: MethodChannel.Result? = null

    private var filesChannel: MethodChannel? = null
    private var pendingPickResult: MethodChannel.Result? = null
    private var clipboardChannel: MethodChannel? = null

    private var gamepadChannel: MethodChannel? = null

    // Phone microphone streamed to the PC (VB-CABLE on the host).
    private var micChannel: MethodChannel? = null
    private var micRecord: AudioRecord? = null
    private var micThread: Thread? = null
    @Volatile private var micRunning = false
    private var pendingMicPermission: MethodChannel.Result? = null
    private var gamepadActive = false
    private val gamepadStates = LinkedHashMap<Int, GamepadState>()
    private val gamepadIndexes = LinkedHashMap<Int, Int>()
    private val gamepadEmitted = HashMap<Int, List<Int>>()
    private var nextGamepadIndex = 0
    private var inputManager: InputManager? = null

    private var videoTexture: TextureRegistry.SurfaceTextureEntry? = null
    private var videoSurface: Surface? = null

    // Latency path: the decoder renders straight into a native SurfaceView
    // layer that sits under the transparent Flutter surface, so Flutter never
    // composites the video frame itself (saves a vsync).
    private var videoView: SurfaceView? = null
    private var pendingVideoAttach: MethodChannel.Result? = null
    private var surfaceViewEnabled = true

    private companion object {
        const val GOOGLE_SIGN_IN = 9001
        const val PICK_FILE = 9002
        const val MIC_PERMISSION = 9003
        const val MIC_RATE = 48000
        // 20 ms at 48 kHz mono: one Opus packet per read.
        const val MIC_FRAME = 960

        // XInput button bits, the protocol's InputGamepad.buttons layout.
        const val GP_UP = 0x1
        const val GP_DOWN = 0x2
        const val GP_LEFT = 0x4
        const val GP_RIGHT = 0x8
        const val GP_START = 0x10
        const val GP_BACK = 0x20
        const val GP_LTHUMB = 0x40
        const val GP_RTHUMB = 0x80
        const val GP_LB = 0x100
        const val GP_RB = 0x200
        const val GP_GUIDE = 0x400
        const val GP_A = 0x1000
        const val GP_B = 0x2000
        const val GP_X = 0x4000
        const val GP_Y = 0x8000
    }

    /** One controller snapshot. Hat stays separate so key and axis D-pads
     *  cannot clobber each other. */
    private data class GamepadState(
        var buttons: Int = 0,
        var hat: Int = 0,
        var lt: Int = 0,
        var rt: Int = 0,
        var lx: Int = 0,
        var ly: Int = 0,
        var rx: Int = 0,
        var ry: Int = 0,
    )

    override fun getBackgroundMode(): FlutterActivityLaunchConfigs.BackgroundMode =
        FlutterActivityLaunchConfigs.BackgroundMode.transparent

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // Everything Flutter paints outside the video window is opaque, so a
        // black window shows through only in the session's video hole.
        window?.setBackgroundDrawable(ColorDrawable(Color.BLACK))
        // The screen stays on while the app is visible. Android drops this by
        // itself in the background, so it needs no release.
        window?.addFlags(android.view.WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        runCatching {
            (getSystemService(CONNECTIVITY_SERVICE) as ConnectivityManager)
                .registerDefaultNetworkCallback(networkCallback)
        }
    }

    /**
     * Reports the network Android currently prefers. When it moves (Wi-Fi to
     * 5G), the session redials at once instead of waiting for silence.
     */
    private val networkCallback = object : ConnectivityManager.NetworkCallback() {
        private var last: Pair<Network, Boolean>? = null

        // Also called right after a new default network appears.
        override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
            val now = network to caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR)
            val before = last
            if (now == before) return
            last = now
            // On its own thread: a missing native library must not end the app.
            runCatching { VideoBridge.nativeSetNetwork(now.second, before != null) }
        }
    }

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "planetdesk/audio")
            .setMethodCallHandler { call, result ->
                when (call.method) {
                    "start" -> {
                        val rate = call.argument<Int>("sampleRate") ?: 48000
                        val ch = call.argument<Int>("channels") ?: 2
                        result.success(start(rate, ch))
                    }
                    "write" -> {
                        // PCM arrives as little-endian bytes: the standard codec
                        // has no Int16List, so Dart sends a byte view.
                        val bytes = call.argument<ByteArray>("pcm")
                        result.success(if (bytes == null) -1 else write(bytes))
                    }
                    "stop" -> {
                        stop()
                        result.success(true)
                    }
                    "stats" -> result.success(
                        mapOf(
                            "playing" to (track?.playState == AudioTrack.PLAYSTATE_PLAYING),
                            "underruns" to underruns,
                            "sampleRate" to sampleRate,
                            "channels" to channels,
                        )
                    )
                    else -> result.notImplemented()
                }
            }

        // Video: the Surface goes to Rust, which renders MediaCodec output into
        // it directly. Default is the native SurfaceView layer (lower latency);
        // the Flutter texture path stays as a fallback when that is unavailable.
        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "planetdesk/video")
            .setMethodCallHandler { call, result ->
                when (call.method) {
                    "attach" -> {
                        holdLowLatencyWifi(true)
                        matchDisplayTo(streamFps)
                        if (surfaceViewEnabled && attachSurfaceView(result)) return@setMethodCallHandler
                        surfaceViewEnabled = false
                        val entry = videoTexture ?: flutterEngine.renderer.createSurfaceTexture().also {
                            videoTexture = it
                            videoSurface = Surface(it.surfaceTexture())
                        }
                        VideoBridge.nativeSetSurface(videoSurface)
                        result.success(
                            mapOf("surfaceView" to false, "textureId" to entry.id())
                        )
                    }
                    "detach" -> {
                        holdLowLatencyWifi(false)
                        matchDisplayTo(0)
                        VideoBridge.nativeSetSurface(null)
                        result.success(true)
                    }
                    "setFrameRate" -> {
                        streamFps = call.argument<Int>("fps") ?: 60
                        matchDisplayTo(streamFps)
                        result.success(true)
                    }
                    "screenRate" -> {
                        @Suppress("DEPRECATION")
                        val screen = windowManager.defaultDisplay
                        result.success(screen.refreshRate.toDouble())
                    }
                    "canDecode" -> result.success(
                        canDecode(
                            call.argument<Int>("width") ?: 0,
                            call.argument<Int>("height") ?: 0,
                            call.argument<Int>("fps") ?: 60,
                        )
                    )
                    // Physical-pixel rect of the picture inside the Flutter view.
                    "setVideoRect" -> {
                        val left = call.argument<Number>("left")?.toFloat() ?: 0f
                        val top = call.argument<Number>("top")?.toFloat() ?: 0f
                        val width = call.argument<Number>("width")?.toFloat() ?: 0f
                        val height = call.argument<Number>("height")?.toFloat() ?: 0f
                        result.success(setVideoRect(left, top, width, height))
                    }
                    "hideVideo" -> {
                        hideVideo()
                        result.success(true)
                    }
                    else -> result.notImplemented()
                }
            }

        // Flutter maps "both landscapes" to USER_LANDSCAPE, which obeys the
        // phone's rotation lock and sticks to one side. The session forces the
        // sensor so flipping the phone always works.
        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "planetdesk/orientation")
            .setMethodCallHandler { call, result ->
                when (call.method) {
                    "sensorLandscape" -> {
                        requestedOrientation =
                            android.content.pm.ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
                        result.success(true)
                    }
                    else -> result.notImplemented()
                }
            }

        // The host shows the controller's name, so it needs the phone's model
        // and not some made-up string.
        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "planetdesk/device")
            .setMethodCallHandler { call, result ->
                when (call.method) {
                    "info" -> result.success(
                        mapOf(
                            "model" to android.os.Build.MODEL,
                            "manufacturer" to android.os.Build.MANUFACTURER,
                        )
                    )
                    "openUrl" -> {
                        // Only the PlanetDesk download page, so the channel
                        // cannot be used to open arbitrary links.
                        val url = call.argument<String>("url") ?: ""
                        if (!url.startsWith("https://www.hopollo.fr/")) {
                            result.error("bad_url", "url not allowed", null)
                        } else {
                            try {
                                startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url)))
                                result.success(null)
                            } catch (e: Exception) {
                                result.error("no_browser", e.message, null)
                            }
                        }
                    }
                    else -> result.notImplemented()
                }
            }

        authChannel = MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "planetdesk/auth")
        authChannel?.setMethodCallHandler { call, result ->
            when (call.method) {
                "signInWithGoogle" -> {
                    val clientId = call.argument<String>("webClientId")
                    if (clientId.isNullOrEmpty()) {
                        result.error("no_client_id", "webClientId is required", null)
                    } else {
                        pendingAuthResult = result
                        startGoogleSignIn(clientId)
                    }
                }
                // Signing out of Google too, otherwise the next sign-in silently
                // reuses the previous account and never shows the chooser.
                "signOut" -> {
                    val options = GoogleSignInOptions.Builder(GoogleSignInOptions.DEFAULT_SIGN_IN)
                        .requestEmail()
                        .build()
                    GoogleSignIn.getClient(this, options).signOut()
                        .addOnCompleteListener { result.success(true) }
                }
                else -> result.notImplemented()
            }
        }

        // File transfer needs two things Flutter cannot reach without a plugin:
        // the app's own external folder, and the system document picker.
        filesChannel = MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "planetdesk/files")
        filesChannel?.setMethodCallHandler { call, result ->
            when (call.method) {
                "downloadDir" -> result.success(ensureDownloadDir())
                // App-private storage, where the saved account lives.
                "filesDir" -> result.success(filesDir.absolutePath)
                "pickFile" -> {
                    pendingPickResult = result
                    val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                        addCategory(Intent.CATEGORY_OPENABLE)
                        type = "*/*"
                    }
                    startActivityForResult(intent, PICK_FILE)
                }
                else -> result.notImplemented()
            }
        }

        // Clipboard images: Flutter's Clipboard API is text-only, so PNG
        // bytes travel through a content URI on both directions.
        clipboardChannel = MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "planetdesk/clipboard")
        clipboardChannel?.setMethodCallHandler { call, result ->
            when (call.method) {
                "getImage" -> result.success(readClipboardImage())
                "setImage" -> {
                    val bytes = call.arguments as? ByteArray
                    result.success(bytes != null && writeClipboardImage(bytes))
                }
                else -> result.notImplemented()
            }
        }

        // Physical controllers are captured by the activity while a session is
        // live, so their keys never leak into Flutter as keyboard input. The
        // activity maps everything to the XInput layout and Dart forwards it
        // to the native session.
        gamepadChannel = MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "planetdesk/gamepad")
        gamepadChannel?.setMethodCallHandler { call, result ->
            when (call.method) {
                "setActive" -> {
                    setGamepadActive(call.argument<Boolean>("active") == true)
                    result.success(true)
                }
                else -> result.notImplemented()
            }
        }

        // Microphone: "start" asks for RECORD_AUDIO if needed, then streams
        // 20 ms PCM frames back to Dart as "pcm" calls until "stop".
        micChannel = MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "planetdesk/mic")
        micChannel?.setMethodCallHandler { call, result ->
            when (call.method) {
                "start" -> {
                    if (checkSelfPermission(android.Manifest.permission.RECORD_AUDIO) ==
                        PackageManager.PERMISSION_GRANTED
                    ) {
                        result.success(if (startMic()) "ok" else "failed")
                    } else {
                        pendingMicPermission?.success("denied")
                        pendingMicPermission = result
                        requestPermissions(
                            arrayOf(android.Manifest.permission.RECORD_AUDIO),
                            MIC_PERMISSION,
                        )
                    }
                }
                "stop" -> {
                    stopMic()
                    result.success(true)
                }
                else -> result.notImplemented()
            }
        }
    }

    // ---- microphone ---------------------------------------------------------

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray,
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode != MIC_PERMISSION) return
        val pending = pendingMicPermission ?: return
        pendingMicPermission = null
        val granted = grantResults.isNotEmpty() &&
            grantResults[0] == PackageManager.PERMISSION_GRANTED
        pending.success(if (!granted) "denied" else if (startMic()) "ok" else "failed")
    }

    @android.annotation.SuppressLint("MissingPermission")
    private fun startMic(): Boolean {
        if (micRunning) return true
        val minBuf = AudioRecord.getMinBufferSize(
            MIC_RATE,
            AudioFormat.CHANNEL_IN_MONO,
            AudioFormat.ENCODING_PCM_16BIT,
        )
        if (minBuf <= 0) return false
        val record = try {
            // VOICE_COMMUNICATION turns on the phone's echo canceller and noise
            // suppression, which matters since the PC audio plays nearby.
            AudioRecord(
                MediaRecorder.AudioSource.VOICE_COMMUNICATION,
                MIC_RATE,
                AudioFormat.CHANNEL_IN_MONO,
                AudioFormat.ENCODING_PCM_16BIT,
                maxOf(minBuf, MIC_FRAME * 2 * 4),
            )
        } catch (e: Exception) {
            return false
        }
        if (record.state != AudioRecord.STATE_INITIALIZED) {
            record.release()
            return false
        }
        try {
            record.startRecording()
        } catch (e: IllegalStateException) {
            record.release()
            return false
        }
        micRecord = record
        micRunning = true
        micThread = Thread({
            val samples = ShortArray(MIC_FRAME)
            while (micRunning) {
                val n = record.read(samples, 0, MIC_FRAME)
                if (n <= 0) {
                    if (n < 0) break
                    continue
                }
                val bytes = ByteArray(n * 2)
                java.nio.ByteBuffer.wrap(bytes)
                    .order(java.nio.ByteOrder.LITTLE_ENDIAN)
                    .asShortBuffer()
                    .put(samples, 0, n)
                runOnUiThread {
                    if (micRunning) micChannel?.invokeMethod("pcm", bytes)
                }
            }
        }, "pd-mic").also { it.start() }
        return true
    }

    private fun stopMic() {
        micRunning = false
        micRecord?.let {
            try {
                it.stop()
            } catch (_: IllegalStateException) {
            }
        }
        micThread?.join(200)
        micThread = null
        micRecord?.release()
        micRecord = null
    }

    // ---- clipboard images ---------------------------------------------------

    private fun readClipboardImage(): ByteArray? {
        return try {
            val manager = getSystemService(CLIPBOARD_SERVICE) as ClipboardManager
            val uri = manager.primaryClip?.getItemAt(0)?.uri ?: return null
            val mime = contentResolver.getType(uri) ?: return null
            if (!mime.startsWith("image/")) return null
            contentResolver.openInputStream(uri)?.use { it.readBytes() }
        } catch (e: Exception) {
            null
        }
    }

    private fun writeClipboardImage(bytes: ByteArray): Boolean {
        return try {
            val dir = File(cacheDir, "clipboard").apply { mkdirs() }
            val file = File(dir, "clipboard.png").apply { writeBytes(bytes) }
            val uri = FileProvider.getUriForFile(this, "$packageName.fileprovider", file)
            val manager = getSystemService(CLIPBOARD_SERVICE) as ClipboardManager
            manager.setPrimaryClip(ClipData.newUri(contentResolver, "image", uri))
            true
        } catch (e: Exception) {
            false
        }
    }

    // ---- native video surface ----------------------------------------------

    private var wifiLock: WifiManager.WifiLock? = null

    /**
     * Turns Wi-Fi power saving off during a session. Android applies it only
     * while the app is on screen, so no pause handling is needed.
     */
    private fun holdLowLatencyWifi(hold: Boolean) {
        runCatching {
            val lock = wifiLock ?: (applicationContext.getSystemService(WIFI_SERVICE) as WifiManager)
                .createWifiLock(WifiManager.WIFI_MODE_FULL_LOW_LATENCY, "planetdesk:session")
                .also {
                    it.setReferenceCounted(false)
                    wifiLock = it
                }
            if (hold) lock.acquire() else if (lock.isHeld) lock.release()
        }
    }

    /** True when a hardware H.264 decoder declares this size at this rate. */
    private fun canDecode(width: Int, height: Int, fps: Int): Boolean = runCatching {
        android.media.MediaCodecList(android.media.MediaCodecList.REGULAR_CODECS).codecInfos.any {
            !it.isEncoder && it.isHardwareAccelerated &&
                it.supportedTypes.any { type -> type.equals("video/avc", true) } &&
                it.getCapabilitiesForType("video/avc").videoCapabilities
                    ?.areSizeAndRateSupported(width, height, fps.toDouble()) == true
        }
    }.getOrDefault(false)

    private var streamFps = 60

    /**
     * Asks for the fastest display mode that shows a stream of [fps] evenly: a
     * picture then waits less for the next refresh. A mode that is not a
     * multiple of the stream rate (60 fps on 90 Hz) would judder, so it is only
     * used when the stream is faster than every matching mode. 0 gives the
     * choice back to the system. The user's own refresh rate setting still wins.
     */
    @Suppress("DEPRECATION")
    private fun matchDisplayTo(fps: Int) {
        runCatching {
            val screen = windowManager.defaultDisplay
            val current = screen.mode
            val modes = screen.supportedModes.filter {
                it.physicalWidth == current.physicalWidth &&
                    it.physicalHeight == current.physicalHeight
            }
            val mode = if (fps <= 0) null else {
                modes.filter {
                    val hz = Math.round(it.refreshRate)
                    hz >= fps && hz % fps == 0
                }.maxByOrNull { it.refreshRate }
                    ?: modes.maxByOrNull { it.refreshRate }
            }
            val attributes = window.attributes
            attributes.preferredDisplayModeId = mode?.modeId ?: 0
            window.attributes = attributes
            android.util.Log.i("planetdesk", "display mode for $fps fps: ${mode?.refreshRate} Hz")
        }
    }

    /**
     * Creates the SurfaceView behind Flutter (index 0 of the content frame).
     * It starts 1x1 so the platform creates its Surface immediately; the real
     * rect arrives with setVideoRect once the session page knows it.
     */
    private fun ensureVideoView(): SurfaceView? {
        videoView?.let { return it }
        val root = findViewById<ViewGroup>(android.R.id.content) ?: return null
        val view = SurfaceView(this)
        // No setBackgroundColor here: a SurfaceView background is drawn in the
        // window above the video hole and would hide every decoded frame.
        view.holder.addCallback(object : SurfaceHolder.Callback {
            override fun surfaceCreated(holder: SurfaceHolder) {
                // Safe even without a session: Rust just keeps the surface.
                VideoBridge.nativeSetSurface(holder.surface)
                val pending = pendingVideoAttach
                pendingVideoAttach = null
                pending?.success(mapOf("surfaceView" to true))
            }

            override fun surfaceChanged(
                holder: SurfaceHolder,
                format: Int,
                width: Int,
                height: Int,
            ) = Unit

            override fun surfaceDestroyed(holder: SurfaceHolder) {
                VideoBridge.nativeSetSurface(null)
            }
        })
        root.addView(view, 0, FrameLayout.LayoutParams(1, 1))
        videoView = view
        return view
    }

    /** Hands the SurfaceView surface to Rust, waiting for creation if needed. */
    private fun attachSurfaceView(result: MethodChannel.Result): Boolean {
        val view = ensureVideoView() ?: return false
        view.visibility = View.VISIBLE
        if (view.holder.surface.isValid) {
            VideoBridge.nativeSetSurface(view.holder.surface)
            result.success(mapOf("surfaceView" to true))
        } else {
            // surfaceCreated will complete it.
            pendingVideoAttach = result
        }
        return true
    }

    private fun setVideoRect(left: Float, top: Float, width: Float, height: Float): Boolean {
        val view = ensureVideoView() ?: return false
        val params = FrameLayout.LayoutParams(
            width.toInt().coerceAtLeast(1),
            height.toInt().coerceAtLeast(1),
        )
        params.leftMargin = left.toInt()
        params.topMargin = top.toInt()
        params.gravity = Gravity.TOP or Gravity.START
        view.layoutParams = params
        view.visibility = View.VISIBLE
        return true
    }

    private fun hideVideo() {
        holdLowLatencyWifi(false)
        matchDisplayTo(0)
        pendingVideoAttach = null
        VideoBridge.nativeSetSurface(null)
        videoView?.visibility = View.GONE
    }

    // ---- physical gamepads --------------------------------------------------

    private fun setGamepadActive(active: Boolean) {
        if (gamepadActive == active) return
        gamepadActive = active
        if (!active) {
            // Release every held button on the host; dropping the pads is the
            // host's job when the session itself ends.
            for ((deviceId, index) in gamepadIndexes) {
                gamepadStates.remove(deviceId)
                emitGamepad(index, GamepadState())
            }
            gamepadEmitted.clear()
            gamepadIndexes.clear()
        }
    }

    private fun indexFor(deviceId: Int): Int =
        gamepadIndexes.getOrPut(deviceId) { nextGamepadIndex++ }

    private fun emitGamepad(index: Int, state: GamepadState) {
        val buttons = state.buttons or state.hat
        val snapshot = listOf(
            buttons,
            state.lt,
            state.rt,
            state.lx,
            state.ly,
            state.rx,
            state.ry,
        )
        // Sticks emit continuously; only changed snapshots belong on the wire.
        if (gamepadEmitted[index] == snapshot) return
        gamepadEmitted[index] = snapshot
        gamepadChannel?.invokeMethod(
            "state",
            mapOf(
                "index" to index,
                "buttons" to buttons,
                "leftTrigger" to state.lt,
                "rightTrigger" to state.rt,
                "thumbLx" to state.lx,
                "thumbLy" to state.ly,
                "thumbRx" to state.rx,
                "thumbRy" to state.ry,
            ),
        )
    }

    private fun isGamepadKey(event: KeyEvent): Boolean {
        val sources = event.source or (event.device?.sources ?: 0)
        return (sources and InputDevice.SOURCE_GAMEPAD) != 0 ||
            (sources and InputDevice.SOURCE_JOYSTICK) != 0
    }

    private fun isGamepadMotion(event: MotionEvent): Boolean {
        val sources = event.source or (event.device?.sources ?: 0)
        return (sources and InputDevice.SOURCE_GAMEPAD) != 0 ||
            (sources and InputDevice.SOURCE_JOYSTICK) != 0
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        // Consuming the event keeps gamepad buttons out of Flutter's keyboard
        // pipeline, so A on a controller never types a letter on the PC.
        if (gamepadActive && isGamepadKey(event) && handleGamepadKey(event)) return true
        return super.dispatchKeyEvent(event)
    }

    override fun dispatchGenericMotionEvent(event: MotionEvent): Boolean {
        if (gamepadActive && isGamepadMotion(event) && handleGamepadMotion(event)) return true
        return super.dispatchGenericMotionEvent(event)
    }

    private fun handleGamepadKey(event: KeyEvent): Boolean {
        val trigger = when (event.keyCode) {
            KeyEvent.KEYCODE_BUTTON_L2 -> 0
            KeyEvent.KEYCODE_BUTTON_R2 -> 1
            else -> -1
        }
        val bit = gamepadButton(event.keyCode)
        if (trigger < 0 && bit == 0) return false

        val state = gamepadStates.getOrPut(event.deviceId) { GamepadState() }
        val down = event.action == KeyEvent.ACTION_DOWN
        when {
            trigger == 0 -> state.lt = if (down) 255 else 0
            trigger == 1 -> state.rt = if (down) 255 else 0
            down -> state.buttons = state.buttons or bit
            else -> state.buttons = state.buttons and bit.inv()
        }
        emitGamepad(indexFor(event.deviceId), state)
        return true
    }

    private fun handleGamepadMotion(event: MotionEvent): Boolean {
        val device = event.device ?: return false
        val state = gamepadStates.getOrPut(event.deviceId) { GamepadState() }

        if (hasAxis(device, event, MotionEvent.AXIS_X)) {
            state.lx = stick(event, MotionEvent.AXIS_X)
        }
        if (hasAxis(device, event, MotionEvent.AXIS_Y)) {
            // Android Y grows downwards, XInput grows upwards.
            state.ly = -stick(event, MotionEvent.AXIS_Y)
        }
        if (hasAxis(device, event, MotionEvent.AXIS_Z)) {
            state.rx = stick(event, MotionEvent.AXIS_Z)
        }
        if (hasAxis(device, event, MotionEvent.AXIS_RZ)) {
            state.ry = -stick(event, MotionEvent.AXIS_RZ)
        }
        triggerAxis(device, event, MotionEvent.AXIS_LTRIGGER, MotionEvent.AXIS_BRAKE)
            ?.let { state.lt = it }
        triggerAxis(device, event, MotionEvent.AXIS_RTRIGGER, MotionEvent.AXIS_GAS)
            ?.let { state.rt = it }

        val hatX = event.getAxisValue(MotionEvent.AXIS_HAT_X)
        val hatY = event.getAxisValue(MotionEvent.AXIS_HAT_Y)
        var hat = 0
        if (hatY < -0.5f) hat = hat or GP_UP
        if (hatY > 0.5f) hat = hat or GP_DOWN
        if (hatX < -0.5f) hat = hat or GP_LEFT
        if (hatX > 0.5f) hat = hat or GP_RIGHT
        state.hat = hat

        emitGamepad(indexFor(event.deviceId), state)
        return true
    }

    private fun hasAxis(device: InputDevice, event: MotionEvent, axis: Int): Boolean =
        device.getMotionRange(axis, event.source) != null

    private fun stick(event: MotionEvent, axis: Int): Int =
        (event.getAxisValue(axis).coerceIn(-1f, 1f) * 32767f)
            .toInt()
            .coerceIn(-32768, 32767)

    private fun trigger(event: MotionEvent, axis: Int): Int =
        (event.getAxisValue(axis).coerceIn(0f, 1f) * 255f)
            .toInt()
            .coerceIn(0, 255)

    private fun triggerAxis(
        device: InputDevice,
        event: MotionEvent,
        primary: Int,
        fallback: Int,
    ): Int? = when {
        hasAxis(device, event, primary) -> trigger(event, primary)
        hasAxis(device, event, fallback) -> trigger(event, fallback)
        else -> null
    }

    private fun gamepadButton(keyCode: Int): Int = when (keyCode) {
        KeyEvent.KEYCODE_DPAD_UP -> GP_UP
        KeyEvent.KEYCODE_DPAD_DOWN -> GP_DOWN
        KeyEvent.KEYCODE_DPAD_LEFT -> GP_LEFT
        KeyEvent.KEYCODE_DPAD_RIGHT -> GP_RIGHT
        KeyEvent.KEYCODE_BUTTON_START -> GP_START
        KeyEvent.KEYCODE_BUTTON_SELECT -> GP_BACK
        KeyEvent.KEYCODE_BUTTON_THUMBL -> GP_LTHUMB
        KeyEvent.KEYCODE_BUTTON_THUMBR -> GP_RTHUMB
        KeyEvent.KEYCODE_BUTTON_L1 -> GP_LB
        KeyEvent.KEYCODE_BUTTON_R1 -> GP_RB
        KeyEvent.KEYCODE_BUTTON_MODE -> GP_GUIDE
        KeyEvent.KEYCODE_BUTTON_A -> GP_A
        KeyEvent.KEYCODE_BUTTON_B -> GP_B
        KeyEvent.KEYCODE_BUTTON_X -> GP_X
        KeyEvent.KEYCODE_BUTTON_Y -> GP_Y
        else -> 0
    }

    private val gamepadDeviceListener = object : InputManager.InputDeviceListener {
        override fun onInputDeviceAdded(deviceId: Int) {}
        override fun onInputDeviceChanged(deviceId: Int) {}

        override fun onInputDeviceRemoved(deviceId: Int) {
            if (!gamepadActive) return
            val index = gamepadIndexes.remove(deviceId) ?: return
            gamepadStates.remove(deviceId)
            // Release whatever was held when the controller was unplugged.
            emitGamepad(index, GamepadState())
        }
    }

    override fun onResume() {
        super.onResume()
        val manager = getSystemService(INPUT_SERVICE) as InputManager
        inputManager = manager
        manager.registerInputDeviceListener(gamepadDeviceListener, null)
    }

    override fun onPause() {
        inputManager?.unregisterInputDeviceListener(gamepadDeviceListener)
        inputManager = null
        super.onPause()
    }

    /** Folder the controller writes downloaded host files into. */
    private fun ensureDownloadDir(): String {
        val base = getExternalFilesDir(null) ?: filesDir
        val dir = File(base, "PlanetDesk")
        if (!dir.exists()) dir.mkdirs()
        return dir.absolutePath
    }

    /** Copies the picked document into the cache so Rust/Dart can read it. */
    private fun copyPickedFile(uri: Uri): Map<String, Any?>? {
        return try {
            val name = safeFileName(queryDisplayName(uri))
            val outDir = File(cacheDir, "picks").apply { mkdirs() }
            val out = File(outDir, name)
            // queryDisplayName comes from the document provider, so the name is
            // untrusted: it must never carry a path out of the cache folder.
            if (out.parentFile?.canonicalPath != outDir.canonicalPath) return null
            contentResolver.openInputStream(uri)?.use { input ->
                out.outputStream().use { output -> input.copyTo(output) }
            } ?: return null
            mapOf("path" to out.absolutePath, "name" to name, "size" to out.length())
        } catch (e: Exception) {
            null
        }
    }

    /** Strips folder separators and traversal names from a provider filename. */
    private fun safeFileName(raw: String?): String {
        val base = raw.orEmpty()
            .substringAfterLast('/')
            .substringAfterLast('\\')
            .replace(Regex("[\\p{Cntrl}]"), "")
            .trim()
        if (base.isEmpty() || base == "." || base == "..") return "picked.bin"
        return base.take(120)
    }

    private fun queryDisplayName(uri: Uri): String? {
        val cursor = contentResolver.query(uri, null, null, null, null) ?: return null
        return cursor.use {
            val index = it.getColumnIndex(OpenableColumns.DISPLAY_NAME)
            if (index >= 0 && it.moveToFirst()) it.getString(index) else null
        }
    }

    /**
     * Google Sign-In runs in native code on purpose: the Flutter plugins need
     * Windows symlinks at build time, while a Gradle dependency does not.
     */
    private fun startGoogleSignIn(webClientId: String) {
        val options = GoogleSignInOptions.Builder(GoogleSignInOptions.DEFAULT_SIGN_IN)
            .requestIdToken(webClientId)
            .requestEmail()
            .build()
        val client = GoogleSignIn.getClient(this, options)
        startActivityForResult(client.signInIntent, GOOGLE_SIGN_IN)
    }

    @Deprecated("FlutterActivity still routes plugin results through here")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode == PICK_FILE) {
            val pending = pendingPickResult
            pendingPickResult = null
            val uri = if (resultCode == RESULT_OK) data?.data else null
            val picked = uri?.let { copyPickedFile(it) }
            if (picked == null) pending?.error("pick_failed", "no file picked", null)
            else pending?.success(picked)
            return
        }
        if (requestCode != GOOGLE_SIGN_IN) return
        val pending = pendingAuthResult
        pendingAuthResult = null
        val task = GoogleSignIn.getSignedInAccountFromIntent(data)
        try {
            val account = task.getResult(ApiException::class.java)
            val idToken = account?.idToken
            if (idToken.isNullOrEmpty()) {
                pending?.error("no_id_token", "Google returned no ID token", null)
            } else {
                pending?.success(
                    mapOf(
                        "idToken" to idToken,
                        "email" to account.email,
                        "displayName" to account.displayName,
                    )
                )
            }
        } catch (e: ApiException) {
            pending?.error("google_sign_in", e.message, e.statusCode)
        }
    }

    private fun start(rate: Int, ch: Int): Boolean {
        if (track != null && rate == sampleRate && ch == channels) {
            if (track?.playState != AudioTrack.PLAYSTATE_PLAYING) track?.play()
            return true
        }
        stop()
        val channelMask =
            if (ch >= 2) AudioFormat.CHANNEL_OUT_STEREO else AudioFormat.CHANNEL_OUT_MONO
        val minBuf = AudioTrack.getMinBufferSize(
            rate,
            channelMask,
            AudioFormat.ENCODING_PCM_16BIT,
        )
        if (minBuf <= 0) return false
        // Room for ~200 ms: Dart pushes every 40 ms with jitter, and a
        // non-blocking write drops whatever does not fit.
        val bufSize = maxOf(minBuf * 2, rate * maxOf(ch, 1) * 2 / 5)
        val created = AudioTrack.Builder()
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                    .build()
            )
            .setAudioFormat(
                AudioFormat.Builder()
                    .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                    .setSampleRate(rate)
                    .setChannelMask(channelMask)
                    .build()
            )
            .setTransferMode(AudioTrack.MODE_STREAM)
            .setBufferSizeInBytes(bufSize)
            .build()
        if (created.state != AudioTrack.STATE_INITIALIZED) {
            created.release()
            return false
        }
        track = created
        sampleRate = rate
        channels = ch
        created.play()
        return true
    }

    private fun write(bytes: ByteArray): Int {
        val t = track ?: return -1
        if (bytes.isEmpty()) return 0
        val samples = ShortArray(bytes.size / 2)
        java.nio.ByteBuffer.wrap(bytes)
            .order(java.nio.ByteOrder.LITTLE_ENDIAN)
            .asShortBuffer()
            .get(samples)
        val written = t.write(samples, 0, samples.size, AudioTrack.WRITE_NON_BLOCKING)
        if (written < samples.size) underruns++
        return written * 2
    }

    private fun stop() {
        track?.let {
            try {
                it.pause()
                it.flush()
            } catch (_: IllegalStateException) {
            }
            it.release()
        }
        track = null
    }

    override fun onDestroy() {
        runCatching {
            (getSystemService(CONNECTIVITY_SERVICE) as ConnectivityManager)
                .unregisterNetworkCallback(networkCallback)
        }
        holdLowLatencyWifi(false)
        stopMic()
        stop()
        pendingVideoAttach = null
        VideoBridge.nativeSetSurface(null)
        videoSurface?.release()
        videoTexture?.release()
        videoView?.let { (it.parent as? ViewGroup)?.removeView(it) }
        videoView = null
        super.onDestroy()
    }
}
