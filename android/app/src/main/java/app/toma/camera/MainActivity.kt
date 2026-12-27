package app.toma.camera

import android.Manifest
import android.content.pm.PackageManager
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
import android.widget.ScrollView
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
    private var vertical = false
    private var bitrateFixed = false
    /** Valor fixo guardado; 0 = nunca escolhido, vale o padrão da resolução. */
    private var bitrateKbps = 0
    private var lensKey: String? = null
    private var lenses: List<LensOption> = emptyList()
    private var statusText: TextView? = null
    private var fpsText: TextView? = null
    private var previewImage: ImageView? = null
    private var homeStreamingCard: View? = null
    private var homeCardTitle: TextView? = null
    private var homeCardText: TextView? = null
    private var lastStreamUiKey = ""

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
        handleDeepLink()
    }

    override fun onDestroy() {
        if (StreamService.listener != null) StreamService.listener = null
        scanExecutor.shutdownNow()
        super.onDestroy()
    }

    private fun handleDeepLink() {
        val data = intent?.dataString ?: return
        val pairing = Protocol.parsePayload(data) ?: return
        withCameraPermission { startStreaming(pairing.host, pairing.port, pairing.code) }
    }

    private fun onStreamStateChanged() {
        when (StreamService.state) {
            StreamService.State.REFUSED -> {
                if (screen == Screen.STREAM) showHome()
                Toast.makeText(this, R.string.pairing_refused, Toast.LENGTH_LONG).show()
            }
            StreamService.State.IDLE -> {
                if (screen == Screen.STREAM) showHome()
                homeStreamingCard?.visibility = View.GONE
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
            "$lensKey|$vertical|$quality1080|$bitrateFixed|${effectiveFixedBitrateKbps()}"

    private fun updateHomeCard() {
        val stopped = StreamService.state == StreamService.State.STOPPED_BY_PC
        homeStreamingCard?.visibility = View.VISIBLE
        homeCardTitle?.text = "●  " + getString(
            if (stopped) R.string.stopped_by_pc else R.string.streaming
        )
        homeCardText?.text = getString(
            if (stopped) R.string.stopped_by_pc_hint else R.string.streaming_card
        )
    }

    private fun statusLabel(): String = when (StreamService.state) {
        StreamService.State.CONNECTING -> getString(R.string.connecting, "")
        StreamService.State.STREAMING -> when {
            StreamService.fixedBitrateWarning ->
                getString(R.string.bitrate_fixed_warning)
            StreamService.weakNetwork -> getString(R.string.weak_network)
            StreamService.fps == 0 && StreamService.lastError.isNotEmpty() ->
                getString(R.string.streaming) + " (${StreamService.lastError})"
            else -> getString(R.string.streaming)
        }
        StreamService.State.RECONNECTING ->
            getString(R.string.reconnecting) +
                if (StreamService.lastError.isNotEmpty()) " (${StreamService.lastError})" else ""
        StreamService.State.STOPPED_BY_PC -> getString(R.string.stopped_by_pc)
        StreamService.State.REFUSED -> getString(R.string.pairing_refused)
        StreamService.State.IDLE -> ""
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
            visibility = if (streaming) View.VISIBLE else View.GONE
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
        homeStreamingCard = card
        content.addView(card, matchWrap())
        if (streaming) updateHomeCard()
        if (streaming) content.addView(spacer(20))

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

        content.addView(settingsSection())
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
    }

    private fun saveChoices() {
        getSharedPreferences("toma-camera", MODE_PRIVATE).edit()
            .putBoolean("quality1080", quality1080)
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
        lensKey, vertical, quality1080, bitrateFixed, effectiveFixedBitrateKbps()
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
            if (!StreamService.controlConnectedActive) {
                // O Toma fechou a conexão com a câmera desligada:
                // retomada manual, sem segurar a câmera até lá.
                overlay.addView(
                    primaryButton(getString(R.string.resume)) {
                        StreamService.action(this, StreamService.ACTION_RESUME)
                    }, matchWrap()
                )
                overlay.addView(spacer(12))
            }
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
