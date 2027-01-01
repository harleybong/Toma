package app.toma.camera

import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.ImageFormat
import android.graphics.Matrix
import android.graphics.Rect
import android.graphics.YuvImage
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.hardware.camera2.params.OutputConfiguration
import android.hardware.camera2.params.SessionConfiguration
import android.media.ImageReader
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.os.PowerManager
import android.os.SystemClock
import android.provider.Settings
import android.util.Range
import android.view.Surface
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import java.io.BufferedReader
import java.io.ByteArrayOutputStream
import java.io.InputStreamReader
import java.net.InetSocketAddress
import java.net.Socket
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/**
 * Transmissão da câmera direta em H.264. Serviço em primeiro
 * plano: a tela pode apagar e a imagem segue para o Toma pela
 * rede local. A câmera entra direto no surface do MediaCodec
 * de hardware, sem JPEG nem cópia por quadro no caminho quente.
 *
 * O receptor comanda o bitrate com linhas RATE no modo
 * adaptativo; no fixo, escolhido no celular, RATE é ignorado
 * e a troca durante a transmissão vai num quadro de controle
 * BITRATE, aplicada na hora sem reconectar. KEYFRAME é a
 * recuperação de imagem travada do receptor: descarta o
 * que espera, só manda de novo a partir de um quadro de
 * sincronização com configuração. O receptor pode
 * parar e religar a câmera com STOP e START na mesma conexão,
 * sem reparear. Trocar lente, formato ou resolução reinicia
 * encoder e sessão e reconecta com o mesmo código.
 *
 * A notificação acompanha a conexão, sem órfã: transmitindo,
 * conectando ou reconectando dentro da carência curta, o
 * serviço fica em primeiro plano com texto honesto de cada
 * estado. Reconexão prolongada, STOP do PC, recusa e parada
 * pelo celular saem de primeiro plano e cancelam a
 * notificação. Sem primeiro plano a câmera não fica aberta
 * (permissão while-in-use do Android 14): a reconexão segue
 * só pelo socket, por tempo limitado, e ao reconectar o
 * serviço tenta voltar a primeiro plano com a notificação.
 * Com o app em segundo plano o Android 14 pode recusar essa
 * volta para o tipo câmera; nesse caso nada de câmera sem
 * notificação: tenta de novo até o limite, e abrir o app
 * dentro dele retoma na tentativa seguinte.
 */
class StreamService : Service() {

    enum class State { IDLE, CONNECTING, STREAMING, RECONNECTING, REFUSED, STOPPED_BY_PC }

    private val running = AtomicBoolean(false)
    /** Falso quando o PC mandou STOP: câmera e encoder liberados. */
    @Volatile private var streamingEnabled = false
    @Volatile private var controlConnected = false
    /** Segura os AUs até o HELLO de controle sair no START. */
    @Volatile private var holdFrames = false
    @Volatile private var needKeyframe = true
    @Volatile private var immediateReconnect = false
    @Volatile private var rateLevel = 2
    // Aviso do fixo alto: janelas de 1 s ruins/boas seguidas.
    private var warningBadWindows = 0
    private var warningGoodWindows = 0
    private var lastDroppedForWarning = 0L
    @Volatile private var writeStartedAt = 0L
    private val sequence = AtomicLong(0)

    private var host = ""
    private var port = Protocol.PORT
    private var code = ""
    @Volatile private var settings = CaptureSettings(null, vertical = false, hd1080 = false)
    @Volatile private var lens: LensOption? = null
    @Volatile private var effectiveSettings = settings
    @Volatile private var rotation = 0
    @Volatile private var torchOn = false

    private val stateLock = Object()
    private val writeLock = Object()
    private val sessionLock = Object()

    // Ciclo de vida da notificação: primeiro plano só com
    // conexão viva ou carência curta de reconexão.
    private enum class NotifKind { CONNECTING, STREAMING, RECONNECTING }
    private val foregroundLock = Object()
    @Volatile private var foregroundActive = false
    @Volatile private var notifKind: NotifKind? = null
    @Volatile private var disconnectedSinceMs = 0L
    @Volatile private var demotedSinceMs = 0L
    @Volatile private var stoppedByPcSinceMs = 0L
    @Volatile private var demotionGeneration = 0
    @Volatile private var demotionRunnable: Runnable? = null

    @Volatile private var socket: Socket? = null
    private var senderThread: Thread? = null
    private var wakeLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null

    private val cameraThread = HandlerThread("toma-cam-camera")
    private var cameraHandler: Handler? = null
    private val previewExecutor = Executors.newSingleThreadExecutor()
    // Controle vindo da tela sai fora da thread principal, em ordem.
    private val controlExecutor = Executors.newSingleThreadExecutor()
    private val previewBusy = AtomicBoolean(false)
    @Volatile private var lastPreviewAt = 0L

    // Sessão de câmera e encoder, protegidos por sessionLock.
    private var cameraDevice: CameraDevice? = null
    private var captureSession: CameraCaptureSession? = null
    private var requestBuilder: CaptureRequest.Builder? = null
    private var previewReader: ImageReader? = null
    @Volatile private var encoder: MediaCodec? = null
    @Volatile private var activeCodec: String = "H264"
    @Volatile private var codecFallback: Boolean = false
    @Volatile private var hevcFailed: Boolean = false
    private var encoderSurface: Surface? = null
    private var drainThread: Thread? = null
    @Volatile private var encoderRunning = false
    @Volatile private var sessionGeneration = 0
    @Volatile private var configBytes: ByteArray? = null

    private data class Au(
        val bytes: ByteArray, val timestampUs: Long,
        val flags: Int, val keyframe: Boolean
    )

    // Fila curta: cerca de 0,4 s a 30 fps. Encheu, descarta até
    // o próximo keyframe em vez de acumular imagem velha, que
    // era o que derrubava o JPEG para 640x360 a 0 fps.
    private val auQueue = ArrayBlockingQueue<Au>(12)

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        cameraThread.start()
        cameraHandler = Handler(cameraThread.looper)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action != null && intent.action != ACTION_STOP && !running.get()) {
            // Ação solta sem transmissão não cria serviço zumbi
            // nem deixa notificação órfã para trás.
            cancelNotification()
            stopSelf()
            return START_NOT_STICKY
        }
        when (intent?.action) {
            ACTION_STOP -> {
                stopStreaming()
                return START_NOT_STICKY
            }
            ACTION_TORCH -> {
                torchOn = !torchOn
                applyTorch()
                publishState()
                return START_STICKY
            }
            ACTION_FLIP -> {
                val lenses = CameraLenses.list(this)
                if (lenses.isNotEmpty()) {
                    val current = CameraLenses.resolve(lenses, settings.lensKey)
                    val next = lenses[(lenses.indexOf(current) + 1) % lenses.size]
                    applySettings(settings.copy(lensKey = next.key))
                }
                return START_STICKY
            }
            ACTION_CONFIGURE -> {
                applySettings(settingsFrom(intent))
                return START_STICKY
            }
            ACTION_RESUME -> {
                // Retomada manual depois que o socket fechou com a
                // câmera desligada pelo PC: reconecta e religa.
                // Primeiro plano antes da câmera, sempre: sem
                // notificação não há câmera aberta.
                if (running.get() && !streamingEnabled) {
                    if (!promoteToForeground(NotifKind.CONNECTING)) {
                        lastError = getString(R.string.error_open_app_to_resume)
                        publishState()
                        return START_STICKY
                    }
                    stoppedByPcSinceMs = 0
                    demotedSinceMs = 0
                    streamingEnabled = true
                    resolveSettings()
                    acquireLocks()
                    startCameraEncoder()
                    setState(
                        if (socket != null) State.STREAMING else State.CONNECTING
                    )
                    wakeSender()
                }
                return START_STICKY
            }
        }
        // Reinício sticky sem intent ou intent sem pareamento:
        // sem sessão viva, encerra sem notificação órfã.
        val newHost = intent?.getStringExtra(EXTRA_HOST) ?: run {
            if (!running.get()) {
                cancelNotification()
                stopSelf()
            }
            return START_NOT_STICKY
        }
        val newCode = intent.getStringExtra(EXTRA_CODE) ?: return START_NOT_STICKY
        val newPairing = newHost != host || newCode != code || !running.get()
        host = newHost
        port = intent.getIntExtra(EXTRA_PORT, Protocol.PORT)
        code = newCode
        settings = settingsFrom(intent)
        torchOn = false
        if (newPairing) {
            sentFrames = 0
            droppedFrames = 0
            resetFixedWarning()
        }

        // Pareamento novo zera os relógios de carência e de
        // segundo plano: a tentativa começa do zero.
        disconnectedSinceMs = 0
        demotedSinceMs = 0
        stoppedByPcSinceMs = 0
        demotionGeneration++
        cancelDemotionTimer()
        if (!promoteToForeground(NotifKind.CONNECTING)) {
            // Sem primeiro plano não há câmera honesta no
            // Android 14: encerra limpo em vez de transmitir
            // sem notificação ou ficar com notificação órfã.
            lastError = getString(R.string.error_open_app_to_resume)
            stopStreaming()
            return START_NOT_STICKY
        }
        acquireLocks()
        val wasRunning = running.getAndSet(true)
        streamingEnabled = true
        resolveSettings()
        if (!wasRunning) {
            setState(State.CONNECTING)
            startCameraEncoder()
            senderThread = Thread({ senderLoop() }, "toma-cam-envio").apply {
                isDaemon = true
                start()
            }
        } else {
            // Novo pareamento ou retomada com o serviço vivo:
            // troca destino e sessão, reconecta com o código novo.
            setState(State.CONNECTING)
            restartSession()
            wakeSender()
        }
        publishState()
        return START_STICKY
    }

    override fun onDestroy() {
        demotionGeneration++
        cancelDemotionTimer()
        running.set(false)
        streamingEnabled = false
        closeSocket()
        wakeSender()
        stopCameraEncoder()
        senderThread?.interrupt()
        releaseLocks()
        // Destruir o serviço sempre limpa a notificação, mesmo
        // se ele já tinha saído de primeiro plano.
        demoteFromForeground(forceCancel = true)
        previewExecutor.shutdownNow()
        controlExecutor.shutdownNow()
        // REFUSED fica visível na tela depois do stopSelf: o
        // onDestroy não pode apagar a recusa virando IDLE.
        if (state != State.REFUSED) setState(State.IDLE)
        cameraThread.quitSafely()
        super.onDestroy()
    }

    /** Parada pelo celular (tela ou ação da notificação): limpa tudo. */
    private fun stopStreaming() {
        resetFixedWarning()
        demotionGeneration++
        cancelDemotionTimer()
        running.set(false)
        streamingEnabled = false
        controlConnected = false
        closeSocket()
        wakeSender()
        stopCameraEncoder()
        previewBitmap = null
        releaseLocks()
        setState(State.IDLE)
        demoteFromForeground(forceCancel = true)
        stopSelf()
    }

    /** Arrastar o app para fora dos recentes encerra tudo. */
    override fun onTaskRemoved(rootIntent: Intent?) {
        stopStreaming()
        super.onTaskRemoved(rootIntent)
    }

    /**
     * Conexão com o PC perdida por qualquer rota: câmera e
     * encoder fecham na hora, sem carência capturando para o
     * vazio. Reconectar reabre pelo caminho normal.
     */
    private fun onConnectionLost() {
        stopCameraEncoder()
        previewBitmap = null
        releaseLocks()
    }

    private fun settingsFrom(intent: Intent): CaptureSettings = CaptureSettings(
        lensKey = intent.getStringExtra(EXTRA_LENS_KEY),
        vertical = intent.getBooleanExtra(EXTRA_VERTICAL, false),
        hd1080 = intent.getBooleanExtra(EXTRA_HD1080, false),
        bitrateFixed = intent.getBooleanExtra(EXTRA_BITRATE_FIXED, false),
        bitrateKbps = intent.getIntExtra(EXTRA_BITRATE_KBPS, 6000)
            .takeIf { it in Protocol.FIXED_BITRATE_OPTIONS_KBPS } ?: 6000,
        fps = intent.getIntExtra(EXTRA_FPS, Protocol.FPS).takeIf { it in Protocol.FPS_OPTIONS } ?: Protocol.FPS
    )

    /** Taxa vigente no encoder: fixa escolhida ou nível RATE do receptor. */
    private fun currentBitrateKbps(): Int =
        if (settings.bitrateFixed) settings.bitrateKbps
        else Protocol.bitrateKbpsForLevel(rateLevel)

    /** Resolve lente, resolução efetiva e rotação das escolhas atuais. */
    private fun resolveSettings() {
        val lenses = CameraLenses.list(this)
        val resolved = CameraLenses.resolve(lenses, settings.lensKey)
        lens = resolved
        val hd = resolved?.effectiveHd1080(settings.hd1080) ?: settings.hd1080
        effectiveSettings = settings.copy(
            lensKey = resolved?.key ?: settings.lensKey, hd1080 = hd
        )
        rotation = effectiveSettings.rotationFor(resolved?.sensorOrientation ?: 90)
        publishState()
    }

    /**
     * Troca de lente, formato ou resolução. Transmitindo,
     * reinicia encoder e sessão e reconecta com o mesmo código,
     * sem perder o pareamento. Desligado pelo PC, só guarda a
     * escolha para o próximo START.
     */
    private fun applySettings(newSettings: CaptureSettings) {
        if (newSettings == settings && running.get()) return
        val onlyBitrate = newSettings.copy(
            bitrateFixed = settings.bitrateFixed,
            bitrateKbps = settings.bitrateKbps
        ) == settings
        if (onlyBitrate && running.get()) {
            // Só bitrate: aplica no encoder na hora e avisa o PC
            // pelo quadro de controle, sem reparear, sem
            // reconectar e sem reiniciar câmera nem encoder.
            // Desligado pelo PC, vale no próximo START e o aviso
            // ainda sai se o controle estiver aberto.
            settings = newSettings
            effectiveSettings = effectiveSettings.copy(
                bitrateFixed = newSettings.bitrateFixed,
                bitrateKbps = newSettings.bitrateKbps
            )
            resetFixedWarning()
            weakNetwork = !settings.bitrateFixed && rateLevel >= 3
            applyBitrate()
            if (socket != null) {
                val payload = Protocol.bitrateControl(
                    settings.bitrateFixed, settings.bitrateKbps
                )
                controlExecutor.execute { sendControlFrame(payload) }
            }
            publishState()
            return
        }
        settings = newSettings
        torchOn = false
        resolveSettings()
        if (!running.get()) return
        if (streamingEnabled) {
            restartSession()
            wakeSender()
        }
        publishState()
    }

    private fun restartSession() {
        resetFixedWarning()
        stopCameraEncoder()
        auQueue.clear()
        needKeyframe = true
        immediateReconnect = true
        previewBitmap = null
        closeSocket()
        if (streamingEnabled) startCameraEncoder()
    }

    private fun wakeSender() {
        synchronized(stateLock) { stateLock.notifyAll() }
    }

    // ---- câmera e encoder ---------------------------------------

    private fun startCameraEncoder() {
        synchronized(sessionLock) {
            // Câmera só em primeiro plano, com notificação: fora
            // dele o Android 14 corta o acesso while-in-use de
            // qualquer jeito, e câmera sem notificação é o que
            // este ciclo de vida existe para impedir. Quem volta
            // a primeiro plano chama aqui de novo.
            if (!streamingEnabled || encoderRunning || !foregroundActive) return
            val currentLens = lens ?: run {
                resolveSettings()
                lens
            } ?: run {
                lastError = "sem câmera"
                publishState()
                return
            }
            val generation = ++sessionGeneration
            try {
                val codec = createEncoder(effectiveSettings)
                encoder = codec
                encoderSurface = codec.createInputSurface()
                codec.start()
                encoderRunning = true
                configBytes = null
                drainThread = Thread({ drainLoop(codec) }, "toma-cam-encoder").apply {
                    isDaemon = true
                    start()
                }
                applyBitrate()
                openCamera(currentLens, generation, withPreview = true)
            } catch (e: Exception) {
                lastError = e.javaClass.simpleName + (e.message?.let { ": $it" } ?: "")
                stopCameraEncoderLocked()
                scheduleCameraRetry(sessionGeneration)
                publishState()
            }
        }
    }

    private fun encoderFormat(mime: String, effective: CaptureSettings): MediaFormat =
        MediaFormat.createVideoFormat(
            mime, effective.encodedWidth, effective.encodedHeight
        ).apply {
            setInteger(
                MediaFormat.KEY_COLOR_FORMAT,
                MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface
            )
            setInteger(MediaFormat.KEY_BIT_RATE, currentBitrateKbps() * 1000)
            setInteger(MediaFormat.KEY_FRAME_RATE, effective.fps)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 2)
            setInteger(
                MediaFormat.KEY_BITRATE_MODE,
                MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR
            )
            if (Build.VERSION.SDK_INT >= 29) {
                setInteger(MediaFormat.KEY_PRIORITY, 0)
                setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
            }
            if (Build.VERSION.SDK_INT >= 30) {
                setInteger(MediaFormat.KEY_LATENCY, 0)
                // Ritmo de operação igual ao pedido: sem isto
                // alguns encoders tratam 30 como teto e
                // entregam o que a câmera der, 24 em pouca luz.
                setInteger(MediaFormat.KEY_OPERATING_RATE, effective.fps)
            }
        }

    /**
     * Codec automático: H.265 só com encoder de hardware que
     * configure de verdade no tamanho e ritmo pedidos, provado
     * criando e configurando um encoder de teste. Qualquer
     * falha cai para H.264 com aviso de fallback ao Toma.
     */
    private fun chooseCodec(effective: CaptureSettings): String {
        if (hevcFailed) {
            activeCodec = "H264"; codecFallback = true; return activeCodec
        }
        val mime = MediaFormat.MIMETYPE_VIDEO_HEVC
        val hardware = try {
            MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos.any { info ->
                info.isEncoder && info.supportedTypes.any {
                    it.equals(mime, ignoreCase = true)
                } && (Build.VERSION.SDK_INT < 29 || info.isHardwareAccelerated)
            }
        } catch (_: Exception) { false }
        if (!hardware) {
            activeCodec = "H264"; codecFallback = true; return activeCodec
        }
        var probe: MediaCodec? = null
        return try {
            probe = MediaCodec.createEncoderByType(mime)
            probe.configure(
                encoderFormat(mime, effective), null, null,
                MediaCodec.CONFIGURE_FLAG_ENCODE
            )
            activeCodec = "H265"; codecFallback = false; activeCodec
        } catch (_: Exception) {
            hevcFailed = true
            activeCodec = "H264"; codecFallback = true; activeCodec
        } finally {
            try { probe?.release() } catch (_: Exception) {}
        }
    }

    private fun createEncoder(effective: CaptureSettings): MediaCodec {
        val mime = if (activeCodec == "H265") {
            MediaFormat.MIMETYPE_VIDEO_HEVC
        } else {
            MediaFormat.MIMETYPE_VIDEO_AVC
        }
        try {
            val codec = MediaCodec.createEncoderByType(mime)
            codec.configure(
                encoderFormat(mime, effective), null, null,
                MediaCodec.CONFIGURE_FLAG_ENCODE
            )
            return codec
        } catch (e: Exception) {
            if (activeCodec != "H265") throw e
            // HEVC passou na prova e falhou no uso: reserva
            // H.264 na hora e marca fallback para o HELLO.
            hevcFailed = true
            activeCodec = "H264"; codecFallback = true
            val codec = MediaCodec.createEncoderByType(
                MediaFormat.MIMETYPE_VIDEO_AVC
            )
            codec.configure(
                encoderFormat(MediaFormat.MIMETYPE_VIDEO_AVC, effective),
                null, null, MediaCodec.CONFIGURE_FLAG_ENCODE
            )
            return codec
        }
    }

    @SuppressLint("MissingPermission")
    private fun openCamera(currentLens: LensOption, generation: Int, withPreview: Boolean) {
        val manager = getSystemService(CameraManager::class.java)
        try {
            manager.openCamera(currentLens.cameraId, object : CameraDevice.StateCallback() {
                override fun onOpened(device: CameraDevice) {
                    synchronized(sessionLock) {
                        if (generation != sessionGeneration || !streamingEnabled) {
                            device.close()
                            return
                        }
                        cameraDevice = device
                        createSession(device, currentLens, generation, withPreview)
                    }
                }

                override fun onDisconnected(device: CameraDevice) {
                    onCameraLost(device, generation)
                }

                override fun onError(device: CameraDevice, error: Int) {
                    lastError = "câmera erro $error"
                    onCameraLost(device, generation)
                }
            }, cameraHandler)
        } catch (e: Exception) {
            lastError = e.javaClass.simpleName + (e.message?.let { ": $it" } ?: "")
            scheduleCameraRetry(generation)
            publishState()
        }
    }

    private fun onCameraLost(device: CameraDevice, generation: Int) {
        synchronized(sessionLock) {
            try { device.close() } catch (_: Exception) {}
            if (cameraDevice === device) cameraDevice = null
            if (generation == sessionGeneration && streamingEnabled) {
                stopCameraEncoderLocked()
                scheduleCameraRetry(sessionGeneration)
            }
        }
        publishState()
    }

    /** Câmera ocupada ou erro passageiro: tenta de novo sem derrubar a conexão. */
    private fun scheduleCameraRetry(generation: Int) {
        cameraHandler?.postDelayed({
            if (running.get() && streamingEnabled && generation == sessionGeneration) {
                startCameraEncoder()
            }
        }, 2000)
    }

    private fun createSession(
        device: CameraDevice, currentLens: LensOption,
        generation: Int, withPreview: Boolean
    ) {
        val surface = encoderSurface ?: return
        val outputs = mutableListOf(OutputConfiguration(surface))
        if (withPreview) {
            val (pw, ph) = currentLens.previewSize()
            val reader = ImageReader.newInstance(pw, ph, ImageFormat.YUV_420_888, 2)
            reader.setOnImageAvailableListener({ r -> onPreviewImage(r) }, cameraHandler)
            previewReader = reader
            outputs.add(OutputConfiguration(reader.surface))
        }
        if (Build.VERSION.SDK_INT >= 28 && currentLens.physicalId != null) {
            outputs.forEach { it.setPhysicalCameraId(currentLens.physicalId) }
        }
        val callback = object : CameraCaptureSession.StateCallback() {
            override fun onConfigured(session: CameraCaptureSession) {
                synchronized(sessionLock) {
                    if (generation != sessionGeneration || !streamingEnabled) {
                        session.close()
                        return
                    }
                    captureSession = session
                    try {
                        val builder = device.createCaptureRequest(
                            CameraDevice.TEMPLATE_RECORD
                        ).apply {
                            addTarget(surface)
                            previewReader?.surface?.let { addTarget(it) }
                            set(
                                CaptureRequest.CONTROL_AF_MODE,
                                CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_VIDEO
                            )
                            currentLens.fpsRange(effectiveSettings.fps)?.let {
                                set(
                                    CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE,
                                    Range(it.first, it.second)
                                )
                            }
                            set(
                                CaptureRequest.FLASH_MODE,
                                if (torchOn && currentLens.hasFlash) {
                                    CaptureRequest.FLASH_MODE_TORCH
                                } else {
                                    CaptureRequest.FLASH_MODE_OFF
                                }
                            )
                        }
                        requestBuilder = builder
                        session.setRepeatingRequest(builder.build(), null, cameraHandler)
                        requestSyncFrame()
                    } catch (e: Exception) {
                        lastError = e.javaClass.simpleName +
                            (e.message?.let { ": $it" } ?: "")
                        stopCameraEncoderLocked()
                        scheduleCameraRetry(sessionGeneration)
                        publishState()
                    }
                }
            }

            override fun onConfigureFailed(session: CameraCaptureSession) {
                synchronized(sessionLock) {
                    if (generation != sessionGeneration) return
                    if (withPreview) {
                        // Combinação com prévia recusada: segue só
                        // com o encoder, a tela mostra o estado.
                        try { previewReader?.close() } catch (_: Exception) {}
                        previewReader = null
                        createSession(device, currentLens, generation, withPreview = false)
                    } else {
                        lastError = "sessão de câmera recusada"
                        stopCameraEncoderLocked()
                        scheduleCameraRetry(sessionGeneration)
                        publishState()
                    }
                }
            }
        }
        try {
            if (Build.VERSION.SDK_INT >= 28) {
                device.createCaptureSession(
                    SessionConfiguration(
                        SessionConfiguration.SESSION_REGULAR,
                        outputs,
                        { command -> cameraHandler?.post(command) },
                        callback
                    )
                )
            } else {
                @Suppress("DEPRECATION")
                device.createCaptureSession(outputs.map { it.surface }, callback, cameraHandler)
            }
        } catch (e: Exception) {
            lastError = e.javaClass.simpleName + (e.message?.let { ": $it" } ?: "")
            stopCameraEncoderLocked()
            scheduleCameraRetry(sessionGeneration)
            publishState()
        }
    }

    private fun applyTorch() {
        synchronized(sessionLock) {
            val session = captureSession ?: return
            val builder = requestBuilder ?: return
            val currentLens = lens ?: return
            try {
                builder.set(
                    CaptureRequest.FLASH_MODE,
                    if (torchOn && currentLens.hasFlash) {
                        CaptureRequest.FLASH_MODE_TORCH
                    } else {
                        CaptureRequest.FLASH_MODE_OFF
                    }
                )
                session.setRepeatingRequest(builder.build(), null, cameraHandler)
            } catch (_: Exception) {
            }
        }
    }

    private fun stopCameraEncoder() {
        synchronized(sessionLock) { stopCameraEncoderLocked() }
    }

    private fun stopCameraEncoderLocked() {
        sessionGeneration++
        encoderRunning = false
        try { captureSession?.close() } catch (_: Exception) {}
        captureSession = null
        requestBuilder = null
        try { cameraDevice?.close() } catch (_: Exception) {}
        cameraDevice = null
        try { previewReader?.close() } catch (_: Exception) {}
        previewReader = null
        val drain = drainThread
        drainThread = null
        if (drain != null && drain !== Thread.currentThread()) {
            try { drain.join(800) } catch (_: InterruptedException) {}
        }
        try { encoderSurface?.release() } catch (_: Exception) {}
        encoderSurface = null
        encoder = null
        configBytes = null
        auQueue.clear()
    }

    // ---- drenagem do encoder ------------------------------------

    private fun drainLoop(codec: MediaCodec) {
        val info = MediaCodec.BufferInfo()
        var firstPtsUs = -1L
        var baseUs = 0L
        var lastTsUs = 0L
        try {
            while (encoderRunning && encoder === codec) {
                val index = try {
                    codec.dequeueOutputBuffer(info, 10_000)
                } catch (_: Exception) {
                    break
                }
                when {
                    index == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> {
                        val format = codec.outputFormat
                        val csd0 = format.getByteBuffer("csd-0")
                        val csd1 = format.getByteBuffer("csd-1")
                        val csd2 = format.getByteBuffer("csd-2")
                        val parts = listOfNotNull(csd0, csd1, csd2).map { buffer ->
                            val bytes = ByteArray(buffer.remaining())
                            buffer.get(bytes)
                            ensureAnnexB(bytes)
                        }
                        if (parts.isNotEmpty()) {
                            configBytes = parts.reduce { a, b -> a + b }
                        }
                    }
                    index >= 0 -> {
                        try {
                            if (info.size > 0) {
                                val buffer = codec.getOutputBuffer(index)
                                if (buffer != null) {
                                    buffer.position(info.offset)
                                    buffer.limit(info.offset + info.size)
                                    val raw = ByteArray(info.size)
                                    buffer.get(raw)
                                    if (info.flags and
                                        MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0
                                    ) {
                                        configBytes = ensureAnnexB(raw)
                                    } else {
                                        if (firstPtsUs < 0) {
                                            firstPtsUs = info.presentationTimeUs
                                            baseUs = SystemClock.elapsedRealtimeNanos() / 1000
                                        }
                                        var tsUs = baseUs +
                                            (info.presentationTimeUs - firstPtsUs)
                                        if (tsUs <= lastTsUs) tsUs = lastTsUs + 1
                                        lastTsUs = tsUs
                                        enqueueAu(raw, tsUs, info.flags)
                                    }
                                }
                            }
                        } finally {
                            try { codec.releaseOutputBuffer(index, false) }
                            catch (_: Exception) {}
                        }
                        if (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0) break
                    }
                }
            }
        } finally {
            try { codec.stop() } catch (_: Exception) {}
            try { codec.release() } catch (_: Exception) {}
        }
    }

    private fun enqueueAu(raw: ByteArray, timestampUs: Long, codecFlags: Int) {
        val keyframe = codecFlags and MediaCodec.BUFFER_FLAG_KEY_FRAME != 0
        var flags = 0
        var bytes = raw
        if (keyframe) {
            flags = flags or Protocol.FLAG_KEYFRAME
            val config = configBytes
            val embedded = containsSps(raw)
            if (config != null || embedded) flags = flags or Protocol.FLAG_CONFIG
            if (config != null && !embedded) bytes = config + raw
        }
        val au = Au(bytes, timestampUs, flags, keyframe)
        if (!auQueue.offer(au)) {
            // Rede atrás do encoder: joga a fila fora e espera o
            // próximo keyframe, latência não acumula.
            val cleared = auQueue.size
            auQueue.clear()
            droppedFrames += cleared + 1
            needKeyframe = true
            requestSyncFrame()
            if (keyframe) auQueue.offer(au)
        }
    }

    private fun ensureAnnexB(bytes: ByteArray): ByteArray {
        val hasStartCode = bytes.size >= 4 &&
            bytes[0].toInt() == 0 && bytes[1].toInt() == 0 &&
            (bytes[2].toInt() == 1 ||
                (bytes[2].toInt() == 0 && bytes[3].toInt() == 1))
        return if (hasStartCode) bytes else byteArrayOf(0, 0, 0, 1) + bytes
    }

    /** O AU já traz SPS (NAL 7) nos primeiros NALs? */
    private fun containsSps(bytes: ByteArray): Boolean {
        var i = 0
        var scanned = 0
        while (i + 4 < bytes.size && scanned < 4) {
            val startCode = when {
                bytes[i].toInt() == 0 && bytes[i + 1].toInt() == 0 &&
                    bytes[i + 2].toInt() == 0 && bytes[i + 3].toInt() == 1 -> 4
                bytes[i].toInt() == 0 && bytes[i + 1].toInt() == 0 &&
                    bytes[i + 2].toInt() == 1 -> 3
                else -> 0
            }
            if (startCode == 0) {
                i++
                continue
            }
            if (activeCodec == "H265") {
                val nalType = (bytes[i + startCode].toInt() shr 1) and 0x3F
                if (nalType == 32 || nalType == 33) return true
                if (nalType <= 21) return false
            } else {
                val nalType = bytes[i + startCode].toInt() and 0x1F
                if (nalType == 7) return true
                if (nalType == 5 || nalType == 1) return false
            }
            scanned++
            i += startCode + 1
        }
        return false
    }

    private fun applyBitrate() {
        val codec = encoder ?: return
        try {
            codec.setParameters(Bundle().apply {
                putInt(
                    MediaCodec.PARAMETER_KEY_VIDEO_BITRATE,
                    currentBitrateKbps() * 1000
                )
            })
        } catch (_: Exception) {
        }
    }

    private fun requestSyncFrame() {
        val codec = encoder ?: return
        try {
            codec.setParameters(Bundle().apply {
                putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0)
            })
        } catch (_: Exception) {
        }
    }

    // ---- prévia --------------------------------------------------

    private fun onPreviewImage(reader: ImageReader) {
        val image = try {
            reader.acquireLatestImage()
        } catch (_: Exception) {
            null
        } ?: return
        val now = SystemClock.elapsedRealtime()
        if (now - lastPreviewAt < 250 || !previewBusy.compareAndSet(false, true)) {
            image.close()
            return
        }
        lastPreviewAt = now
        val rotate = rotation
        val mirror = lens?.isFront == true
        previewExecutor.execute {
            try {
                previewBitmap = previewBitmapFrom(image, rotate, mirror)
                listener?.invoke()
            } catch (_: Exception) {
            } finally {
                try { image.close() } catch (_: Exception) {}
                previewBusy.set(false)
            }
        }
    }

    private fun previewBitmapFrom(
        image: android.media.Image, rotate: Int, mirror: Boolean
    ): Bitmap? {
        val width = image.width
        val height = image.height
        val nv21 = ByteArray(width * height + width * height / 2)
        val yPlane = image.planes[0]
        val uPlane = image.planes[1]
        val vPlane = image.planes[2]
        var offset = 0
        for (row in 0 until height) {
            val rowStart = row * yPlane.rowStride
            if (yPlane.pixelStride == 1) {
                yPlane.buffer.position(rowStart)
                yPlane.buffer.get(nv21, offset, width)
                offset += width
            } else {
                for (col in 0 until width) {
                    nv21[offset++] = yPlane.buffer.get(rowStart + col * yPlane.pixelStride)
                }
            }
        }
        for (row in 0 until height / 2) {
            for (col in 0 until width / 2) {
                nv21[offset++] = vPlane.buffer.get(
                    row * vPlane.rowStride + col * vPlane.pixelStride
                )
                nv21[offset++] = uPlane.buffer.get(
                    row * uPlane.rowStride + col * uPlane.pixelStride
                )
            }
        }
        val out = ByteArrayOutputStream()
        val yuv = YuvImage(nv21, ImageFormat.NV21, width, height, null)
        if (!yuv.compressToJpeg(Rect(0, 0, width, height), 60, out)) return null
        val jpeg = out.toByteArray()
        val bitmap = BitmapFactory.decodeByteArray(jpeg, 0, jpeg.size) ?: return null
        if (rotate == 0 && !mirror) return bitmap
        val matrix = Matrix().apply {
            postRotate(rotate.toFloat())
            if (mirror) postScale(-1f, 1f)
        }
        return Bitmap.createBitmap(bitmap, 0, 0, bitmap.width, bitmap.height, matrix, true)
    }

    // ---- rede ---------------------------------------------------

    private fun deviceName(): String {
        val name = try {
            Settings.Global.getString(contentResolver, Settings.Global.DEVICE_NAME)
        } catch (_: Exception) {
            null
        }
        return name?.takeIf { it.isNotBlank() } ?: Build.MODEL ?: "Celular"
    }

    private fun closeSocket() {
        val current = socket
        socket = null
        controlConnected = false
        try { current?.close() } catch (_: Exception) {}
    }

    private fun sendControlFrame(payload: String): Boolean {
        val current = socket ?: return false
        val bytes = payload.toByteArray(Charsets.UTF_8)
        return try {
            synchronized(writeLock) {
                val output = current.getOutputStream()
                output.write(
                    Protocol.frameHeader(
                        sequence.incrementAndGet(),
                        SystemClock.elapsedRealtimeNanos() / 1000,
                        bytes.size, Protocol.FLAG_CONTROL
                    )
                )
                output.write(bytes)
                output.flush()
            }
            true
        } catch (_: Exception) {
            if (socket === current) closeSocket()
            wakeSender()
            false
        }
    }

    private fun senderLoop() {
        var backoffMs = 500L
        var everConnected = false
        var sentInWindow = 0
        var windowStart = SystemClock.elapsedRealtime()
        while (running.get()) {
            try {
                if (!streamingEnabled && socket == null) {
                    // Desligado pelo PC e socket fechado: ocioso,
                    // sem câmera, sem notificação e sem reconectar
                    // em loop. Só a retomada manual ou novo
                    // pareamento acorda, e só dentro do limite de
                    // segundo plano: depois ele encerra limpo em
                    // vez de virar serviço invisível para sempre.
                    if (backgroundLimitExceeded(stoppedByPcSinceMs)) {
                        stopStreaming()
                        return
                    }
                    setState(State.STOPPED_BY_PC)
                    synchronized(stateLock) {
                        if (running.get() && !streamingEnabled && socket == null) {
                            stateLock.wait(1000)
                        }
                    }
                    continue
                }
                if (socket == null) {
                    // Reconexão fora de primeiro plano tem limite:
                    // passou dele, encerra limpo sem notificação
                    // em vez de tentar invisível para sempre.
                    if (backgroundLimitExceeded(demotedSinceMs)) {
                        lastError = getString(R.string.error_connection_lost_timeout)
                        stopStreaming()
                        return
                    }
                    setState(
                        if (everConnected) State.RECONNECTING else State.CONNECTING
                    )
                    // Sem socket, câmera não fica aberta
                    // esperando: fecha já e só reabre com
                    // conexão de volta. Vale também para o
                    // pareamento inicial sem PC alcançável.
                    if (everConnected) onConnectionLost()
                    connect()
                    everConnected = true
                    backoffMs = 500
                    immediateReconnect = false
                    needKeyframe = true
                    auQueue.clear()
                    requestSyncFrame()
                    if (streamingEnabled) {
                        // Reconectou: a notificação volta junto,
                        // antes da câmera. Promover sempre, mesmo
                        // já em primeiro plano, serializa com o
                        // rebaixamento da carência vencida: um dos
                        // dois termina primeiro e o outro vê o
                        // resultado, sem transmitir sem notificação.
                        // O Android 14 pode recusar a volta do tipo
                        // câmera com o app em segundo plano; aí a
                        // câmera não abre, o socket fecha e a
                        // tentativa repete até o limite. Abrir o
                        // app dentro dele retoma na próxima.
                        if (!promoteToForeground(NotifKind.STREAMING)) {
                            lastError = getString(R.string.error_open_app_to_resume)
                            closeSocket()
                            setState(State.RECONNECTING)
                            publishState()
                            try {
                                Thread.sleep(DEMOTED_RETRY_MS)
                            } catch (_: InterruptedException) {
                                return
                            }
                            continue
                        }
                        demotedSinceMs = 0
                        disconnectedSinceMs = 0
                        lastError = ""
                        acquireLocks()
                        startCameraEncoder()
                    }
                    if (streamingEnabled) lastError = ""
                    setState(
                        if (streamingEnabled) State.STREAMING else State.STOPPED_BY_PC
                    )
                    if (!streamingEnabled) sendControlFrame(Protocol.IDLE_CONTROL)
                }
                if (!streamingEnabled || holdFrames) {
                    // Conexão de controle aberta e ociosa, ou
                    // esperando o HELLO do START sair primeiro.
                    // Desligado pelo PC fora de primeiro plano,
                    // a espera pelo START também tem limite.
                    if (!streamingEnabled &&
                        backgroundLimitExceeded(stoppedByPcSinceMs)
                    ) {
                        stopStreaming()
                        return
                    }
                    synchronized(stateLock) { stateLock.wait(250) }
                    continue
                }
                val au = auQueue.poll(100, TimeUnit.MILLISECONDS)
                if (au == null) {
                    val now = SystemClock.elapsedRealtime()
                    if (now - windowStart >= 1000) {
                        evaluateFixedWarning(sentInWindow)
                        if (fps != 0) {
                            fps = 0
                            listener?.invoke()
                        }
                        sentInWindow = 0
                        windowStart = now
                    }
                    continue
                }
                if (needKeyframe && !au.keyframe) {
                    droppedFrames++
                    continue
                }
                val current = socket ?: continue
                var sent = false
                synchronized(writeLock) {
                    // STOP pode ter chegado enquanto esperava a
                    // trava: quadro depois do IDLE não sai.
                    if (streamingEnabled && !holdFrames && socket === current) {
                        val output = current.getOutputStream()
                        writeStartedAt = SystemClock.elapsedRealtime()
                        try {
                            output.write(
                                Protocol.frameHeader(
                                    sequence.incrementAndGet(), au.timestampUs,
                                    au.bytes.size, au.flags
                                )
                            )
                            output.write(au.bytes)
                            output.flush()
                        } finally {
                            writeStartedAt = 0
                        }
                        sent = true
                    }
                }
                if (!sent) continue
                if (au.keyframe) needKeyframe = false
                sentFrames++
                sentInWindow++
                val now = SystemClock.elapsedRealtime()
                if (now - windowStart >= 1000) {
                    fps = sentInWindow
                    evaluateFixedWarning(sentInWindow)
                    sentInWindow = 0
                    windowStart = now
                    listener?.invoke()
                }
            } catch (_: InterruptedException) {
                return
            } catch (e: Exception) {
                if (!running.get()) return
                if (e is RefusedException) {
                    // Recusado: câmera fecha, notificação some e
                    // o serviço encerra. REFUSED fica na tela.
                    running.set(false)
                    streamingEnabled = false
                    closeSocket()
                    stopCameraEncoder()
                    previewBitmap = null
                    releaseLocks()
                    setState(State.REFUSED)
                    demoteFromForeground(forceCancel = true)
                    stopSelf()
                    return
                }
                lastError = e.javaClass.simpleName + (e.message?.let { ": $it" } ?: "")
                closeSocket()
                onConnectionLost()
                if (!streamingEnabled) {
                    // Socket fechou com a câmera desligada: fica
                    // ocioso esperando retomada manual.
                    setState(State.STOPPED_BY_PC)
                    continue
                }
                listener?.invoke()
                setState(State.RECONNECTING)
                if (immediateReconnect) {
                    immediateReconnect = false
                    continue
                }
                try {
                    Thread.sleep(backoffMs)
                } catch (_: InterruptedException) {
                    return
                }
                backoffMs = (backoffMs * 2).coerceAtMost(5000)
            }
        }
    }

    private class RefusedException : Exception("recusado")

    private fun connect() {
        val snapshotHost = host
        val snapshotCode = code
        val snapshotWidth = effectiveSettings.displayWidth
        val snapshotHeight = effectiveSettings.displayHeight
        val snapshotRotation = rotation
        val snapshotBitrateFixed = settings.bitrateFixed
        val snapshotBitrateKbps = currentBitrateKbps()
        val fresh = Socket()
        fresh.tcpNoDelay = true
        // Buffer pequeno: quadro velho não mora no socket.
        try { fresh.sendBufferSize = 64 * 1024 } catch (_: Exception) {}
        fresh.connect(InetSocketAddress(host, port), 3000)
        val output = fresh.getOutputStream()
        chooseCodec(effectiveSettings)
        val hello = Protocol.helloLine(
            code, effectiveSettings.displayWidth, effectiveSettings.displayHeight,
            rotation, deviceName(), snapshotBitrateFixed, snapshotBitrateKbps,
            activeCodec, codecFallback, settings.fps
        )
        output.write(hello.toByteArray(Charsets.UTF_8))
        output.flush()
        fresh.soTimeout = 5000
        // Mesmo leitor para a resposta e para o controle: um
        // segundo BufferedReader perderia bytes já bufferizados.
        val reader = BufferedReader(InputStreamReader(fresh.getInputStream()))
        val answer = reader.readLine() ?: throw java.io.IOException("sem resposta")
        if (!answer.startsWith("OK")) {
            try { fresh.close() } catch (_: Exception) {}
            throw RefusedException()
        }
        Protocol.parseRateLevel(answer)?.let { applyRateLevel(it) }
        if (!running.get() || snapshotHost != host || snapshotCode != code ||
            snapshotWidth != effectiveSettings.displayWidth ||
            snapshotHeight != effectiveSettings.displayHeight ||
            snapshotRotation != rotation
        ) {
            // Ajuste ou pareamento mudou durante o connect: o
            // hello que saiu já não vale, reconecta com o novo.
            try { fresh.close() } catch (_: Exception) {}
            immediateReconnect = true
            throw java.io.IOException("ajuste mudou durante a conexão")
        }
        // Prazo de leitura do controle: com o PING do Toma a
        // cada 2 s, 6 s sem linha é PC sumido.
        fresh.soTimeout = 6000
        socket = fresh
        controlConnected = true
        if (settings.bitrateFixed != snapshotBitrateFixed ||
            (settings.bitrateFixed && settings.bitrateKbps != snapshotBitrateKbps)
        ) {
            // Bitrate trocou durante o connect e o hello saiu com
            // o antigo: corrige pelo controle, sem reconectar.
            sendControlFrame(
                Protocol.bitrateControl(settings.bitrateFixed, settings.bitrateKbps)
            )
        }
        startControlReader(fresh, reader)
        startWriteWatchdog(fresh)
        publishState()
    }

    private fun startControlReader(current: Socket, reader: BufferedReader) {
        Thread({
            var sawPing = false
            try {
                while (running.get() && socket === current) {
                    val line = try {
                        reader.readLine()
                    } catch (_: java.net.SocketTimeoutException) {
                        // Sem linha no prazo: se o Toma já
                        // mandava PING, ele sumiu e a câmera
                        // fecha já. PC antigo sem PING não
                        // derruba a sessão por este caminho.
                        if (sawPing) break else continue
                    } ?: break
                    when {
                        line.trim() == "PING" -> sawPing = true
                        line.startsWith("RATE ") ->
                            Protocol.parseRateLevel(line)?.let { applyRateLevel(it) }
                        line.trim() == "STOP" -> onPcStop()
                        line.trim() == "START" -> onPcStart()
                        line.trim() == "KEYFRAME" -> {
                            // Imagem travada no PC: o
                            // decodificador dele reiniciou e
                            // descarta tudo até um keyframe
                            // com configuração. Segura o envio
                            // até o quadro de sincronização,
                            // igual ao estouro da fila. PC
                            // antigo nunca manda esta linha e
                            // companheiro antigo ignora linha
                            // desconhecida, os dois lados são
                            // compatíveis.
                            needKeyframe = true
                            requestSyncFrame()
                        }
                    }
                }
            } catch (_: Exception) {
            } finally {
                if (socket === current && streamingEnabled) onConnectionLost()
                if (socket === current) {
                    closeSocket()
                    if (running.get() && !streamingEnabled) {
                        setState(State.STOPPED_BY_PC)
                    } else if (running.get() && streamingEnabled) {
                        // Conexão sumiu: a notificação já muda para
                        // reconectando e a carência começa agora,
                        // sem esperar o sender perceber.
                        setState(State.RECONNECTING)
                    }
                    wakeSender()
                }
            }
        }, "toma-cam-controle").apply { isDaemon = true; start() }
    }

    /**
     * STOP do PC: libera câmera e encoder, mantém o controle
     * aberto e a notificação some junto, saindo de primeiro
     * plano. A espera pelo START segue em segundo plano, com
     * limite, e o START tenta voltar a primeiro plano.
     */
    private fun onPcStop() {
        if (!streamingEnabled) return
        streamingEnabled = false
        fps = 0
        resetFixedWarning()
        stopCameraEncoder()
        previewBitmap = null
        releaseWifiLock()
        releaseWakeLock()
        setState(State.STOPPED_BY_PC)
        sendControlFrame(Protocol.IDLE_CONTROL)
        wakeSender()
        publishState()
    }

    /** START do PC: religa na mesma conexão, HELLO antes dos AUs. */
    private fun onPcStart() {
        if (streamingEnabled || !running.get()) return
        // Notificação de volta antes da câmera. Com o app em
        // segundo plano o Android 14 pode recusar o tipo
        // câmera: aí a câmera não religa sem notificação, o
        // PC recebe IDLE e a tela diz para abrir o app. O
        // relógio do limite de segundo plano segue correndo.
        if (!promoteToForeground(NotifKind.CONNECTING)) {
            lastError = getString(R.string.error_open_app_to_resume)
            sendControlFrame(Protocol.IDLE_CONTROL)
            setState(State.STOPPED_BY_PC)
            publishState()
            return
        }
        stoppedByPcSinceMs = 0
        demotedSinceMs = 0
        lastError = ""
        holdFrames = true
        resolveSettings()
        acquireLocks()
        streamingEnabled = true
        auQueue.clear()
        needKeyframe = true
        startCameraEncoder()
        val sent = sendControlFrame(
            Protocol.helloControl(
                effectiveSettings.displayWidth,
                effectiveSettings.displayHeight, rotation,
                settings.bitrateFixed, currentBitrateKbps(),
                activeCodec, codecFallback, settings.fps
            )
        )
        holdFrames = false
        if (sent) {
            requestSyncFrame()
            setState(State.STREAMING)
        } else {
            // Socket morreu no meio: o sender reconecta com
            // hello completo e o mesmo código.
            setState(State.RECONNECTING)
        }
        wakeSender()
        publishState()
    }

    private fun startWriteWatchdog(current: Socket) {
        Thread({
            while (running.get() && socket === current && !current.isClosed) {
                val started = writeStartedAt
                if (started > 0 && SystemClock.elapsedRealtime() - started > 2500) {
                    // Escrita travada: fecha e reconecta em vez de
                    // segurar quadro velho para sempre.
                    if (socket === current) {
                        closeSocket()
                        onConnectionLost()
                    }
                    wakeSender()
                    break
                }
                try {
                    Thread.sleep(250)
                } catch (_: InterruptedException) {
                    break
                }
            }
        }, "toma-cam-vigia").apply { isDaemon = true; start() }
    }

    private fun applyRateLevel(level: Int) {
        // Fixo escolhido no celular: RATE do PC não manda nada.
        // Ao voltar ao adaptativo, vale o último nível conhecido
        // até o receptor mandar o próximo RATE.
        if (settings.bitrateFixed) return
        rateLevel = level.coerceIn(0, Protocol.RATE_LEVELS_KBPS.lastIndex)
        applyBitrate()
        weakNetwork = rateLevel >= 3
        publishState()
    }

    private fun resetFixedWarning() {
        warningBadWindows = 0
        warningGoodWindows = 0
        lastDroppedForWarning = droppedFrames
        fixedBitrateWarning = false
    }

    /**
     * Aviso honesto do fixo que a rede não acompanha, sem
     * derrubar a taxa sozinho: janela de 1 s é ruim se houve
     * descarte, se a fila de AUs está cheia ou se saiu menos
     * de 80% dos 30 fps. Duas janelas ruins seguidas ligam o
     * aviso, duas boas seguidas apagam, para não piscar.
     */
    private fun evaluateFixedWarning(sentInWindow: Int) {
        if (!settings.bitrateFixed || !streamingEnabled) {
            if (fixedBitrateWarning) {
                resetFixedWarning()
                listener?.invoke()
            }
            return
        }
        val dropped = droppedFrames - lastDroppedForWarning
        lastDroppedForWarning = droppedFrames
        val bad = dropped > 0 || auQueue.size >= 9 ||
            sentInWindow < settings.fps * 4 / 5
        if (bad) {
            warningBadWindows++
            warningGoodWindows = 0
        } else {
            warningGoodWindows++
            warningBadWindows = 0
        }
        val warning = when {
            warningBadWindows >= 2 -> true
            warningGoodWindows >= 2 -> false
            else -> fixedBitrateWarning
        }
        if (warning != fixedBitrateWarning) {
            fixedBitrateWarning = warning
            listener?.invoke()
        }
    }

    // ---- primeiro plano e travas --------------------------------

    private fun buildNotification(kind: NotifKind): Notification {
        val manager = getSystemService(NotificationManager::class.java)
        val channel = NotificationChannel(
            CHANNEL_ID, getString(R.string.app_name), NotificationManager.IMPORTANCE_LOW
        )
        manager.createNotificationChannel(channel)
        val openIntent = PendingIntent.getActivity(
            this, 0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        val stopIntent = PendingIntent.getService(
            this, 1,
            Intent(this, StreamService::class.java).setAction(ACTION_STOP),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        val (title, text) = when (kind) {
            NotifKind.CONNECTING ->
                R.string.notif_connecting_title to R.string.notif_connecting_text
            NotifKind.STREAMING ->
                R.string.notif_title to R.string.notif_text
            NotifKind.RECONNECTING ->
                R.string.notif_reconnecting_title to R.string.notif_reconnecting_text
        }
        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.mipmap.ic_launcher)
            .setContentTitle(getString(title))
            .setContentText(getString(text))
            .setContentIntent(openIntent)
            .addAction(0, getString(R.string.notif_stop), stopIntent)
            .setOngoing(true)
            .build()
    }

    /**
     * Entra em primeiro plano com a notificação do estado, ou
     * só atualiza o texto se já estiver nele. Atualizar pelo
     * NotificationManager evita revalidar o tipo câmera a cada
     * troca de estado com o app em segundo plano.
     *
     * Falso quando o Android recusa a promoção, por exemplo
     * tipo câmera while-in-use com o app em segundo plano no
     * Android 14, ou permissão de câmera revogada. Quem chama
     * não abre a câmera nesse caso e nenhuma notificação fica
     * para trás.
     */
    private fun promoteToForeground(kind: NotifKind): Boolean {
        synchronized(foregroundLock) {
            if (foregroundActive) {
                if (notifKind != kind) {
                    try {
                        getSystemService(NotificationManager::class.java)
                            .notify(NOTIF_ID, buildNotification(kind))
                    } catch (_: Exception) {
                    }
                    notifKind = kind
                }
                return true
            }
            return try {
                val notification = buildNotification(kind)
                if (Build.VERSION.SDK_INT >= 34) {
                    startForeground(
                        NOTIF_ID, notification,
                        ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA
                    )
                } else {
                    startForeground(NOTIF_ID, notification)
                }
                foregroundActive = true
                notifKind = kind
                true
            } catch (_: Exception) {
                foregroundActive = false
                notifKind = null
                cancelNotification()
                false
            }
        }
    }

    /**
     * Sai de primeiro plano removendo a notificação e ainda
     * cancela pelo NotificationManager, para nenhum caminho
     * deixar notificação órfã. Sem primeiro plano e sem
     * forceCancel, é no-op barato para os estados repetidos.
     */
    private fun demoteFromForeground(forceCancel: Boolean = false) {
        synchronized(foregroundLock) {
            if (!foregroundActive && notifKind == null && !forceCancel) return
            if (foregroundActive) {
                try {
                    stopForeground(STOP_FOREGROUND_REMOVE)
                } catch (_: Exception) {
                }
            }
            foregroundActive = false
            notifKind = null
            cancelNotification()
        }
    }

    private fun cancelNotification() {
        try {
            getSystemService(NotificationManager::class.java).cancel(NOTIF_ID)
        } catch (_: Exception) {
        }
    }

    /** Relógio de segundo plano estourou? Zero é relógio desligado. */
    private fun backgroundLimitExceeded(sinceMs: Long): Boolean =
        sinceMs > 0 &&
            SystemClock.elapsedRealtime() - sinceMs >= BACKGROUND_LIMIT_MS

    private fun scheduleDemotionTimer() {
        if (demotionRunnable != null) return
        val generation = demotionGeneration
        val elapsed = if (disconnectedSinceMs > 0) {
            SystemClock.elapsedRealtime() - disconnectedSinceMs
        } else {
            0L
        }
        val remaining = (RECONNECT_GRACE_MS - elapsed).coerceAtLeast(0L)
        val runnable = Runnable { onDemotionTimer(generation) }
        demotionRunnable = runnable
        val handler = cameraHandler
        if (handler == null) {
            demotionRunnable = null
            return
        }
        handler.postDelayed(runnable, remaining)
    }

    private fun cancelDemotionTimer() {
        val runnable = demotionRunnable ?: return
        demotionRunnable = null
        try {
            cameraHandler?.removeCallbacks(runnable)
        } catch (_: Exception) {
        }
    }

    /**
     * Carência de reconexão vencida sem conexão: sai de
     * primeiro plano, a notificação some e a câmera fecha,
     * porque fora de primeiro plano o Android não deixa a
     * câmera aberta. A reconexão pelo socket continua em
     * segundo plano até o limite, com wake lock segurado só
     * para as tentativas não dormirem; wifi lock solta.
     */
    private fun onDemotionTimer(generation: Int) {
        demotionRunnable = null
        // A trava serializa com a promoção de quem acabou de
        // reconectar: ou o rebaixamento termina primeiro e a
        // promoção seguinte religa notificação e câmera, ou a
        // reconexão já pôs socket e estado e aqui não mexe.
        synchronized(foregroundLock) {
            if (generation != demotionGeneration || !running.get() ||
                !streamingEnabled || socket != null || !foregroundActive
            ) {
                return
            }
            if (state != State.CONNECTING && state != State.RECONNECTING) return
            val elapsed = if (disconnectedSinceMs > 0) {
                SystemClock.elapsedRealtime() - disconnectedSinceMs
            } else {
                RECONNECT_GRACE_MS
            }
            if (elapsed < RECONNECT_GRACE_MS) {
                scheduleDemotionTimer()
                return
            }
            if (demotedSinceMs == 0L) {
                demotedSinceMs = SystemClock.elapsedRealtime()
            }
            demoteFromForeground()
            stopCameraEncoder()
            previewBitmap = null
            releaseLocks()
            publishState()
        }
    }

    private fun acquireLocks() {
        try {
            if (wakeLock?.isHeld != true) {
                val power = getSystemService(PowerManager::class.java)
                wakeLock = power.newWakeLock(
                    PowerManager.PARTIAL_WAKE_LOCK, "toma-camera:transmissao"
                ).apply { acquire(30 * 60 * 1000L) }
            }
        } catch (_: Exception) {
        }
        try {
            if (wifiLock?.isHeld != true) {
                val wifi = applicationContext.getSystemService(WifiManager::class.java)
                val mode = if (Build.VERSION.SDK_INT >= 29) {
                    WifiManager.WIFI_MODE_FULL_LOW_LATENCY
                } else {
                    @Suppress("DEPRECATION") WifiManager.WIFI_MODE_FULL_HIGH_PERF
                }
                wifiLock = wifi.createWifiLock(mode, "toma-camera:transmissao")
                    .apply { setReferenceCounted(false); acquire() }
            }
        } catch (_: Exception) {
        }
    }

    private fun releaseWifiLock() {
        try {
            if (wifiLock?.isHeld == true) wifiLock?.release()
        } catch (_: Exception) {
        }
    }

    private fun releaseWakeLock() {
        try {
            if (wakeLock?.isHeld == true) wakeLock?.release()
        } catch (_: Exception) {
        }
    }

    private fun releaseLocks() {
        releaseWakeLock()
        releaseWifiLock()
    }

    /**
     * Estado e notificação andam juntos aqui, num lugar só:
     * STREAMING, CONNECTING e RECONNECTING em primeiro plano
     * atualizam o texto; perder a conexão arma a carência que
     * rebaixa e cancela; STOPPED_BY_PC, REFUSED e IDLE saem
     * de primeiro plano e cancelam na hora. Voltar a primeiro
     * plano é decisão de quem reconectou ou religou, nunca
     * deste método, para não promover por acidente.
     */
    private fun setState(newState: State) {
        val previous = state
        state = newState
        if (newState != State.STREAMING) fps = 0
        when (newState) {
            State.CONNECTING, State.RECONNECTING -> {
                if (foregroundActive) {
                    promoteToForeground(
                        if (newState == State.CONNECTING) {
                            NotifKind.CONNECTING
                        } else {
                            NotifKind.RECONNECTING
                        }
                    )
                }
                if (socket == null && streamingEnabled) {
                    if (disconnectedSinceMs == 0L) {
                        disconnectedSinceMs = SystemClock.elapsedRealtime()
                    }
                    if (foregroundActive) scheduleDemotionTimer()
                }
            }
            State.STREAMING -> {
                disconnectedSinceMs = 0
                demotedSinceMs = 0
                stoppedByPcSinceMs = 0
                demotionGeneration++
                cancelDemotionTimer()
                if (foregroundActive) promoteToForeground(NotifKind.STREAMING)
            }
            State.STOPPED_BY_PC -> {
                if (previous != State.STOPPED_BY_PC || stoppedByPcSinceMs == 0L) {
                    stoppedByPcSinceMs = SystemClock.elapsedRealtime()
                }
                disconnectedSinceMs = 0
                if (previous != State.STOPPED_BY_PC) {
                    demotionGeneration++
                    cancelDemotionTimer()
                }
                demoteFromForeground()
            }
            State.REFUSED, State.IDLE -> {
                disconnectedSinceMs = 0
                demotedSinceMs = 0
                stoppedByPcSinceMs = 0
                if (previous != newState) {
                    demotionGeneration++
                    cancelDemotionTimer()
                }
                demoteFromForeground()
            }
        }
        publishState()
    }

    private fun publishState() {
        weakNetwork = !settings.bitrateFixed && rateLevel >= 3
        fpsNotLocked = lens?.locksFps(settings.fps) == false
        frontLensActive = lens?.isFront == true
        torchActive = torchOn
        controlConnectedActive = controlConnected
        lensKeyActive = effectiveSettings.lensKey
        verticalActive = effectiveSettings.vertical
        hd1080Active = effectiveSettings.hd1080
        val range = lens?.fpsRange(settings.fps)
        resolutionLabel = "${effectiveSettings.displayWidth}x" +
            "${effectiveSettings.displayHeight} · ${settings.fps} fps" +
            (range?.let { " [${it.first}-${it.second}]" } ?: "") +
            " · ${currentBitrateKbps()} kbps"
        listener?.invoke()
    }

    companion object {
        const val ACTION_STOP = "app.toma.camera.STOP"
        const val ACTION_FLIP = "app.toma.camera.FLIP"
        const val ACTION_TORCH = "app.toma.camera.TORCH"
        const val ACTION_CONFIGURE = "app.toma.camera.CONFIGURE"
        const val ACTION_RESUME = "app.toma.camera.RESUME"
        const val EXTRA_HOST = "host"
        const val EXTRA_PORT = "port"
        const val EXTRA_CODE = "code"
        const val EXTRA_LENS_KEY = "lensKey"
        const val EXTRA_VERTICAL = "vertical"
        const val EXTRA_HD1080 = "hd1080"
        const val EXTRA_BITRATE_FIXED = "bitrateFixed"
        const val EXTRA_BITRATE_KBPS = "bitrateKbps"
        const val EXTRA_FPS = "fps"
        private const val CHANNEL_ID = "toma-camera"
        private const val NOTIF_ID = 47821
        // Sem conexão por este tempo, sai de primeiro plano e
        // a notificação some. Curto o bastante para não virar
        // órfã, longo o bastante para blip de Wi-Fi, troca de
        // lente e reinício rápido do PC não piscarem nem
        // perderem a câmera while-in-use.
        private const val RECONNECT_GRACE_MS = 8_000L
        // Fora de primeiro plano, reconexão e espera pelo
        // START do PC duram no máximo isto. Depois o serviço
        // encerra limpo: segundo plano invisível para sempre
        // não é promessa que o Android deixe cumprir, e o
        // sistema pode matar o processo antes do limite.
        private const val BACKGROUND_LIMIT_MS = 10 * 60_000L
        // Reconectou mas o Android recusou voltar a primeiro
        // plano: espera isto entre tentativas, sem martelar o
        // PC com hello a cada segundo.
        private const val DEMOTED_RETRY_MS = 5_000L

        @Volatile var state: State = State.IDLE
        @Volatile var fps: Int = 0
        @Volatile var resolutionLabel: String = ""
        @Volatile var frontLensActive: Boolean = false
        @Volatile var torchActive: Boolean = false
        @Volatile var controlConnectedActive: Boolean = false
        @Volatile var lensKeyActive: String? = null
        @Volatile var verticalActive: Boolean = false
        @Volatile var hd1080Active: Boolean = false
        @Volatile var previewBitmap: Bitmap? = null
        @Volatile var sentFrames: Long = 0
        @Volatile var droppedFrames: Long = 0
        @Volatile var weakNetwork: Boolean = false
        /** Lente sem faixa que trave 30: pode cair em pouca luz. */
        @Volatile var fpsNotLocked: Boolean = false
        /** Fixo alto e a rede atrás: fps/descartes/fila dizem que não acompanha. */
        @Volatile var fixedBitrateWarning: Boolean = false
        @Volatile var lastError: String = ""
        @Volatile var listener: (() -> Unit)? = null

        fun start(
            context: Context, host: String, port: Int, code: String,
            settings: CaptureSettings
        ) {
            val intent = Intent(context, StreamService::class.java)
                .putExtra(EXTRA_HOST, host)
                .putExtra(EXTRA_PORT, port)
                .putExtra(EXTRA_CODE, code)
                .putExtra(EXTRA_LENS_KEY, settings.lensKey)
                .putExtra(EXTRA_VERTICAL, settings.vertical)
                .putExtra(EXTRA_HD1080, settings.hd1080)
                .putExtra(EXTRA_BITRATE_FIXED, settings.bitrateFixed)
                .putExtra(EXTRA_BITRATE_KBPS, settings.bitrateKbps)
                .putExtra(EXTRA_FPS, settings.fps)
            ContextCompat.startForegroundService(context, intent)
        }

        fun configure(context: Context, settings: CaptureSettings) {
            val intent = Intent(context, StreamService::class.java)
                .setAction(ACTION_CONFIGURE)
                .putExtra(EXTRA_LENS_KEY, settings.lensKey)
                .putExtra(EXTRA_VERTICAL, settings.vertical)
                .putExtra(EXTRA_HD1080, settings.hd1080)
                .putExtra(EXTRA_BITRATE_FIXED, settings.bitrateFixed)
                .putExtra(EXTRA_BITRATE_KBPS, settings.bitrateKbps)
                .putExtra(EXTRA_FPS, settings.fps)
            context.startService(intent)
        }

        fun action(context: Context, action: String) {
            context.startService(Intent(context, StreamService::class.java).setAction(action))
        }
    }
}
