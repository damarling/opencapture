package org.opencapture.recorder

import android.Manifest
import android.app.*
import android.content.*
import android.content.pm.ServiceInfo
import android.content.pm.PackageManager
import android.hardware.display.*
import android.media.*
import android.media.projection.*
import android.net.Uri
import android.os.*
import android.provider.DocumentsContract
import android.provider.MediaStore
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService
import android.view.*
import android.widget.*

object Native {
    init { System.loadLibrary("recorder") }
    external fun start(fd: Int, width: Int, height: Int, bitrate: Int, sound: Boolean, fps: Int, mkv: Boolean): Surface?
    external fun pause(paused: Boolean, timeUs: Long)
    external fun audio(data: ByteArray, timeUs: Long)
    external fun stop(): Boolean
}

val AUDIO = listOf("No audio", "Microphone only", "Internal audio only", "Microphone + internal")
val SIZES = listOf("360p" to 360, "480p" to 480, "720p" to 720, "1080p" to 1080, "Native" to 100000)
val BITRATES = listOf("Low" to 0.07, "Medium" to 0.13, "High" to 0.22)

val ORIENTATIONS = listOf("Auto", "Portrait", "Landscape")

val FRAME_RATES = listOf(15, 24, 30, 60)

class MainActivity : Activity() {
    private val projections by lazy { getSystemService(MediaProjectionManager::class.java) }

    private val prefs by lazy { getPreferences(MODE_PRIVATE) }
    private lateinit var folderButton: Button

    // A labelled button that opens a list. It replaces Spinner, which drew blank on some phones.
    private fun option(label: String, key: String, items: List<String>, initial: Int) = Button(this).apply {
        isAllCaps = false
        fun refresh() { text = "$label: ${items[prefs.getInt(key, initial)]}" }
        refresh()
        setOnClickListener {
            AlertDialog.Builder(this@MainActivity).setTitle(label)
                .setSingleChoiceItems(items.toTypedArray(), prefs.getInt(key, initial)) { dialog, i ->
                    prefs.edit().putInt(key, i).apply()
                    refresh()
                    dialog.dismiss()
                }.show()
        }
    }

    private fun requestRecording() {
        if (prefs.getInt("audio", 0) == 0 ||
            checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
        ) capture()
        else requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), 2)
    }

    private fun showFolder() {
        val folder = prefs.getString("folder", null)
        val name = if (folder == null) "Movies/OpenCapture" else
            DocumentsContract.getTreeDocumentId(Uri.parse(folder)).substringAfter(':').ifEmpty { "Storage root" }
        folderButton.text = "Save to: $name"
    }

    private fun chooseFolder() {
        AlertDialog.Builder(this).setTitle("Recording path")
            .setItems(arrayOf("Default (Movies/OpenCapture)", "Choose a folder")) { _, i ->
                if (i == 0) {
                    prefs.edit().remove("folder").apply()
                    showFolder()
                } else startActivityForResult(
                    Intent(Intent.ACTION_OPEN_DOCUMENT_TREE).putExtra(Intent.EXTRA_LOCAL_ONLY, true), 3)
            }.show()
    }

    private fun capture() = startActivityForResult(projections.createScreenCaptureIntent(), 1)

    override fun onRequestPermissionsResult(request: Int, names: Array<String>, results: IntArray) {
        if (request != 2) return
        if (results.firstOrNull() == PackageManager.PERMISSION_GRANTED) capture()
        else Toast.makeText(this, "Audio permission is needed, or choose No audio", Toast.LENGTH_LONG).show()
    }

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        if (Build.VERSION.SDK_INT >= 33 && intent.action != "record")
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 0)
        val start = Button(this).apply {
            text = "Start recording"
            setOnClickListener { requestRecording() }
        }
        val stop = Button(this).apply {
            text = "Stop recording"
            setOnClickListener { stopService(Intent(context, RecordService::class.java)) }
        }
        folderButton = Button(this).apply {
            isAllCaps = false
            setOnClickListener { chooseFolder() }
        }
        showFolder()
        setContentView(LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setPadding(48, 48, 48, 48)
            addView(option("Audio", "audio", AUDIO, 0))
            addView(option("Resolution", "size", SIZES.map { it.first }, 2))
            addView(option("Bitrate", "quality", BITRATES.map { it.first }, 1))
            addView(option("Frame rate", "fps", FRAME_RATES.map { "$it fps" }, 2))
            addView(option("Format", "format", listOf("MP4", "MKV"), 0))
            addView(option("Orientation", "orientation", ORIENTATIONS, 0))
            addView(folderButton)
            addView(start)
            addView(Button(context).apply {
                text = "Pause / resume"
                setOnClickListener {
                    if (RecordService.running)
                        startService(Intent(context, RecordService::class.java).setAction("pause"))
                }
            })
            addView(stop)
        })
        // Opened from the Quick Settings tile: go straight to the capture prompt.
        if (state == null && intent.action == "record") requestRecording()
    }

    override fun onActivityResult(request: Int, result: Int, data: Intent?) {
        val tree = data?.data
        if (request == 3 && result == RESULT_OK && tree != null) {
            contentResolver.takePersistableUriPermission(tree,
                Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
            prefs.edit().putString("folder", tree.toString()).apply()
            showFolder()
        }
        if (request == 1 && result == RESULT_OK && data != null) {
            startForegroundService(Intent(this, RecordService::class.java)
                .putExtra("code", result).putExtra("data", data)
                .putExtra("mkv", prefs.getInt("format", 0) == 1)
                .putExtra("fps", FRAME_RATES[prefs.getInt("fps", 2)])
                .putExtra("orientation", prefs.getInt("orientation", 0))
                .putExtra("audio", prefs.getInt("audio", 0))
                .putExtra("folder", prefs.getString("folder", null))
                .putExtra("size", SIZES[prefs.getInt("size", 2)].second)
                .putExtra("bpp", BITRATES[prefs.getInt("quality", 1)].second))
        }
        if (request == 1 && intent.action == "record") finish()
    }
}

class RecordService : Service() {
    companion object { @Volatile var running = false }
    private var projection: MediaProjection? = null
    private var display: VirtualDisplay? = null
    private var surface: Surface? = null
    private var file: ParcelFileDescriptor? = null
    private var uri: Uri? = null
    private var customFolder = false

    @Volatile private var capturing = false
    @Volatile private var paused = false
    private var recorded = 0L // milliseconds recorded before the current stretch
    private var since = 0L
    private var micInUse = false

    private fun togglePause() {
        val now = SystemClock.elapsedRealtime()
        paused = !paused
        if (paused) recorded += now - since else since = now
        Native.pause(paused, System.nanoTime() / 1000)
        notifyRecording(micInUse)
    }
    private var audioThread: Thread? = null
    private val records = mutableListOf<AudioRecord>()

    private fun startAudio(mode: Int, p: MediaProjection) {
        if (mode == 0) return
        val format = AudioFormat.Builder().setSampleRate(48000)
            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
            .setChannelMask(AudioFormat.CHANNEL_IN_MONO).build()
        fun builder() = AudioRecord.Builder().setAudioFormat(format).setBufferSizeInBytes(32768)
        if (mode == 1 || mode == 3)
            records += builder().setAudioSource(MediaRecorder.AudioSource.MIC).build()
        if (mode >= 2) {
            val config = AudioPlaybackCaptureConfiguration.Builder(p)
                .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
                .addMatchingUsage(AudioAttributes.USAGE_GAME)
                .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN).build()
            records += builder().setAudioPlaybackCaptureConfig(config).build()
        }
        records.forEach { it.startRecording() }
        capturing = true
        audioThread = Thread {
            val buffers = records.map { ShortArray(960) } // 20 ms
            var start = 0L
            var samples = 0L
            var framesRead = 0L
            val stamp = AudioTimestamp()
            // The AAC encoder adds about 2048 samples of silence before the real audio.
            val encoderDelayUs = 2048 * 1_000_000L / 48000
            while (capturing) {
                val counts = records.mapIndexed { i, r -> r.read(buffers[i], 0, 960) }
                val n = counts.min()
                if (n <= 0) break
                val first = framesRead // position of this chunk in the recording
                framesRead += n
                if (samples == 0L) {
                    // Ask Android when the sound was captured, not when we got to read it.
                    // records.last() is internal audio whenever that is enabled.
                    val ok = records.last().getTimestamp(stamp, AudioTimestamp.TIMEBASE_MONOTONIC) ==
                        AudioRecord.SUCCESS
                    if (!ok && framesRead < 24000) continue // not available yet: retry for 0.5 s
                    val captured = if (ok)
                        stamp.nanoTime / 1000 + (first - stamp.framePosition) * 1_000_000L / 48000
                    else System.nanoTime() / 1000 - n * 1_000_000L / 48000
                    start = captured - encoderDelayUs
                }
                val out = java.nio.ByteBuffer.allocate(n * 2).order(java.nio.ByteOrder.LITTLE_ENDIAN)
                for (i in 0 until n)
                    out.putShort(buffers.sumOf { it[i].toInt() }.coerceIn(-32768, 32767).toShort())
                if (!paused) { // keep reading, but drop what was heard during a pause
                    Native.audio(out.array(), start + samples * 1_000_000L / 48000)
                    samples += n
                }
            }
        }.also { it.start() }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    @Suppress("DEPRECATION")
    override fun onStartCommand(intent: Intent?, flags: Int, id: Int): Int {
        if (intent?.action == "stop" || intent == null) { stopSelf(); return START_NOT_STICKY }
        if (intent.action == "pause") {
            if (running) togglePause()
            return START_NOT_STICKY
        }
        if (projection != null) return START_NOT_STICKY
        val mode = intent.getIntExtra("audio", 0)
        micInUse = mode == 1 || mode == 3
        since = SystemClock.elapsedRealtime()
        notifyRecording(micInUse) // must happen before getMediaProjection
        try {
            val data: Intent = intent.getParcelableExtra("data")!!
            val p = getSystemService(MediaProjectionManager::class.java)
                .getMediaProjection(intent.getIntExtra("code", 0), data)!!
            projection = p
            p.registerCallback(object : MediaProjection.Callback() {
                override fun onStop() = stopSelf()
            }, Handler(Looper.getMainLooper()))

            val m = android.util.DisplayMetrics()
            getSystemService(DisplayManager::class.java)
                .getDisplay(Display.DEFAULT_DISPLAY).getRealMetrics(m)
            val short = intent.getIntExtra("size", 720)
            val scale = minOf(1f, short.toFloat() / minOf(m.widthPixels, m.heightPixels))
            var w = (m.widthPixels * scale).toInt() / 8 * 8
            var h = (m.heightPixels * scale).toInt() / 8 * 8

            // Auto keeps the screen's shape at the moment recording starts.
            val orientation = intent.getIntExtra("orientation", 0)
            if ((orientation == 1 && w > h) || (orientation == 2 && h > w)) w = h.also { h = w }

            val fps = intent.getIntExtra("fps", 30)
            val mkv = intent.getBooleanExtra("mkv", false)
            val mime = if (mkv) "video/x-matroska" else "video/mp4"
            val name = "rec_${System.currentTimeMillis()}.${if (mkv) "mkv" else "mp4"}"
            val folder = intent.getStringExtra("folder")
            customFolder = folder != null
            uri = if (folder != null) {
                val tree = Uri.parse(folder)
                val parent = DocumentsContract.buildDocumentUriUsingTree(
                    tree, DocumentsContract.getTreeDocumentId(tree))
                DocumentsContract.createDocument(contentResolver, parent, mime, name)!!
            } else {
                val values = ContentValues().apply {
                    put(MediaStore.Video.Media.DISPLAY_NAME, name)
                    put(MediaStore.Video.Media.MIME_TYPE, mime)
                    put(MediaStore.Video.Media.RELATIVE_PATH, "Movies/OpenCapture")
                    put(MediaStore.Video.Media.IS_PENDING, 1)
                }
                contentResolver.insert(MediaStore.Video.Media.EXTERNAL_CONTENT_URI, values)!!
            }
            file = contentResolver.openFileDescriptor(uri!!, "rw")!!
            surface = Native.start(file!!.fd, w, h,
                (w * h * fps * intent.getDoubleExtra("bpp", 0.13)).toInt(), mode != 0, fps, mkv)!!
            display = p.createVirtualDisplay("OpenCapture", w, h, m.densityDpi,
                DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR, surface, null, null)
            startAudio(mode, p)
            running = true
        } catch (e: Exception) {
            android.util.Log.e("OpenCapture", "start failed", e)
            Toast.makeText(this, "Could not start recording", Toast.LENGTH_LONG).show()
            stopSelf()
        }
        return START_NOT_STICKY
    }

    private fun notifyRecording(mic: Boolean) {
        getSystemService(NotificationManager::class.java).createNotificationChannel(
            NotificationChannel("rec", "Recording", NotificationManager.IMPORTANCE_LOW))
        val stop = PendingIntent.getService(this, 0,
            Intent(this, RecordService::class.java).setAction("stop"), PendingIntent.FLAG_IMMUTABLE)
        // A custom view keeps Stop visible without expanding the notification.
        val view = RemoteViews(packageName, R.layout.notification)
        val now = SystemClock.elapsedRealtime()
        val elapsed = recorded + if (paused) 0L else now - since
        view.setChronometer(R.id.time, now - elapsed, null, !paused)
        view.setTextViewText(R.id.title, if (paused) "Paused" else "Recording")
        view.setTextViewText(R.id.pause, if (paused) "RESUME" else "PAUSE")
        view.setOnClickPendingIntent(R.id.pause, PendingIntent.getService(this, 1,
            Intent(this, RecordService::class.java).setAction("pause"), PendingIntent.FLAG_IMMUTABLE))
        view.setOnClickPendingIntent(R.id.stop, stop)
        val note = Notification.Builder(this, "rec")
            .setSmallIcon(android.R.drawable.presence_video_online)
            .setStyle(Notification.DecoratedCustomViewStyle())
            .setCustomContentView(view)
            .setOngoing(true)
            .build()
        startForeground(1, note, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION or
            if (mic && Build.VERSION.SDK_INT >= 30) ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE else 0)
    }

    override fun onDestroy() {
        running = false
        capturing = false
        audioThread?.join()
        records.forEach { it.release() }
        display?.release()
        val saved = Native.stop()
        surface?.release()
        file?.close()
        uri?.let {
            if (saved) {
                if (!customFolder) contentResolver.update(it,
                    ContentValues().apply { put(MediaStore.Video.Media.IS_PENDING, 0) }, null, null)
                Toast.makeText(this, "Recording saved", Toast.LENGTH_SHORT).show()
            } else runCatching {
                if (customFolder) DocumentsContract.deleteDocument(contentResolver, it)
                else contentResolver.delete(it, null, null)
            }
        }
        projection?.stop()
    }
}

class RecordTile : TileService() {
    override fun onStartListening() = show(RecordService.running)

    override fun onClick() {
        if (RecordService.running) {
            stopService(Intent(this, RecordService::class.java))
            show(false)
        } else if (isLocked) unlockAndRun { openRecorder() }
        else openRecorder()
    }

    private fun show(active: Boolean) {
        qsTile?.apply {
            state = if (active) Tile.STATE_ACTIVE else Tile.STATE_INACTIVE
            updateTile()
        }
    }

    @Suppress("DEPRECATION")
    @android.annotation.SuppressLint("StartActivityAndCollapseDeprecated")
    private fun openRecorder() {
        val open = Intent(this, MainActivity::class.java).setAction("record")
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK)
        if (Build.VERSION.SDK_INT >= 34)
            startActivityAndCollapse(PendingIntent.getActivity(this, 0, open, PendingIntent.FLAG_IMMUTABLE))
        else startActivityAndCollapse(open)
    }
}
