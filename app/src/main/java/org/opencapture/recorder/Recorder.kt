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
import android.provider.MediaStore
import android.view.*
import android.widget.*

object Native {
    init { System.loadLibrary("recorder") }
    external fun start(fd: Int, width: Int, height: Int, bitrate: Int, sound: Boolean): Surface?
    external fun audio(data: ByteArray, timeUs: Long)
    external fun stop(): Boolean
}

val AUDIO = listOf("No audio", "Microphone only", "Internal audio only", "Microphone + internal")
val SIZES = listOf("360p" to 360, "480p" to 480, "720p" to 720, "1080p" to 1080, "Native" to 100000)
val BITRATES = listOf("Low bitrate" to 0.07, "Medium bitrate" to 0.13, "High bitrate" to 0.22)

class MainActivity : Activity() {
    private val projections by lazy { getSystemService(MediaProjectionManager::class.java) }

    private lateinit var audio: Spinner
    private lateinit var size: Spinner
    private lateinit var quality: Spinner

    private fun spinner(items: List<String>, key: String, initial: Int) = Spinner(this).apply {
        val prefs = getPreferences(MODE_PRIVATE)
        adapter = ArrayAdapter(context, android.R.layout.simple_spinner_dropdown_item, items)
        setSelection(prefs.getInt(key, initial))
        onItemSelectedListener = object : AdapterView.OnItemSelectedListener {
            override fun onItemSelected(p: AdapterView<*>?, v: View?, i: Int, id: Long) =
                prefs.edit().putInt(key, i).apply()
            override fun onNothingSelected(p: AdapterView<*>?) {}
        }
    }

    private fun capture() = startActivityForResult(projections.createScreenCaptureIntent(), 1)

    override fun onRequestPermissionsResult(request: Int, names: Array<String>, results: IntArray) {
        if (request != 2) return
        if (results.firstOrNull() == PackageManager.PERMISSION_GRANTED) capture()
        else Toast.makeText(this, "Audio permission is needed, or choose No audio", Toast.LENGTH_LONG).show()
    }

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        if (Build.VERSION.SDK_INT >= 33)
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 0)
        val start = Button(this).apply {
            text = "Start recording"
            setOnClickListener {
                if (audio.selectedItemPosition == 0 ||
                    checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
                ) capture()
                else requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), 2)
            }
        }
        val stop = Button(this).apply {
            text = "Stop recording"
            setOnClickListener { stopService(Intent(context, RecordService::class.java)) }
        }
        audio = spinner(AUDIO, "audio", 0)
        size = spinner(SIZES.map { it.first }, "size", 2)
        quality = spinner(BITRATES.map { it.first }, "quality", 1)
        setContentView(LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            addView(audio)
            addView(size)
            addView(quality)
            addView(start)
            addView(stop)
        })
    }

    override fun onActivityResult(request: Int, result: Int, data: Intent?) {
        if (request == 1 && result == RESULT_OK && data != null) {
            startForegroundService(Intent(this, RecordService::class.java)
                .putExtra("code", result).putExtra("data", data)
                .putExtra("audio", audio.selectedItemPosition)
                .putExtra("size", SIZES[size.selectedItemPosition].second)
                .putExtra("bpp", BITRATES[quality.selectedItemPosition].second))
        }
    }
}

class RecordService : Service() {
    private var projection: MediaProjection? = null
    private var display: VirtualDisplay? = null
    private var surface: Surface? = null
    private var file: ParcelFileDescriptor? = null
    private var uri: Uri? = null

    @Volatile private var capturing = false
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
            while (capturing) {
                val counts = records.mapIndexed { i, r -> r.read(buffers[i], 0, 960) }
                val n = counts.min()
                if (n <= 0) break
                if (samples == 0L) start = System.nanoTime() / 1000 - n * 1_000_000L / 48000
                val out = java.nio.ByteBuffer.allocate(n * 2).order(java.nio.ByteOrder.LITTLE_ENDIAN)
                for (i in 0 until n)
                    out.putShort(buffers.sumOf { it[i].toInt() }.coerceIn(-32768, 32767).toShort())
                Native.audio(out.array(), start + samples * 1_000_000L / 48000)
                samples += n
            }
        }.also { it.start() }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    @Suppress("DEPRECATION")
    override fun onStartCommand(intent: Intent?, flags: Int, id: Int): Int {
        if (intent?.action == "stop" || intent == null) { stopSelf(); return START_NOT_STICKY }
        if (projection != null) return START_NOT_STICKY
        val mode = intent.getIntExtra("audio", 0)
        notifyRecording(mode == 1 || mode == 3) // must happen before getMediaProjection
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
            val w = (m.widthPixels * scale).toInt() / 8 * 8
            val h = (m.heightPixels * scale).toInt() / 8 * 8

            val values = ContentValues().apply {
                put(MediaStore.Video.Media.DISPLAY_NAME, "rec_${System.currentTimeMillis()}.mp4")
                put(MediaStore.Video.Media.MIME_TYPE, "video/mp4")
                put(MediaStore.Video.Media.RELATIVE_PATH, "Movies/OpenCapture")
                put(MediaStore.Video.Media.IS_PENDING, 1)
            }
            uri = contentResolver.insert(MediaStore.Video.Media.EXTERNAL_CONTENT_URI, values)!!
            file = contentResolver.openFileDescriptor(uri!!, "rw")!!
            surface = Native.start(file!!.fd, w, h,
                (w * h * 30 * intent.getDoubleExtra("bpp", 0.13)).toInt(), mode != 0)!!
            display = p.createVirtualDisplay("OpenCapture", w, h, m.densityDpi,
                DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR, surface, null, null)
            startAudio(mode, p)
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
        val note = Notification.Builder(this, "rec")
            .setSmallIcon(android.R.drawable.presence_video_online)
            .setContentTitle("Recording screen")
            .addAction(Notification.Action.Builder(null, "Stop", stop).build())
            .build()
        startForeground(1, note, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION or
            if (mic && Build.VERSION.SDK_INT >= 30) ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE else 0)
    }

    override fun onDestroy() {
        capturing = false
        audioThread?.join()
        records.forEach { it.release() }
        display?.release()
        val saved = Native.stop()
        surface?.release()
        file?.close()
        uri?.let {
            if (saved) {
                contentResolver.update(it,
                    ContentValues().apply { put(MediaStore.Video.Media.IS_PENDING, 0) }, null, null)
                Toast.makeText(this, "Saved to Movies/OpenCapture", Toast.LENGTH_SHORT).show()
            } else contentResolver.delete(it, null, null)
        }
        projection?.stop()
    }
}
