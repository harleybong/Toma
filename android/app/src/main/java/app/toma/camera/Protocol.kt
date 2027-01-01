package app.toma.camera

import android.content.Context
import android.graphics.ImageFormat
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraManager
import android.media.MediaCodec
import android.os.Build
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.math.abs

/**
 * Protocolo TOMA-CAM/2, o mesmo do receptor do Toma no PC.
 * TCP na rede local, pareamento por código de 6 dígitos,
 * vídeo H.264 (Annex B) codificado em hardware no celular,
 * bitrate adaptativo comandado pelo receptor via RATE ou
 * fixo escolhido no celular (RATE ignorado) e controle
 * STOP/START do PC sem reparear. Trocar o bitrate durante a
 * transmissão vai num quadro de controle BITRATE, sem
 * reconectar.
 *
 * O quadro codificado sai sempre em paisagem (1280x720 ou
 * 1920x1080, orientação do sensor). displayW/displayH e
 * rotation dizem ao receptor como exibir: no formato
 * vertical display é 720x1280 ou 1080x1920 e rotation é o
 * giro em graus no sentido horário a aplicar no quadro.
 */
object Protocol {
    const val PORT = 47821
    const val HEADER_BYTES = 24
    const val FPS = 30
    val FPS_OPTIONS = intArrayOf(24, 30)

    const val FLAG_KEYFRAME = 1
    const val FLAG_CONFIG = 2
    const val FLAG_CONTROL = 4

    /** Níveis RATE do receptor, bitrate alvo em kbps. */
    val RATE_LEVELS_KBPS = intArrayOf(8000, 5000, 3000, 1800, 1000)

    fun bitrateKbpsForLevel(level: Int): Int =
        RATE_LEVELS_KBPS[level.coerceIn(0, RATE_LEVELS_KBPS.lastIndex)]

    /** Valores do bitrate fixo oferecidos na tela, em kbps. */
    val FIXED_BITRATE_OPTIONS_KBPS = intArrayOf(2000, 4000, 6000, 8000, 12000)

    /** Padrão ao ligar o fixo sem valor guardado: 6 Mbps em 720p, 12 em 1080p. */
    fun defaultFixedBitrateKbps(hd1080: Boolean): Int = if (hd1080) 12000 else 6000

    /** Campos de bitrate do hello: bitrateMode=adaptive|fixed bitrateKbps=N. */
    fun bitrateFields(bitrateFixed: Boolean, bitrateKbps: Int): String =
        "bitrateMode=${if (bitrateFixed) "fixed" else "adaptive"} " +
            "bitrateKbps=$bitrateKbps"

    /** Payload do quadro de controle ao trocar o bitrate transmitindo. */
    fun bitrateControl(bitrateFixed: Boolean, bitrateKbps: Int): String =
        if (bitrateFixed) "BITRATE fixed $bitrateKbps" else "BITRATE adaptive"

    data class Pairing(val host: String, val port: Int, val code: String)

    /** Carga do QR: toma-cam://pair?v=1&host=<ip>&port=47821&code=<6 dígitos> */
    fun parsePayload(text: String): Pairing? {
        val trimmed = text.trim()
        if (!trimmed.startsWith("toma-cam://pair")) return null
        val query = trimmed.substringAfter('?', "")
        val params = query.split('&').mapNotNull {
            val parts = it.split('=', limit = 2)
            if (parts.size == 2) parts[0] to parts[1] else null
        }.toMap()
        val host = params["host"] ?: return null
        val code = params["code"] ?: return null
        val port = params["port"]?.toIntOrNull() ?: PORT
        if (!validIpv4(host) || !validCode(code) || port !in 1..65535) return null
        return Pairing(host, port, code)
    }

    fun validIpv4(host: String): Boolean {
        val parts = host.trim().split('.')
        return parts.size == 4 && parts.all {
            it.isNotEmpty() && it.length <= 3 && it.all(Char::isDigit) &&
                (it.toIntOrNull() ?: 256) in 0..255
        }
    }

    fun validCode(code: String): Boolean =
        code.length == 6 && code.all(Char::isDigit)

    /**
     * Apresentação:
     * TOMA-CAM/2 <código> <displayW> <displayH> 30000 H264 <rotation>
     * bitrateMode=adaptive|fixed bitrateKbps=N <nome>
     * Em adaptativo, N é a taxa do nível RATE vigente; em fixo, o
     * valor escolhido. O nome segue por último, texto livre.
     */
    fun helloLine(
        code: String, displayWidth: Int, displayHeight: Int,
        rotation: Int, name: String,
        bitrateFixed: Boolean, bitrateKbps: Int,
        codec: String = "H264", codecFallback: Boolean = false,
        fps: Int = FPS
    ): String {
        val clean = name.replace(Regex("[\\r\\n]+"), " ").trim().take(64)
            .ifEmpty { "Celular" }
        val fallback = if (codecFallback) " codecFallback=hevc" else ""
        return "TOMA-CAM/2 $code $displayWidth $displayHeight ${fps * 1000} " +
            "$codec $rotation ${bitrateFields(bitrateFixed, bitrateKbps)}$fallback $clean\n"
    }

    /** Payload do quadro de controle ao religar na mesma conexão. */
    fun helloControl(
        displayWidth: Int, displayHeight: Int, rotation: Int,
        bitrateFixed: Boolean, bitrateKbps: Int,
        codec: String = "H264", codecFallback: Boolean = false,
        fps: Int = FPS
    ): String =
        "HELLO $displayWidth $displayHeight $rotation fps=$fps " +
            bitrateFields(bitrateFixed, bitrateKbps) +
            " codec=$codec" +
            if (codecFallback) " codecFallback=hevc" else ""

    /** Payload do quadro de controle ao parar por ordem do PC. */
    const val IDLE_CONTROL = "IDLE"

    /** Extrai o nível de "RATE <n>" ou de "OK TOMA-CAM/2 RATE <n>". */
    fun parseRateLevel(line: String): Int? {
        val idx = line.indexOf("RATE ")
        if (idx < 0) return null
        return line.substring(idx + 5).trim().split(' ').firstOrNull()
            ?.toIntOrNull()?.coerceIn(0, RATE_LEVELS_KBPS.lastIndex)
    }

    /**
     * Cabeçalho de quadro, 24 bytes big-endian: sequência u64,
     * instante u64 em microssegundos, tamanho u32 e flags u32
     * (1=keyframe, 2=config SPS/PPS presente, 4=controle).
     */
    fun frameHeader(seq: Long, timestampUs: Long, length: Int, flags: Int): ByteArray {
        val buffer = ByteBuffer.allocate(HEADER_BYTES).order(ByteOrder.BIG_ENDIAN)
        buffer.putLong(seq)
        buffer.putLong(timestampUs)
        buffer.putInt(length)
        buffer.putInt(flags)
        return buffer.array()
    }
}

/**
 * Escolha do usuário: lente, formato, resolução e bitrate.
 * Guardada nas preferências. bitrateKbps é o valor do modo
 * fixo, já resolvido (padrão por resolução quando nada foi
 * guardado); em adaptativo quem manda é o RATE do receptor.
 */
data class CaptureSettings(
    val lensKey: String?,
    val vertical: Boolean,
    val hd1080: Boolean,
    val bitrateFixed: Boolean = false,
    val bitrateKbps: Int = 6000,
    val fps: Int = Protocol.FPS
) {
    /** Tamanho que entra no encoder, sempre paisagem. */
    val encodedWidth: Int get() = if (hd1080) 1920 else 1280
    val encodedHeight: Int get() = if (hd1080) 1080 else 720

    /** Tamanho de exibição no PC, já no formato escolhido. */
    val displayWidth: Int get() = if (vertical) encodedHeight else encodedWidth
    val displayHeight: Int get() = if (vertical) encodedWidth else encodedHeight

    /**
     * Giro horário a aplicar no quadro codificado para exibir
     * em pé, supondo o celular segurado no formato escolhido.
     * Traseira típica: sensor 90, vertical gira 90 e horizontal
     * gira 0. Frontal típica: sensor 270, vertical gira 270 e
     * horizontal gira 180.
     */
    fun rotationFor(sensorOrientation: Int): Int {
        val sensor = ((sensorOrientation % 360) + 360) % 360
        return if (vertical) {
            if (sensor == 90 || sensor == 270) sensor else 90
        } else {
            if (sensor == 0 || sensor == 180) sensor else (sensor + 270) % 360
        }
    }
}

enum class LensKind { MAIN, ULTRAWIDE, TELE, BACK, EXTERNAL, FRONT }

/**
 * Uma lente que o aparelho expõe. Quando é câmera física de
 * uma lógica multi-câmera, cameraId é a lógica a abrir e
 * physicalId vai no OutputConfiguration do fluxo.
 */
data class LensOption(
    val key: String,
    val cameraId: String,
    val physicalId: String?,
    val kind: LensKind,
    val facing: Int,
    val focalMm: Float?,
    val sensorOrientation: Int,
    val hasFlash: Boolean,
    val encodedSizes: List<Pair<Int, Int>>,
    val previewSizes: List<Pair<Int, Int>>,
    val fpsRanges: List<Pair<Int, Int>>
) {
    val isFront: Boolean get() = facing == CameraCharacteristics.LENS_FACING_FRONT

    /** 1080p só se a lente anuncia o tamanho; senão cai para 720p. */
    fun effectiveHd1080(requested: Boolean): Boolean {
        if (!requested || encodedSizes.isEmpty()) return requested
        return encodedSizes.any { it.first == 1920 && it.second == 1080 }
    }

    fun previewSize(): Pair<Int, Int> {
        val usable = previewSizes.filter { it.first <= 640 && it.second <= 480 }
        return usable.maxByOrNull { it.first * it.second } ?: (640 to 360)
    }

    /**
     * Faixa de fps para 30 estáveis: piso mais alto primeiro.
     * A escolha antiga pegava o teto mais baixo e, no empate
     * entre [15,30] e [30,30], ficava com a primeira da lista,
     * [15,30]: em pouca luz o AE alongava a exposição e a
     * câmera entregava 24 fps com encoder e apresentação
     * pedindo 30. [30,30] trava o ritmo; sem ela, o piso mais
     * alto é o mais perto de travar.
     */
    fun fpsRange(targetFps: Int = Protocol.FPS): Pair<Int, Int>? =
        fpsRanges.filter { it.first <= targetFps && it.second >= targetFps }
            .maxWithOrNull(compareBy({ it.first }, { -it.second }))
            ?: fpsRanges.maxByOrNull { it.second }

    /** Aparelho trava 30 de verdade, faixa [30,30] ou piso 30. */
    fun locksFps(targetFps: Int = Protocol.FPS): Boolean =
        fpsRanges.any { it.first >= targetFps && it.second >= targetFps }
}

/**
 * Enumeração de lentes pelo Camera2, nomeando pelo que o
 * aparelho expõe: facing e distância focal em mm. Inclui as
 * câmeras físicas de lógicas multi-câmera quando acessíveis,
 * que é onde ultra-wide e tele moram nos aparelhos atuais.
 * Não precisa de permissão de câmera para listar.
 */
object CameraLenses {

    fun list(context: Context): List<LensOption> {
        val manager = context.getSystemService(CameraManager::class.java)
            ?: return emptyList()
        val ids = try {
            manager.cameraIdList.toList()
        } catch (_: Exception) {
            return emptyList()
        }
        fun chars(id: String): CameraCharacteristics? = try {
            manager.getCameraCharacteristics(id)
        } catch (_: Exception) {
            null
        }
        fun physicalIds(chars: CameraCharacteristics): List<String> {
            if (Build.VERSION.SDK_INT < 28) return emptyList()
            val caps = chars.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES)
                ?: return emptyList()
            if (!caps.contains(
                    CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_LOGICAL_MULTI_CAMERA
                )
            ) return emptyList()
            return try {
                chars.physicalCameraIds.toList()
            } catch (_: Exception) {
                emptyList()
            }
        }
        fun depthOnly(chars: CameraCharacteristics): Boolean {
            val caps = chars.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES)
                ?: return false
            return caps.contains(
                CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_DEPTH_OUTPUT
            ) && !caps.contains(
                CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES_BACKWARD_COMPATIBLE
            )
        }

        // Físicas de alguma lógica não entram de novo como avulsas.
        val allPhysical = mutableSetOf<String>()
        for (id in ids) chars(id)?.let { allPhysical.addAll(physicalIds(it)) }

        val options = mutableListOf<LensOption>()
        var mainBackFocal: Float? = null
        var mainBackAssigned = false

        fun build(
            cameraId: String, physicalId: String?,
            chars: CameraCharacteristics, kind: LensKind
        ): LensOption {
            val map = chars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
            fun sizes(format: Int): List<Pair<Int, Int>> = try {
                map?.getOutputSizes(format)?.map { it.width to it.height } ?: emptyList()
            } catch (_: Exception) {
                emptyList()
            }
            val encoded = try {
                map?.getOutputSizes(MediaCodec::class.java)
                    ?.map { it.width to it.height } ?: emptyList()
            } catch (_: Exception) {
                emptyList()
            }
            return LensOption(
                key = if (physicalId != null) "$cameraId/$physicalId" else cameraId,
                cameraId = cameraId,
                physicalId = physicalId,
                kind = kind,
                facing = chars.get(CameraCharacteristics.LENS_FACING)
                    ?: CameraCharacteristics.LENS_FACING_BACK,
                focalMm = chars.get(
                    CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS
                )?.firstOrNull(),
                sensorOrientation = chars.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 90,
                hasFlash = chars.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) == true,
                encodedSizes = encoded,
                previewSizes = sizes(ImageFormat.YUV_420_888),
                fpsRanges = chars.get(
                    CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES
                )?.map { it.lower to it.upper } ?: emptyList()
            )
        }

        for (id in ids) {
            if (id in allPhysical) continue
            val logical = chars(id) ?: continue
            if (depthOnly(logical)) continue
            val facing = logical.get(CameraCharacteristics.LENS_FACING)
                ?: CameraCharacteristics.LENS_FACING_BACK
            val physicals = physicalIds(logical)
                .mapNotNull { pid -> chars(pid)?.let { pid to it } }
                .filter { !depthOnly(it.second) }
            if (physicals.isNotEmpty() &&
                facing != CameraCharacteristics.LENS_FACING_FRONT) {
                val logicalFocal = logical.get(
                    CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS
                )?.firstOrNull()
                val built = physicals.map { (pid, pchars) ->
                    build(id, pid, pchars, LensKind.BACK)
                }
                // A física com focal mais perto do da lógica é a principal.
                val main = if (facing == CameraCharacteristics.LENS_FACING_BACK) {
                    built.minByOrNull {
                        abs((it.focalMm ?: logicalFocal ?: 0f) - (logicalFocal ?: 0f))
                    }
                } else {
                    null
                }
                if (main != null && !mainBackAssigned) {
                    mainBackAssigned = true
                    mainBackFocal = main.focalMm
                }
                for (option in built) {
                    val kind = when {
                        facing == CameraCharacteristics.LENS_FACING_FRONT -> LensKind.FRONT
                        facing == CameraCharacteristics.LENS_FACING_EXTERNAL ->
                            LensKind.EXTERNAL
                        option === main -> LensKind.MAIN
                        option.focalMm != null && main?.focalMm != null &&
                            option.focalMm < main.focalMm -> LensKind.ULTRAWIDE
                        option.focalMm != null && main?.focalMm != null &&
                            option.focalMm > main.focalMm -> LensKind.TELE
                        else -> LensKind.BACK
                    }
                    options.add(option.copy(kind = kind))
                }
                continue
            }
            val focal = logical.get(
                CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS
            )?.firstOrNull()
            val referenceFocal = mainBackFocal
            val kind = when {
                facing == CameraCharacteristics.LENS_FACING_FRONT -> LensKind.FRONT
                facing == CameraCharacteristics.LENS_FACING_EXTERNAL -> LensKind.EXTERNAL
                !mainBackAssigned -> {
                    mainBackAssigned = true
                    mainBackFocal = focal
                    LensKind.MAIN
                }
                focal != null && referenceFocal != null &&
                    focal < referenceFocal * 0.8f -> LensKind.ULTRAWIDE
                focal != null && referenceFocal != null &&
                    focal > referenceFocal * 1.25f -> LensKind.TELE
                else -> LensKind.BACK
            }
            options.add(build(id, null, logical, kind))
        }

        val order = mapOf(
            LensKind.MAIN to 0, LensKind.ULTRAWIDE to 1, LensKind.TELE to 2,
            LensKind.BACK to 3, LensKind.EXTERNAL to 4, LensKind.FRONT to 5
        )
        var frontSeen = false
        val deduped = options.filter {
            if (it.kind != LensKind.FRONT) true
            else if (frontSeen) false
            else { frontSeen = true; true }
        }
        return deduped.sortedWith(
            compareBy({ order[it.kind] ?: 9 }, { it.focalMm ?: Float.MAX_VALUE })
        )
    }

    fun default(lenses: List<LensOption>): LensOption? =
        lenses.firstOrNull { it.kind == LensKind.MAIN }
            ?: lenses.firstOrNull { !it.isFront }
            ?: lenses.firstOrNull()

    fun resolve(lenses: List<LensOption>, key: String?): LensOption? =
        lenses.firstOrNull { it.key == key } ?: default(lenses)
}
