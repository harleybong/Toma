package app.toma.camera

import android.Manifest
import android.app.AlertDialog
import android.content.pm.PackageManager
import android.content.res.ColorStateList
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.os.Build
import android.os.Bundle
import android.text.InputType
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.Switch
import android.widget.TextView
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.MultiFormatReader
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.common.HybridBinarizer
import java.io.File
import java.util.Locale
import java.util.concurrent.Executors

/**
 * Tela única do companheiro, três estados: parear, ler QR e
 * transmitir. Voltar navega dentro do app antes de fechar.
 * Sem barra preta: desenho de borda a borda no grafite do Toma.
 */
class MainActivity : ComponentActivity() {

    private enum class Screen { HOME, SCAN, STREAM }

    private var screen = Screen.HOME
    private val root by lazy { FrameLayout(this) }
    private var scanExecutor = Executors.newSingleThreadExecutor()
    private var pendingAfterPermission: (() -> Unit)? = null
    private var quality1080 = false
    private var fps = Protocol.FPS
    private var vertical = false
    private var bitrateFixed = false
    /** Valor fixo guardado; 0 = nunca escolhido, vale o padrão da resolução. */
    private var bitrateKbps = 0
    private var lensKey: String? = null
    private var lenses: List<LensOption> = emptyList()
    private var statusText: TextView? = null
    private var fpsText: TextView? = null
    private var previewImage: ImageView? = null
    /** Manter pareamento: só com isto ligado o código fica guardado. */
    private var keepPairing = false
    /** Último pareamento desta abertura, só em memória, nunca em log. */
    private var lastPairing: Protocol.Pairing? = null
    /** Identificação do PC na tela: o protocolo não traz nome, vale o endereço. */
    private var pairingLabel = ""
    private var homeStreamingCard: LinearLayout? = null
    private var homeCardTitle: TextView? = null
    private var homeCardText: TextView? = null
    private var homeCardButtons: View? = null
    private var homeReconnectButton: Button? = null
    private var lastStreamUiKey = ""

    // ---- atualização automática ---------------------------------
    private enum class UpdateUi {
        IDLE, CHECKING, AVAILABLE, DOWNLOADING, READY, UP_TO_DATE, ERROR
    }

    /** Ligada por padrão; a escolha fica guardada nas preferências. */
    private var autoUpdate = true
    private var updateUi = UpdateUi.IDLE
    private var updateInfo: UpdateChecker.ReleaseInfo? = null
    private var updateFile: File? = null
    private var updateErrorText = ""
    private var updateDownloadedBytes = 0L
    private var updateTotalBytes = 0L
    /** Conferência ou instalação esperando a transmissão parar. */
    private var pendingUpdateCheck: Boolean? = null
    private var pendingUpdatePrompt = false
    private var pendingInstallAfterPermission = false
    private var updateDialog: AlertDialog? = null
    private val updateExecutor = Executors.newSingleThreadExecutor()
    private var updateStatusText: TextView? = null
    private var updateProgressBar: ProgressBar? = null
    private var updateCheckButton: Button? = null
    private var updateActionButton: Button? = null

    private val bg = Color.parseColor("#171310")
    private val surface = Color.parseColor("#241D17")
    private val border = Color.parseColor("#3A2F24")
    private val textMain = Color.parseColor("#F5EBDD")
    private val textMuted = Color.parseColor("#B8A88F")
    private val amber = Color.parseColor("#F2A93B")
    private val amberDark = Color.parseColor("#2A1D08")
    private val red = Color.parseColor("#E5484D")
    private val green = Color.parseColor("#46A758")

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        if (Build.VERSION.SDK_INT >= 30) {
            window.setDecorFitsSystemWindows(false)
        }
        val prefs = getSharedPreferences("toma-camera", MODE_PRIVATE)
        quality1080 = prefs.getBoolean("quality1080", false)
        fps = prefs.getInt("fps", Protocol.FPS).takeIf { it in Protocol.FPS_OPTIONS } ?: Protocol.FPS
        vertical = prefs.getBoolean("vertical", false)
        bitrateFixed = prefs.getBoolean("bitrateFixed", false)
        bitrateKbps = prefs.getInt("bitrateKbps", 0)
        lensKey = prefs.getString("lensKey", null)
        lenses = CameraLenses.list(this)
        if (lensKey == null && prefs.getBoolean("frontLens", false)) {
            // Escolha antiga, só traseira ou frontal: migra para a frontal.
            lensKey = lenses.firstOrNull { it.isFront }?.key
        }
        lensKey = CameraLenses.resolve(lenses, lensKey)?.key
        keepPairing = prefs.getBoolean("keepPairing", false)
        autoUpdate = prefs.getBoolean("autoUpdate", true)
        if (keepPairing) pairingLabel = prefs.getString("pairedName", "") ?: ""
        root.setBackgroundColor(bg)
        root.setOnApplyWindowInsetsListener { view, insets ->
            val top = if (Build.VERSION.SDK_INT >= 30) {
                insets.getInsets(android.view.WindowInsets.Type.systemBars()).top
            } else {
                @Suppress("DEPRECATION") insets.systemWindowInsetTop
            }
            val bottom = if (Build.VERSION.SDK_INT >= 30) {
                insets.getInsets(android.view.WindowInsets.Type.systemBars()).bottom
            } else {
                @Suppress("DEPRECATION") insets.systemWindowInsetBottom
            }
            view.setPadding(0, top, 0, bottom)
            insets
        }
        setContentView(root)

        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                when (screen) {
                    Screen.SCAN -> showHome()
                    Screen.STREAM -> showHome()
                    Screen.HOME -> finish()
                }
            }
        })

        StreamService.listener = { runOnUiThread { onStreamStateChanged() } }
        showHome()
        // Link de pareamento novo manda; sem ele, o guardado só
        // reconecta se o usuário ligou Manter pareamento.
        if (!handleDeepLink()) maybeAutoReconnect()
        // Atualização automática confere ao abrir, mas nunca no
        // meio de uma transmissão: transmitindo, espera parar.
        if (autoUpdate) startUpdateCheck(manual = false)
    }

    override fun onResume() {
        super.onResume()
        // Voltou dos ajustes do Android liberando a instalação:
        // retoma de onde parou, se não estiver transmitindo.
        if (pendingInstallAfterPermission && UpdateChecker.canInstall(this)) {
            pendingInstallAfterPermission = false
            if (!isStreamingActive()) launchInstall()
            else pendingUpdatePrompt = true
        } else if (pendingUpdatePrompt && screen == Screen.HOME &&
            !isStreamingActive()
        ) {
            maybePromptInstall()
        }
    }

    override fun onDestroy() {
        if (StreamService.listener != null) StreamService.listener = null
        scanExecutor.shutdownNow()
        updateDialog?.dismiss()
        updateExecutor.shutdown()
        super.onDestroy()
    }

    private fun handleDeepLink(): Boolean {
        val data = intent?.dataString ?: return false
        val pairing = Protocol.parsePayload(data) ?: return false
        withCameraPermission { startStreaming(pairing.host, pairing.port, pairing.code) }
        return true
    }

    // ---- manter pareamento ---------------------------------------
    // Ligado: host, porta, código e identificação do PC ficam nas
    // preferências privadas (allowBackup=false) e abrir o app com
    // a permissão de câmera já concedida reconecta sem QR novo,
    // caindo na tela de transmissão, com estado e botão Parar.
    // Desligado: comportamento de sempre e nenhum código guardado.
    // O código nunca vai para log nem para a tela.

    private fun savedPairing(): Protocol.Pairing? {
        if (!keepPairing) return null
        val prefs = getSharedPreferences("toma-camera", MODE_PRIVATE)
        val host = prefs.getString("pairedHost", null) ?: return null
        val code = prefs.getString("pairedCode", null) ?: return null
        val port = prefs.getInt("pairedPort", Protocol.PORT)
        if (!Protocol.validIpv4(host) || !Protocol.validCode(code) ||
            port !in 1..65535
        ) {
            clearSavedPairing()
            return null
        }
        return Protocol.Pairing(host, port, code)
    }

    private fun savePairing(pairing: Protocol.Pairing) {
        getSharedPreferences("toma-camera", MODE_PRIVATE).edit()
            .putString("pairedHost", pairing.host)
            .putInt("pairedPort", pairing.port)
            .putString("pairedCode", pairing.code)
            .putString("pairedName", pairing.host)
            .apply()
    }

    /** Apaga o pareamento guardado; o endereço digitado só sai no Esquecer. */
    private fun clearSavedPairing(alsoHost: Boolean = false) {
        val edit = getSharedPreferences("toma-camera", MODE_PRIVATE).edit()
            .remove("pairedHost")
            .remove("pairedPort")
            .remove("pairedCode")
            .remove("pairedName")
        if (alsoHost) edit.remove("host")
        edit.apply()
    }

    private fun setKeepPairing(enabled: Boolean) {
        keepPairing = enabled
        getSharedPreferences("toma-camera", MODE_PRIVATE).edit()
            .putBoolean("keepPairing", enabled).apply()
        if (enabled) {
            // Já pareado nesta abertura: guarda agora. Senão, o
            // próximo pareamento é que fica guardado.
            lastPairing?.let { savePairing(it) }
        } else {
            clearSavedPairing()
        }
        if (screen == Screen.HOME) showHome()
    }

    /** Esquecer: apaga o guardado, desliga a opção e para se estiver transmitindo. */
    private fun forgetPairing() {
        keepPairing = false
        getSharedPreferences("toma-camera", MODE_PRIVATE).edit()
            .putBoolean("keepPairing", false).apply()
        clearSavedPairing(alsoHost = true)
        lastPairing = null
        pairingLabel = ""
        val active = StreamService.state != StreamService.State.IDLE &&
            StreamService.state != StreamService.State.REFUSED
        if (active) StreamService.action(this, StreamService.ACTION_STOP)
        Toast.makeText(this, R.string.pairing_forgotten, Toast.LENGTH_LONG).show()
        showHome()
    }

    /**
     * Reconexão ao abrir: só com a opção ligada pelo usuário,
     * pareamento guardado válido e permissão de câmera já
     * concedida. Sem permissão, não pede nada nem liga a câmera:
     * fica na tela inicial, como sempre.
     */
    private fun maybeAutoReconnect() {
        val saved = savedPairing() ?: return
        val active = StreamService.state != StreamService.State.IDLE &&
            StreamService.state != StreamService.State.REFUSED
        if (active) return
        if (ContextCompat.checkSelfPermission(this, Manifest.permission.CAMERA)
            != PackageManager.PERMISSION_GRANTED
        ) return
        startStreaming(saved.host, saved.port, saved.code)
    }

    // ---- botão Reconectar ----------------------------------------
    // Na tela inicial, antes de conectar: com pareamento
    // guardado e serviço parado, o cartão do computador já
    // pareado fica no topo, acima do QR e do manual, com
    // Reconectar sem QR novo nem código digitado. Sem
    // pareamento guardado o cartão não aparece e o fluxo de
    // parear é o de sempre. Também visível sem transmissão
    // boa: desconectado (IDLE, depois
    // de parar, do limite de segundo plano ou de queda longa),
    // conectando, reconectando e parado com o controle fechado.
    // Transmitindo bem não aparece; recusado também não, porque
    // o código velho já foi apagado e reconectar só recusaria de
    // novo; desligado pelo PC com o controle aberto também não,
    // porque quem religa é o PC pelo START, sem brigar com ele.
    // Sem pareamento guardado nem da última sessão, não há para
    // onde reconectar: fica o QR ou o manual, como sempre.

    /** Última sessão desta abertura, ou o guardado com Manter pareamento. */
    private fun reconnectPairing(): Protocol.Pairing? = lastPairing ?: savedPairing()

    private fun canShowReconnect(): Boolean {
        if (reconnectPairing() == null) return false
        return when (StreamService.state) {
            StreamService.State.IDLE,
            StreamService.State.CONNECTING,
            StreamService.State.RECONNECTING -> true
            StreamService.State.STOPPED_BY_PC ->
                !StreamService.controlConnectedActive
            StreamService.State.STREAMING,
            StreamService.State.REFUSED -> false
        }
    }

    /**
     * Reconecta com o pareamento conhecido, sem QR novo nem
     * digitar o código de novo. Serviço parado: start novo.
     * Serviço vivo reconectando ou parado por queda: o start com
     * o mesmo pareamento reinicia a sessão, zera os relógios de
     * carência e acorda o envio; se ele estava dormindo no
     * backoff curto, a tentativa sai no fim desse sono. O
     * código nunca vai para a tela nem para log.
     */
    private fun reconnectNow() {
        if (!canShowReconnect()) return
        val pairing = reconnectPairing() ?: return
        withCameraPermission {
            // A permissão pode ter demorado e a transmissão pode
            // ter voltado sozinha: não reinicia o que já está bom.
            if (canShowReconnect()) {
                startStreaming(pairing.host, pairing.port, pairing.code)
            }
        }
    }

    private fun keepPairingSection(): LinearLayout {
        val card = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = rounded(surface, border, 16)
            setPadding(dp(18), dp(14), dp(18), dp(16))
        }
        val toggle = Switch(this).apply {
            text = getString(R.string.keep_pairing)
            textSize = 17f
            setTextColor(textMain)
            typeface = Typeface.create(Typeface.DEFAULT, Typeface.BOLD)
            minHeight = dp(48)
            isChecked = keepPairing
            thumbTintList = ColorStateList(
                arrayOf(
                    intArrayOf(android.R.attr.state_checked), intArrayOf()
                ),
                intArrayOf(amber, textMuted)
            )
            trackTintList = ColorStateList(
                arrayOf(
                    intArrayOf(android.R.attr.state_checked), intArrayOf()
                ),
                intArrayOf(Color.parseColor("#7A5518"), border)
            )
            setOnCheckedChangeListener { _, checked ->
                if (checked != keepPairing) setKeepPairing(checked)
            }
        }
        card.addView(toggle, matchWrap())
        card.addView(spacer(6))
        card.addView(label(getString(R.string.keep_pairing_hint), 14f, textMuted))
        val saved = savedPairing()
        if (saved != null) {
            card.addView(spacer(10))
            card.addView(
                label(getString(R.string.saved_device, saved.host), 15f, textMain, bold = true)
            )
            card.addView(spacer(12))
            card.addView(
                ghostButton(getString(R.string.forget_device)) { forgetPairing() }
                    .apply { setTextColor(red) },
                matchWrap()
            )
        } else if (keepPairing) {
            card.addView(spacer(10))
            card.addView(label(getString(R.string.keep_pairing_pending), 14f, textMuted))
        }
        return card
    }

    private fun onStreamStateChanged() {
        when (StreamService.state) {
            StreamService.State.REFUSED -> {
                // Código recusado é código velho: o guardado sai
                // para não reconectar recusando a cada abertura. A
                // opção continua ligada e o próximo pareamento
                // guarda o código novo.
                val hadSaved = getSharedPreferences("toma-camera", MODE_PRIVATE)
                    .contains("pairedCode")
                clearSavedPairing()
                lastPairing = null
                if (screen == Screen.STREAM || (hadSaved && screen == Screen.HOME)) {
                    showHome()
                }
                // Sem código válido não há Reconectar: o cartão
                // some mesmo sem remontar a tela inicial.
                updateHomeCard()
                Toast.makeText(this, R.string.pairing_refused, Toast.LENGTH_LONG).show()
                runPendingUpdate()
            }
            StreamService.State.IDLE -> {
                if (screen == Screen.STREAM) showHome()
                // Desconectado com pareamento conhecido: o cartão
                // fica, agora com Reconectar, em vez de sumir e
                // obrigar QR ou código digitado de novo.
                updateHomeCard()
                // Transmissão parou: atualização que esperava entra agora.
                runPendingUpdate()
            }
            else -> {
                updateHomeCard()
                if (screen == Screen.STREAM && streamUiKey() != lastStreamUiKey) {
                    // Estado ou conexão mudou: remonta para mostrar
                    // ou esconder o aviso de desligado pelo PC.
                    showStream()
                    return
                }
                statusText?.text = statusLabel()
                fpsText?.text = getString(
                    R.string.fps_label, StreamService.fps, StreamService.resolutionLabel, StreamService.sentFrames, StreamService.droppedFrames
                )
                val bitmap = StreamService.previewBitmap
                if (bitmap != null) {
                    previewImage?.setImageBitmap(bitmap)
                } else {
                    previewImage?.setImageBitmap(null)
                }
            }
        }
    }

    private fun streamUiKey(): String =
        "${StreamService.state}|${StreamService.controlConnectedActive}|" +
            "$lensKey|$vertical|$quality1080|$fps|$bitrateFixed|${effectiveFixedBitrateKbps()}"

    /**
     * Cartão da tela inicial por estado, atualizado no lugar
     * para não apagar o que foi digitado no manual. Reconectar
     * só sem transmissão boa; Voltar à prévia e Parar só com
     * serviço vivo. Sem pareamento e sem serviço, o cartão some.
     */
    private fun updateHomeCard() {
        val card = homeStreamingCard ?: return
        val state = StreamService.state
        val active = state != StreamService.State.IDLE &&
            state != StreamService.State.REFUSED
        val showReconnect = canShowReconnect()
        card.visibility = if (active || showReconnect) View.VISIBLE else View.GONE
        if (card.visibility != View.VISIBLE) return
        val pairing = reconnectPairing()
        val host = pairing?.host ?: pairingLabel
        // Antes de conectar, com pareamento guardado: o
        // cartão anuncia o computador já pareado em vez de
        // um desconectado vermelho, é o caminho de volta
        // sem QR nem código logo na abertura da tela.
        val savedBeforeConnect = state == StreamService.State.IDLE &&
            showReconnect && savedPairing() != null
        val (title, titleColor) = when {
            savedBeforeConnect ->
                getString(R.string.reconnect_saved_title) to amber
            else -> when (state) {
                StreamService.State.STREAMING ->
                    getString(R.string.streaming) to green
                StreamService.State.CONNECTING ->
                    getString(R.string.connecting, host) to amber
                StreamService.State.RECONNECTING ->
                    getString(R.string.reconnecting) to amber
                StreamService.State.STOPPED_BY_PC ->
                    getString(R.string.stopped_by_pc) to textMuted
                StreamService.State.IDLE, StreamService.State.REFUSED ->
                    getString(R.string.disconnected) to red
            }
        }
        homeCardTitle?.text = "●  $title"
        homeCardTitle?.setTextColor(titleColor)
        card.background = rounded(surface, titleColor, 16)
        homeCardText?.text = when {
            state == StreamService.State.STREAMING ->
                getString(R.string.streaming_card)
            state == StreamService.State.STOPPED_BY_PC &&
                StreamService.controlConnectedActive ->
                getString(R.string.stopped_by_pc_hint)
            showReconnect -> getString(R.string.reconnect_hint, host)
            else -> getString(R.string.stopped_by_pc_hint)
        }
        homeCardButtons?.visibility = if (active) View.VISIBLE else View.GONE
        homeReconnectButton?.visibility =
            if (showReconnect) View.VISIBLE else View.GONE
    }

    private fun statusLabel(): String = when (StreamService.state) {
        StreamService.State.CONNECTING -> getString(R.string.connecting, pairingLabel)
        StreamService.State.STREAMING -> when {
            StreamService.fixedBitrateWarning ->
                getString(R.string.bitrate_fixed_warning)
            StreamService.weakNetwork -> getString(R.string.weak_network)
            StreamService.fpsNotLocked && StreamService.fps in 1 until fps ->
                getString(R.string.fps_not_locked, StreamService.fps)
            StreamService.fps == 0 && StreamService.lastError.isNotEmpty() ->
                getString(R.string.streaming) + " (${StreamService.lastError})"
            else -> getString(R.string.streaming)
        }
        StreamService.State.RECONNECTING ->
            getString(R.string.reconnecting) +
                if (StreamService.lastError.isNotEmpty()) " (${StreamService.lastError})" else ""
        StreamService.State.STOPPED_BY_PC -> getString(R.string.stopped_by_pc)
        StreamService.State.REFUSED -> getString(R.string.pairing_refused)
        StreamService.State.IDLE -> getString(R.string.disconnected)
    }

    // ---- peças de interface -------------------------------------

    private fun dp(value: Int): Int = (value * resources.displayMetrics.density).toInt()

    private fun rounded(fill: Int, stroke: Int? = null, radius: Int = 16): GradientDrawable =
        GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = dp(radius).toFloat()
            setColor(fill)
            if (stroke != null) setStroke(dp(1), stroke)
        }

    private fun label(text: String, size: Float, color: Int, bold: Boolean = false): TextView =
        TextView(this).apply {
            this.text = text
            textSize = size
            setTextColor(color)
            if (bold) typeface = Typeface.create(Typeface.DEFAULT, Typeface.BOLD)
            setLineSpacing(0f, 1.15f)
        }

    private fun primaryButton(text: String, onClick: () -> Unit): Button =
        Button(this).apply {
            this.text = text
            textSize = 17f
            isAllCaps = false
            setTextColor(amberDark)
            typeface = Typeface.create(Typeface.DEFAULT, Typeface.BOLD)
            background = rounded(amber, radius = 14)
            minHeight = dp(56)
            setOnClickListener { onClick() }
        }

    private fun ghostButton(text: String, onClick: () -> Unit): Button =
        Button(this).apply {
            this.text = text
            textSize = 16f
            isAllCaps = false
            setTextColor(textMain)
            background = rounded(surface, border, 14)
            minHeight = dp(52)
            setOnClickListener { onClick() }
        }

    private fun chip(text: String, selected: Boolean, onClick: () -> Unit): Button =
        Button(this).apply {
            this.text = text
            textSize = 15f
            isAllCaps = false
            setTextColor(if (selected) amberDark else textMuted)
            if (selected) typeface = Typeface.create(Typeface.DEFAULT, Typeface.BOLD)
            background = if (selected) rounded(amber, radius = 999)
            else rounded(surface, border, 999)
            minHeight = dp(48)
            setPadding(dp(18), 0, dp(18), 0)
            setOnClickListener { onClick() }
        }

    private fun field(labelText: String, hint: String, inputType: Int): Pair<LinearLayout, EditText> {
        val box = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        box.addView(label(labelText, 14f, textMuted, bold = true))
        val edit = EditText(this).apply {
            this.hint = hint
            setHintTextColor(Color.parseColor("#6E5F4C"))
            setTextColor(textMain)
            textSize = 18f
            background = rounded(surface, border, 12)
            setPadding(dp(16), dp(14), dp(16), dp(14))
            this.inputType = inputType
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT
            ).apply { topMargin = dp(6) }
        }
        box.addView(edit)
        return box to edit
    }

    private fun column(padding: Int = 24): LinearLayout = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(dp(padding), dp(padding), dp(padding), dp(padding))
    }

    private fun spacer(height: Int): View = View(this).apply {
        layoutParams = LinearLayout.LayoutParams(1, dp(height))
    }

    private fun matchWrap(top: Int = 0): LinearLayout.LayoutParams =
        LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT
        ).apply { topMargin = dp(top) }

    // ---- tela de pareamento -------------------------------------

    private fun showHome() {
        screen = Screen.HOME
        stopScanCamera()
        lenses = CameraLenses.list(this)
        lensKey = CameraLenses.resolve(lenses, lensKey)?.key
        val prefs = getSharedPreferences("toma-camera", MODE_PRIVATE)
        val content = column()
        content.addView(label(getString(R.string.app_name), 30f, textMain, bold = true))
        content.addView(spacer(6))
        content.addView(label(getString(R.string.tagline), 16f, textMuted))
        content.addView(spacer(20))

        val streaming = StreamService.state != StreamService.State.IDLE &&
            StreamService.state != StreamService.State.REFUSED
        val card = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = rounded(surface, green, 16)
            setPadding(dp(18), dp(16), dp(18), dp(16))
            visibility = if (streaming || canShowReconnect()) {
                View.VISIBLE
            } else {
                View.GONE
            }
        }
        val cardTitle = label("●  " + getString(R.string.streaming), 17f, green, bold = true)
        homeCardTitle = cardTitle
        card.addView(cardTitle)
        card.addView(spacer(4))
        val cardText = label(getString(R.string.streaming_card), 15f, textMuted)
        homeCardText = cardText
        card.addView(cardText)
        card.addView(spacer(12))
        val cardButtons = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        cardButtons.addView(
            primaryButton(getString(R.string.back_to_preview)) { showStream() },
            LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        )
        cardButtons.addView(View(this), LinearLayout.LayoutParams(dp(10), 1))
        cardButtons.addView(
            ghostButton(getString(R.string.stop)) {
                StreamService.action(this, StreamService.ACTION_STOP)
            },
            LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        )
        card.addView(cardButtons)
        homeCardButtons = cardButtons
        val reconnectButton = primaryButton(getString(R.string.reconnect)) {
            reconnectNow()
        }
        homeReconnectButton = reconnectButton
        card.addView(reconnectButton, matchWrap(top = 12))
        homeStreamingCard = card
        content.addView(card, matchWrap())
        updateHomeCard()
        if (card.visibility == View.VISIBLE) content.addView(spacer(20))

        content.addView(
            primaryButton(getString(R.string.scan_qr)) {
                withCameraPermission { showScan() }
            }, matchWrap()
        )
        content.addView(spacer(10))
        content.addView(label(getString(R.string.scan_hint), 15f, textMuted))
        content.addView(spacer(22))
        content.addView(
            label(getString(R.string.or_manual), 14f, textMuted, bold = true).apply {
                gravity = Gravity.CENTER
            }
        )
        content.addView(spacer(14))

        val (hostBox, hostField) = field(
            getString(R.string.host_label), getString(R.string.host_hint),
            InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
        )
        hostField.setText(prefs.getString("host", ""))
        content.addView(hostBox)
        content.addView(spacer(14))
        val (codeBox, codeField) = field(
            getString(R.string.code_label), getString(R.string.code_hint),
            InputType.TYPE_CLASS_NUMBER
        )
        content.addView(codeBox)
        content.addView(spacer(18))
        content.addView(keepPairingSection(), matchWrap())
        content.addView(spacer(18))

        content.addView(settingsSection())
        content.addView(spacer(18))
        content.addView(updateSection(), matchWrap())
        content.addView(spacer(22))

        content.addView(primaryButton(getString(R.string.connect)) {
            val host = hostField.text.toString().trim()
            val code = codeField.text.toString().trim()
            when {
                !Protocol.validIpv4(host) ->
                    Toast.makeText(this, R.string.invalid_host, Toast.LENGTH_LONG).show()
                !Protocol.validCode(code) ->
                    Toast.makeText(this, R.string.invalid_code, Toast.LENGTH_LONG).show()
                else -> withCameraPermission {
                    prefs.edit().putString("host", host).apply()
                    startStreaming(host, Protocol.PORT, code)
                }
            }
        }, matchWrap())
        content.addView(spacer(14))
        content.addView(label(getString(R.string.same_wifi), 14f, textMuted))
        content.addView(spacer(26))
        content.addView(
            label(
                getString(R.string.version, BuildConfig.VERSION_NAME), 13f,
                Color.parseColor("#6E5F4C")
            ).apply { gravity = Gravity.CENTER }
        )

        val scroll = ScrollView(this).apply {
            setBackgroundColor(bg)
            addView(content)
            isFillViewport = true
        }
        root.removeAllViews()
        root.addView(scroll, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT
        ))
        if (pendingUpdatePrompt && !isStreamingActive()) {
            root.post { maybePromptInstall() }
        }
    }

    private fun saveChoices() {
        getSharedPreferences("toma-camera", MODE_PRIVATE).edit()
            .putBoolean("quality1080", quality1080)
            .putInt("fps", fps)
            .putBoolean("vertical", vertical)
            .putBoolean("bitrateFixed", bitrateFixed)
            .putInt("bitrateKbps", bitrateKbps)
            .putString("lensKey", lensKey)
            .putBoolean("frontLens", selectedLens()?.isFront == true)
            .apply()
    }

    private fun selectedLens(): LensOption? = CameraLenses.resolve(lenses, lensKey)

    /** Fixo vigente: guardado, ou padrão 6 Mbps em 720p e 12 em 1080p. */
    private fun effectiveFixedBitrateKbps(): Int =
        if (bitrateKbps in Protocol.FIXED_BITRATE_OPTIONS_KBPS) bitrateKbps
        else Protocol.defaultFixedBitrateKbps(quality1080)

    private fun currentSettings(): CaptureSettings = CaptureSettings(
        lensKey, vertical, quality1080, bitrateFixed, effectiveFixedBitrateKbps(), fps
    )

    /** Nome da lente pelo que o aparelho expõe: tipo e focal em mm. */
    private fun lensLabel(lens: LensOption): String {
        val base = getString(
            when (lens.kind) {
                LensKind.MAIN -> R.string.lens_main
                LensKind.ULTRAWIDE -> R.string.lens_ultrawide
                LensKind.TELE -> R.string.lens_tele
                LensKind.BACK -> R.string.lens_back
                LensKind.EXTERNAL -> R.string.lens_external
                LensKind.FRONT -> R.string.lens_front
            }
        )
        val focal = lens.focalMm ?: return base
        return base + " · " + String.format(Locale.getDefault(), "%.1f", focal) + " mm"
    }

    /**
     * Aplica a escolha guardada. Transmitindo, o serviço
     * reinicia encoder e sessão e reconecta com o mesmo código;
     * desligado pelo PC, a escolha vale no próximo START.
     */
    private fun applyChoice(rebuild: () -> Unit) {
        saveChoices()
        val active = StreamService.state != StreamService.State.IDLE &&
            StreamService.state != StreamService.State.REFUSED
        if (active) StreamService.configure(this, currentSettings())
        rebuild()
    }

    /**
     * Troca só de bitrate: o serviço aplica no encoder na hora
     * e avisa o PC pelo controle, sem reparear nem reconectar.
     */
    private fun applyBitrateChoice(rebuild: () -> Unit) = applyChoice(rebuild)

    /** Chips que quebram em linhas conforme a largura da tela. */
    private fun flowRow(chips: List<Button>, insetDp: Int = 48): LinearLayout {
        val container = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        val available = resources.displayMetrics.widthPixels - dp(insetDp)
        var row = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        var rowWidth = 0
        fun newRow() {
            if (row.childCount > 0) {
                container.addView(row)
                container.addView(spacer(8))
            }
            row = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
            rowWidth = 0
        }
        for (chipView in chips) {
            val estimated = dp(40) + (chipView.text.length * dp(8))
            if (rowWidth > 0 && rowWidth + dp(10) + estimated > available) newRow()
            if (row.childCount > 0) {
                row.addView(View(this), LinearLayout.LayoutParams(dp(10), 1))
                rowWidth += dp(10)
            }
            row.addView(chipView)
            rowWidth += estimated
        }
        if (row.childCount > 0) container.addView(row)
        return container
    }

    /** Lente, formato, qualidade e bitrate, na tela inicial e na transmissão. */
    private fun settingsSection(rebuild: () -> Unit = { showHome() }, insetDp: Int = 48): LinearLayout {
        val box = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        if (lenses.isNotEmpty()) {
            box.addView(label(getString(R.string.lens), 14f, textMuted, bold = true))
            box.addView(spacer(8))
            box.addView(flowRow(lenses.map { lens ->
                chip(lensLabel(lens), lens.key == lensKey) {
                    lensKey = lens.key
                    applyChoice(rebuild)
                }
            }, insetDp))
            box.addView(spacer(16))
        }
        box.addView(label(getString(R.string.format), 14f, textMuted, bold = true))
        box.addView(spacer(8))
        val formatRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        formatRow.addView(chip(getString(R.string.format_horizontal), !vertical) {
            vertical = false; applyChoice(rebuild)
        })
        formatRow.addView(View(this), LinearLayout.LayoutParams(dp(10), 1))
        formatRow.addView(chip(getString(R.string.format_vertical), vertical) {
            vertical = true; applyChoice(rebuild)
        })
        box.addView(formatRow)
        box.addView(spacer(16))
        box.addView(label(getString(R.string.quality), 14f, textMuted, bold = true))
        box.addView(spacer(8))
        val qualityRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        qualityRow.addView(chip(getString(R.string.quality_720), !quality1080) {
            quality1080 = false; applyChoice(rebuild)
        })
        qualityRow.addView(View(this), LinearLayout.LayoutParams(dp(10), 1))
        qualityRow.addView(chip(getString(R.string.quality_1080), quality1080) {
            quality1080 = true; applyChoice(rebuild)
        })
        box.addView(qualityRow)
        box.addView(spacer(16))
        box.addView(label(getString(R.string.frame_rate), 14f, textMuted, bold = true))
        box.addView(spacer(8))
        val fpsRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        fpsRow.addView(chip(getString(R.string.fps_24), fps == 24) {
            fps = 24; applyChoice(rebuild)
        })
        fpsRow.addView(View(this), LinearLayout.LayoutParams(dp(10), 1))
        fpsRow.addView(chip(getString(R.string.fps_30), fps == 30) {
            fps = 30; applyChoice(rebuild)
        })
        box.addView(fpsRow)
        box.addView(spacer(16))
        box.addView(label(getString(R.string.bitrate), 14f, textMuted, bold = true))
        box.addView(spacer(8))
        val bitrateRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        bitrateRow.addView(chip(getString(R.string.bitrate_adaptive), !bitrateFixed) {
            bitrateFixed = false; applyBitrateChoice(rebuild)
        })
        bitrateRow.addView(View(this), LinearLayout.LayoutParams(dp(10), 1))
        bitrateRow.addView(chip(getString(R.string.bitrate_fixed), bitrateFixed) {
            bitrateFixed = true
            if (bitrateKbps !in Protocol.FIXED_BITRATE_OPTIONS_KBPS) {
                bitrateKbps = effectiveFixedBitrateKbps()
            }
            applyBitrateChoice(rebuild)
        })
        box.addView(bitrateRow)
        if (bitrateFixed) {
            box.addView(spacer(8))
            box.addView(flowRow(
                Protocol.FIXED_BITRATE_OPTIONS_KBPS.map { kbps ->
                    chip(
                        getString(R.string.bitrate_mbps, kbps / 1000),
                        kbps == effectiveFixedBitrateKbps()
                    ) {
                        bitrateFixed = true
                        bitrateKbps = kbps
                        applyBitrateChoice(rebuild)
                    }
                }, insetDp
            ))
            box.addView(spacer(8))
            box.addView(label(getString(R.string.bitrate_fixed_hint), 14f, textMuted))
        }
        return box
    }

    // ---- leitura do QR ------------------------------------------

    private fun showScan() {
        screen = Screen.SCAN
        val frame = FrameLayout(this).apply { setBackgroundColor(Color.BLACK) }
        val preview = PreviewView(this)
        frame.addView(preview, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT
        ))
        val overlay = column(20).apply { gravity = Gravity.CENTER_HORIZONTAL }
        overlay.addView(
            label(getString(R.string.scanning), 18f, textMain, bold = true).apply {
                gravity = Gravity.CENTER
                background = rounded(Color.parseColor("#CC241D17"), border, 999)
                setPadding(dp(20), dp(12), dp(20), dp(12))
            }
        )
        overlay.addView(View(this), LinearLayout.LayoutParams(1, 0, 1f))
        overlay.addView(ghostButton(getString(R.string.cancel)) { showHome() }, matchWrap())
        frame.addView(overlay, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT
        ))
        root.removeAllViews()
        root.addView(frame, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT
        ))
        startScanCamera(preview)
    }

    private var lastScanAt = 0L
    private var scanFound = false

    private fun startScanCamera(preview: PreviewView) {
        scanFound = false
        if (scanExecutor.isShutdown) scanExecutor = Executors.newSingleThreadExecutor()
        val future = ProcessCameraProvider.getInstance(this)
        future.addListener({
            if (screen != Screen.SCAN) return@addListener
            try {
                val provider = future.get()
                val previewUseCase = androidx.camera.core.Preview.Builder().build()
                previewUseCase.setSurfaceProvider(preview.surfaceProvider)
                val analysis = ImageAnalysis.Builder()
                    .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                    .build()
                analysis.setAnalyzer(scanExecutor) { image ->
                    try {
                        val now = System.currentTimeMillis()
                        if (!scanFound && now - lastScanAt >= 150) {
                            lastScanAt = now
                            decodeQr(image)?.let { pairing ->
                                scanFound = true
                                runOnUiThread {
                                    startStreaming(pairing.host, pairing.port, pairing.code)
                                }
                            }
                        }
                    } catch (_: Exception) {
                    } finally {
                        image.close()
                    }
                }
                provider.unbindAll()
                provider.bindToLifecycle(
                    this, CameraSelector.DEFAULT_BACK_CAMERA, previewUseCase, analysis
                )
            } catch (_: Exception) {
            }
        }, ContextCompat.getMainExecutor(this))
    }

    private fun stopScanCamera() {
        // O serviço usa Camera2 direto, então soltar o CameraX do
        // QR nunca derruba a transmissão e libera a câmera.
        try {
            val future = ProcessCameraProvider.getInstance(this)
            if (future.isDone) future.get().unbindAll()
        } catch (_: Exception) {
        }
    }

    private fun decodeQr(image: androidx.camera.core.ImageProxy): Protocol.Pairing? {
        val plane = image.planes[0]
        val width = image.width
        val height = image.height
        val data = ByteArray(width * height)
        val buffer = plane.buffer
        if (plane.rowStride == width) {
            buffer.position(0)
            buffer.get(data, 0, minOf(data.size, buffer.remaining()))
        } else {
            for (row in 0 until height) {
                buffer.position(row * plane.rowStride)
                buffer.get(data, row * width, width)
            }
        }
        val source = PlanarYUVLuminanceSource(data, width, height, 0, 0, width, height, false)
        val bitmap = BinaryBitmap(HybridBinarizer(source))
        val reader = MultiFormatReader()
        reader.setHints(
            mapOf(
                DecodeHintType.POSSIBLE_FORMATS to listOf(BarcodeFormat.QR_CODE),
                DecodeHintType.TRY_HARDER to true
            )
        )
        val text = try {
            reader.decode(bitmap).text
        } catch (_: Exception) {
            return null
        }
        return Protocol.parsePayload(text)
    }

    // ---- transmissão --------------------------------------------

    private fun startStreaming(host: String, port: Int, code: String) {
        // Nada de atualização por cima da transmissão: o aviso
        // volta quando ela parar.
        if (updateDialog?.isShowing == true) {
            updateDialog?.dismiss()
            pendingUpdatePrompt = updateUi == UpdateUi.READY
        }
        lastPairing = Protocol.Pairing(host, port, code)
        pairingLabel = host
        if (keepPairing) savePairing(lastPairing!!) else clearSavedPairing()
        getSharedPreferences("toma-camera", MODE_PRIVATE).edit()
            .putString("host", host).apply()
        saveChoices()
        stopScanCamera()
        StreamService.start(this, host, port, code, currentSettings())
        showStream()
    }

    private fun showStream() {
        screen = Screen.STREAM
        lastStreamUiKey = streamUiKey()
        val stopped = StreamService.state == StreamService.State.STOPPED_BY_PC
        val frame = FrameLayout(this).apply { setBackgroundColor(Color.BLACK) }
        val image = ImageView(this).apply {
            scaleType = ImageView.ScaleType.FIT_CENTER
            if (!stopped) StreamService.previewBitmap?.let { setImageBitmap(it) }
        }
        previewImage = image
        frame.addView(image, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT
        ))
        val overlay = column(20)
        val status = label(statusLabel(), 17f, textMain, bold = true).apply {
            gravity = Gravity.CENTER
            background = rounded(Color.parseColor("#CC241D17"), border, 999)
            setPadding(dp(20), dp(10), dp(20), dp(10))
        }
        statusText = status
        overlay.addView(status)
        val fps = label(
            getString(R.string.fps_label, StreamService.fps, StreamService.resolutionLabel, StreamService.sentFrames, StreamService.droppedFrames),
            14f, textMuted
        ).apply { gravity = Gravity.CENTER }
        fpsText = fps
        overlay.addView(spacer(8))
        overlay.addView(fps)
        if (stopped) {
            val hint = label(getString(R.string.stopped_by_pc_hint), 16f, textMain).apply {
                gravity = Gravity.CENTER
                background = rounded(Color.parseColor("#CC241D17"), border, 16)
                setPadding(dp(20), dp(16), dp(20), dp(16))
            }
            overlay.addView(hint, matchWrap())
            overlay.addView(spacer(12))
        }
        if (canShowReconnect()) {
            // Desconectado, conectando, reconectando ou parado
            // por queda com o controle fechado: reconectar com
            // o pareamento conhecido, sem QR novo. Transmitindo
            // bem, ou desligado pelo PC com o controle aberto,
            // o botão não aparece. A troca de estado remonta
            // esta tela pelo streamUiKey, então ele entra e sai
            // junto com o estado.
            if (!stopped) overlay.addView(spacer(12))
            overlay.addView(
                primaryButton(getString(R.string.reconnect)) { reconnectNow() },
                matchWrap()
            )
            overlay.addView(spacer(12))
        }
        val panelCard = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = rounded(Color.parseColor("#CC241D17"), border, 16)
            setPadding(dp(16), dp(14), dp(16), dp(14))
        }
        panelCard.addView(settingsSection({ showStream() }, insetDp = 72))
        // Painel rola se a tela for baixa, controles sempre visíveis.
        val panelOuter = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.BOTTOM
            addView(panelCard, matchWrap())
        }
        val panelScroll = ScrollView(this).apply {
            isFillViewport = true
            addView(panelOuter, ViewGroup.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT
            ))
        }
        overlay.addView(panelScroll, LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f
        ))
        overlay.addView(spacer(12))
        val controls = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        val torch = ghostButton(getString(R.string.torch)) {
            StreamService.action(this, StreamService.ACTION_TORCH)
        }.apply {
            val hasFlash = selectedLens()?.hasFlash == true
            isEnabled = hasFlash && !stopped
            alpha = if (isEnabled) 1f else 0.4f
        }
        controls.addView(
            torch,
            LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        )
        controls.addView(View(this), LinearLayout.LayoutParams(dp(10), 1))
        controls.addView(
            ghostButton(getString(R.string.flip)) {
                if (lenses.isNotEmpty()) {
                    val current = selectedLens()
                    val next = lenses[(lenses.indexOf(current) + 1) % lenses.size]
                    lensKey = next.key
                    applyChoice { showStream() }
                }
            },
            LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        )
        controls.addView(View(this), LinearLayout.LayoutParams(dp(10), 1))
        controls.addView(
            Button(this).apply {
                text = getString(R.string.stop)
                textSize = 16f
                isAllCaps = false
                setTextColor(Color.WHITE)
                typeface = Typeface.create(Typeface.DEFAULT, Typeface.BOLD)
                background = rounded(red, radius = 14)
                minHeight = dp(52)
                setOnClickListener {
                    StreamService.action(this@MainActivity, StreamService.ACTION_STOP)
                }
            },
            LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        )
        overlay.addView(controls)
        frame.addView(overlay, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT
        ))
        root.removeAllViews()
        root.addView(frame, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT
        ))
    }

    // ---- atualização automática ---------------------------------
    // Ligada: ao abrir confere a última release do GitHub
    // (harleybong/Toma), baixa o Toma-Camera-*.zip ou .apk com
    // progresso no cartão e pede a confirmação de instalação do
    // sistema. Desligada: só pelo botão Verificar agora, e o
    // download espera o toque em Baixar e instalar. Transmitindo,
    // conferência, download e aviso esperam a transmissão parar.
    // Sem conta e sem telemetria: só a API pública do GitHub.

    private var pendingUpdateDownload = false

    private fun isStreamingActive(): Boolean =
        StreamService.state != StreamService.State.IDLE &&
            StreamService.state != StreamService.State.REFUSED

    private fun setAutoUpdate(enabled: Boolean) {
        autoUpdate = enabled
        getSharedPreferences("toma-camera", MODE_PRIVATE).edit()
            .putBoolean("autoUpdate", enabled).apply()
        if (enabled) {
            startUpdateCheck(manual = false)
        } else {
            if (pendingUpdateCheck == false) pendingUpdateCheck = null
            renderUpdateSection()
        }
    }

    private fun updateSection(): LinearLayout {
        val card = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = rounded(surface, border, 16)
            setPadding(dp(18), dp(14), dp(18), dp(16))
        }
        card.addView(label(getString(R.string.updates_title), 17f, textMain, bold = true))
        card.addView(spacer(8))
        val toggle = Switch(this).apply {
            text = getString(R.string.auto_update)
            textSize = 17f
            setTextColor(textMain)
            minHeight = dp(48)
            isChecked = autoUpdate
            thumbTintList = ColorStateList(
                arrayOf(intArrayOf(android.R.attr.state_checked), intArrayOf()),
                intArrayOf(amber, textMuted)
            )
            trackTintList = ColorStateList(
                arrayOf(intArrayOf(android.R.attr.state_checked), intArrayOf()),
                intArrayOf(Color.parseColor("#7A5518"), border)
            )
            setOnCheckedChangeListener { _, checked ->
                if (checked != autoUpdate) setAutoUpdate(checked)
            }
        }
        card.addView(toggle, matchWrap())
        card.addView(spacer(6))
        card.addView(label(getString(R.string.auto_update_hint), 14f, textMuted))
        val status = label("", 15f, textMain).apply { visibility = View.GONE }
        updateStatusText = status
        card.addView(spacer(10))
        card.addView(status, matchWrap())
        val progress = ProgressBar(
            this, null, android.R.attr.progressBarStyleHorizontal
        ).apply {
            max = 100
            visibility = View.GONE
            progressTintList = ColorStateList.valueOf(amber)
            progressBackgroundTintList = ColorStateList.valueOf(border)
        }
        updateProgressBar = progress
        card.addView(progress, matchWrap(top = 8))
        val action = primaryButton("") { onUpdateAction() }
            .apply { visibility = View.GONE }
        updateActionButton = action
        card.addView(action, matchWrap(top = 12))
        val check = ghostButton(getString(R.string.check_now)) {
            startUpdateCheck(manual = true)
        }
        updateCheckButton = check
        card.addView(check, matchWrap(top = 10))
        renderUpdateSection()
        return card
    }

    /** Atualiza o cartão no lugar, sem remontar a tela nem apagar o digitado. */
    private fun renderUpdateSection() {
        val status = updateStatusText ?: return
        val version = updateInfo?.version ?: ""
        val waiting = isStreamingActive() &&
            (pendingUpdateCheck != null || pendingUpdateDownload ||
                pendingUpdatePrompt || updateUi == UpdateUi.READY)
        val text = when {
            waiting && updateUi != UpdateUi.DOWNLOADING ->
                getString(R.string.update_waiting_stream)
            updateUi == UpdateUi.CHECKING -> getString(R.string.checking_update)
            updateUi == UpdateUi.AVAILABLE ->
                getString(R.string.update_available, version)
            updateUi == UpdateUi.DOWNLOADING ->
                if (updateTotalBytes > 0) {
                    getString(
                        R.string.downloading_update, version,
                        (updateDownloadedBytes * 100 / updateTotalBytes).toInt(),
                        formatMb(updateDownloadedBytes), formatMb(updateTotalBytes)
                    )
                } else {
                    getString(
                        R.string.downloading_update_unknown, version,
                        formatMb(updateDownloadedBytes)
                    )
                }
            updateUi == UpdateUi.READY -> getString(R.string.update_ready, version)
            updateUi == UpdateUi.UP_TO_DATE ->
                getString(R.string.update_up_to_date, BuildConfig.VERSION_NAME)
            updateUi == UpdateUi.ERROR ->
                getString(R.string.update_error, updateErrorText)
            else -> ""
        }
        status.text = text
        status.setTextColor(if (updateUi == UpdateUi.ERROR) red else textMain)
        status.visibility = if (text.isEmpty()) View.GONE else View.VISIBLE

        updateProgressBar?.let { bar ->
            bar.visibility =
                if (updateUi == UpdateUi.DOWNLOADING) View.VISIBLE else View.GONE
            if (updateTotalBytes > 0) {
                bar.isIndeterminate = false
                bar.progress =
                    (updateDownloadedBytes * 100 / updateTotalBytes).toInt()
            } else {
                bar.isIndeterminate = true
            }
        }
        val busy = updateUi == UpdateUi.CHECKING ||
            updateUi == UpdateUi.DOWNLOADING
        updateCheckButton?.let {
            it.isEnabled = !busy
            it.alpha = if (busy) 0.4f else 1f
        }
        updateActionButton?.let { button ->
            when (updateUi) {
                UpdateUi.AVAILABLE -> {
                    button.text = getString(R.string.download_and_install, version)
                    button.visibility = View.VISIBLE
                    button.isEnabled = true
                    button.alpha = 1f
                }
                UpdateUi.READY -> {
                    button.text = getString(R.string.install_update, version)
                    button.visibility = View.VISIBLE
                    button.isEnabled = !isStreamingActive()
                    button.alpha = if (button.isEnabled) 1f else 0.4f
                }
                UpdateUi.ERROR -> {
                    button.text = getString(R.string.retry)
                    button.visibility = View.VISIBLE
                    button.isEnabled = true
                    button.alpha = 1f
                }
                else -> button.visibility = View.GONE
            }
        }
    }

    private fun formatMb(bytes: Long): String =
        String.format(Locale.getDefault(), "%.1f MB", bytes / 1048576.0)

    private fun onUpdateAction() {
        when (updateUi) {
            UpdateUi.AVAILABLE -> startUpdateDownload()
            UpdateUi.READY -> launchInstall()
            UpdateUi.ERROR ->
                if (updateInfo != null && updateFile == null) startUpdateDownload()
                else startUpdateCheck(manual = true)
            else -> Unit
        }
    }

    private fun startUpdateCheck(manual: Boolean) {
        if (updateUi == UpdateUi.CHECKING ||
            updateUi == UpdateUi.DOWNLOADING
        ) return
        if (isStreamingActive()) {
            pendingUpdateCheck = manual
            renderUpdateSection()
            return
        }
        pendingUpdateCheck = null
        updateUi = UpdateUi.CHECKING
        renderUpdateSection()
        updateExecutor.execute {
            try {
                val info = UpdateChecker.fetchLatest(BuildConfig.VERSION_NAME)
                runOnUiThread {
                    if (isFinishing || isDestroyed) return@runOnUiThread
                    when {
                        info == null -> {
                            updateInfo = null
                            updateFile = null
                            updateUi = UpdateUi.UP_TO_DATE
                            renderUpdateSection()
                        }
                        isStreamingActive() -> {
                            // Começou a transmitir no meio da
                            // conferência: download espera parar.
                            updateInfo = info
                            updateUi = UpdateUi.AVAILABLE
                            pendingUpdateDownload = autoUpdate
                            renderUpdateSection()
                        }
                        autoUpdate -> {
                            updateInfo = info
                            startUpdateDownload()
                        }
                        else -> {
                            updateInfo = info
                            updateUi = UpdateUi.AVAILABLE
                            renderUpdateSection()
                        }
                    }
                }
            } catch (e: Exception) {
                runOnUiThread {
                    if (isFinishing || isDestroyed) return@runOnUiThread
                    updateUi = UpdateUi.ERROR
                    updateErrorText = updateErrorMessage(e)
                    renderUpdateSection()
                }
            }
        }
    }

    private fun startUpdateDownload() {
        val info = updateInfo ?: return
        if (updateUi == UpdateUi.DOWNLOADING) return
        if (isStreamingActive()) {
            pendingUpdateDownload = true
            renderUpdateSection()
            return
        }
        pendingUpdateDownload = false
        updateUi = UpdateUi.DOWNLOADING
        updateDownloadedBytes = 0
        updateTotalBytes = info.sizeBytes
        renderUpdateSection()
        updateExecutor.execute {
            try {
                val file = UpdateChecker.download(this, info) { downloaded, total ->
                    runOnUiThread {
                        if (isFinishing || isDestroyed) return@runOnUiThread
                        updateDownloadedBytes = downloaded
                        if (total > 0) updateTotalBytes = total
                        if (screen == Screen.HOME) renderUpdateSection()
                    }
                }
                val problem = UpdateChecker.verifyApk(this, file)
                runOnUiThread {
                    if (isFinishing || isDestroyed) return@runOnUiThread
                    if (problem != null) {
                        file.delete()
                        updateFile = null
                        updateUi = UpdateUi.ERROR
                        updateErrorText = getString(
                            when (problem) {
                                UpdateChecker.ApkProblem.WRONG_PACKAGE ->
                                    R.string.update_error_wrong_package
                                UpdateChecker.ApkProblem.DIFFERENT_SIGNATURE ->
                                    R.string.update_error_different_signature
                                UpdateChecker.ApkProblem.NOT_NEWER ->
                                    R.string.update_error_not_newer
                            }
                        )
                        renderUpdateSection()
                    } else {
                        updateFile = file
                        updateUi = UpdateUi.READY
                        renderUpdateSection()
                        maybePromptInstall()
                    }
                }
            } catch (e: Exception) {
                runOnUiThread {
                    if (isFinishing || isDestroyed) return@runOnUiThread
                    updateUi = UpdateUi.ERROR
                    updateErrorText = updateErrorMessage(e)
                    renderUpdateSection()
                }
            }
        }
    }

    /** Aviso de instalar só na tela inicial e sem transmitir. */
    private fun maybePromptInstall() {
        if (updateUi != UpdateUi.READY || updateFile == null) return
        if (updateDialog?.isShowing == true) return
        if (isStreamingActive() || screen != Screen.HOME) {
            pendingUpdatePrompt = true
            renderUpdateSection()
            return
        }
        pendingUpdatePrompt = false
        val version = updateInfo?.version ?: ""
        updateDialog = AlertDialog.Builder(this)
            .setTitle(R.string.update_install_title)
            .setMessage(getString(R.string.update_install_message, version))
            .setPositiveButton(getString(R.string.install_update, version)) { _, _ ->
                launchInstall()
            }
            .setNegativeButton(R.string.update_later, null)
            .setOnDismissListener { updateDialog = null }
            .show()
    }

    private fun launchInstall() {
        val file = updateFile ?: return
        if (isStreamingActive()) {
            pendingUpdatePrompt = true
            renderUpdateSection()
            return
        }
        if (!UpdateChecker.canInstall(this)) {
            updateDialog = AlertDialog.Builder(this)
                .setTitle(R.string.update_permission_title)
                .setMessage(R.string.update_permission_message)
                .setPositiveButton(R.string.open_settings) { _, _ ->
                    pendingInstallAfterPermission = true
                    try {
                        startActivity(UpdateChecker.unknownSourcesIntent(this))
                    } catch (e: Exception) {
                        pendingInstallAfterPermission = false
                        updateUi = UpdateUi.ERROR
                        updateErrorText = e.message ?: e.javaClass.simpleName
                        renderUpdateSection()
                    }
                }
                .setNegativeButton(R.string.update_later, null)
                .setOnDismissListener { updateDialog = null }
                .show()
            return
        }
        try {
            // Confirmação e instalação são do sistema Android.
            startActivity(UpdateChecker.installIntent(this, file))
        } catch (e: Exception) {
            updateUi = UpdateUi.ERROR
            updateErrorText = e.message ?: e.javaClass.simpleName
            renderUpdateSection()
        }
    }

    /** Transmissão parou: entra o que estava esperando, na ordem. */
    private fun runPendingUpdate() {
        if (isStreamingActive()) return
        root.post {
            if (isFinishing || isDestroyed || isStreamingActive()) return@post
            val check = pendingUpdateCheck
            when {
                check != null -> {
                    pendingUpdateCheck = null
                    if (check || autoUpdate) startUpdateCheck(manual = check)
                }
                pendingUpdateDownload -> startUpdateDownload()
                pendingUpdatePrompt -> maybePromptInstall()
            }
        }
    }

    private fun updateErrorMessage(e: Exception): String {
        if (e !is UpdateChecker.UpdateException) {
            return getString(
                R.string.update_error_network,
                e.message ?: e.javaClass.simpleName
            )
        }
        return when (e.code) {
            UpdateChecker.ErrorCode.HTTP ->
                getString(R.string.update_error_http, e.detail)
            UpdateChecker.ErrorCode.NETWORK ->
                getString(R.string.update_error_network, e.detail)
            UpdateChecker.ErrorCode.NO_ASSET ->
                getString(R.string.update_error_no_asset)
            UpdateChecker.ErrorCode.BAD_URL ->
                getString(R.string.update_error_bad_url)
            UpdateChecker.ErrorCode.SIZE_MISMATCH ->
                getString(R.string.update_error_size, e.detail)
            UpdateChecker.ErrorCode.NO_APK_IN_ZIP ->
                getString(R.string.update_error_no_apk)
            UpdateChecker.ErrorCode.TOO_LARGE ->
                getString(R.string.update_error_too_large)
            UpdateChecker.ErrorCode.BAD_APK ->
                getString(R.string.update_error_bad_apk)
        }
    }

    // ---- permissão ----------------------------------------------

    private fun withCameraPermission(action: () -> Unit) {
        val needed = mutableListOf<String>()
        if (ContextCompat.checkSelfPermission(this, Manifest.permission.CAMERA)
            != PackageManager.PERMISSION_GRANTED
        ) {
            needed.add(Manifest.permission.CAMERA)
        }
        if (Build.VERSION.SDK_INT >= 33 &&
            ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS)
            != PackageManager.PERMISSION_GRANTED
        ) {
            needed.add(Manifest.permission.POST_NOTIFICATIONS)
        }
        if (needed.isEmpty()) {
            action()
        } else {
            pendingAfterPermission = action
            ActivityCompat.requestPermissions(this, needed.toTypedArray(), 47821)
        }
    }

    override fun onRequestPermissionsResult(
        requestCode: Int, permissions: Array<out String>, grantResults: IntArray
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode != 47821) return
        val cameraGranted = ContextCompat.checkSelfPermission(
            this, Manifest.permission.CAMERA
        ) == PackageManager.PERMISSION_GRANTED
        val action = pendingAfterPermission
        pendingAfterPermission = null
        if (cameraGranted) {
            action?.invoke()
        } else {
            Toast.makeText(this, R.string.camera_permission, Toast.LENGTH_LONG).show()
        }
    }
}
