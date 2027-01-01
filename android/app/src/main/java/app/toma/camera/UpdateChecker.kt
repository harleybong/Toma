package app.toma.camera

import android.content.Context
import android.content.ClipData
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.core.content.FileProvider
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.net.HttpURLConnection
import java.net.URL
import java.util.zip.ZipFile

/**
 * Atualização do companheiro direto das releases do GitHub
 * (harleybong/Toma), sem conta e sem telemetria: uma leitura da
 * API pública de releases e o download do asset do companheiro.
 * A instalação é sempre a confirmação do sistema Android, via
 * intent com FileProvider; nada instala em silêncio.
 */
object UpdateChecker {

    private const val RELEASES_API =
        "https://api.github.com/repos/harleybong/Toma/releases/latest"
    private const val DOWNLOAD_PREFIX =
        "https://github.com/harleybong/Toma/releases/download/"
    private const val MAX_ASSET_BYTES = 300L * 1024 * 1024
    private const val MAX_JSON_BYTES = 1024 * 1024

    enum class ErrorCode {
        HTTP, NETWORK, NO_ASSET, BAD_URL, SIZE_MISMATCH,
        NO_APK_IN_ZIP, TOO_LARGE, BAD_APK
    }

    class UpdateException(
        val code: ErrorCode,
        val detail: String = ""
    ) : Exception("$code $detail".trim())

    data class ReleaseInfo(
        /** Versão do companheiro, do nome do asset; tag só como reserva. */
        val version: String,
        val assetName: String,
        val downloadUrl: String,
        val sizeBytes: Long,
        val isZip: Boolean
    )

    /**
     * Última release, se tiver companheiro mais novo que
     * [currentVersion]; null se já está na mais nova.
     * A tag da release é a versão do Toma de PC, então quem manda
     * na comparação é a versão no nome do asset
     * (Toma-Camera-X.Y.Z.zip ou .apk); sem versão no nome, vale a tag.
     */
    fun fetchLatest(currentVersion: String): ReleaseInfo? {
        val json = try {
            val connection = open(RELEASES_API)
            connection.setRequestProperty("Accept", "application/vnd.github+json")
            val code = connection.responseCode
            if (code != HttpURLConnection.HTTP_OK) {
                connection.disconnect()
                throw UpdateException(ErrorCode.HTTP, code.toString())
            }
            connection.inputStream.use { input ->
                val buffer = ByteArray(16 * 1024)
                val body = java.io.ByteArrayOutputStream()
                while (true) {
                    val read = input.read(buffer)
                    if (read < 0) break
                    if (body.size() + read > MAX_JSON_BYTES) {
                        throw UpdateException(ErrorCode.TOO_LARGE)
                    }
                    body.write(buffer, 0, read)
                }
                JSONObject(String(body.toByteArray(), Charsets.UTF_8))
            }
        } catch (e: UpdateException) {
            throw e
        } catch (e: Exception) {
            throw UpdateException(ErrorCode.NETWORK, e.message ?: e.javaClass.simpleName)
        }

        val tag = json.optString("tag_name").removePrefix("v").removePrefix("V")
        val assets = json.optJSONArray("assets")
            ?: throw UpdateException(ErrorCode.NO_ASSET)
        var apk: ReleaseInfo? = null
        var zip: ReleaseInfo? = null
        for (i in 0 until assets.length()) {
            val asset = assets.optJSONObject(i) ?: continue
            val name = asset.optString("name")
            val lower = name.lowercase()
            if (!lower.startsWith("toma-camera")) continue
            val isApk = lower.endsWith(".apk")
            val isZip = lower.endsWith(".zip")
            if (!isApk && !isZip) continue
            val url = asset.optString("browser_download_url")
            if (!url.lowercase().startsWith(DOWNLOAD_PREFIX.lowercase())) {
                throw UpdateException(ErrorCode.BAD_URL, name)
            }
            val info = ReleaseInfo(
                version = versionFromAssetName(name) ?: tag,
                assetName = name,
                downloadUrl = url,
                sizeBytes = asset.optLong("size", 0L),
                isZip = isZip
            )
            if (isApk && apk == null) apk = info
            if (isZip && zip == null) zip = info
        }
        // APK direto quando houver; senão o zip de sempre.
        val chosen = apk ?: zip ?: throw UpdateException(ErrorCode.NO_ASSET)
        if (chosen.version.isBlank() ||
            compareVersions(chosen.version, currentVersion) <= 0
        ) {
            return null
        }
        return chosen
    }

    /** "Toma-Camera-1.2.3.zip" -> "1.2.3"; sem número no nome, null. */
    fun versionFromAssetName(name: String): String? {
        val match = Regex("""(\d+(?:\.\d+)+)""").find(name) ?: return null
        return match.value
    }

    /** Comparação numérica por partes: 1.10.0 > 1.9.9. Sufixo -beta sai. */
    fun compareVersions(a: String, b: String): Int {
        fun parts(v: String): List<Int> = v.trim()
            .removePrefix("v").removePrefix("V")
            .substringBefore('-').substringBefore('+')
            .split('.')
            .map { it.takeWhile { c -> c.isDigit() }.toIntOrNull() ?: 0 }
        val pa = parts(a)
        val pb = parts(b)
        for (i in 0 until maxOf(pa.size, pb.size)) {
            val diff = (pa.getOrElse(i) { 0 }) - (pb.getOrElse(i) { 0 })
            if (diff != 0) return diff
        }
        return 0
    }

    /**
     * Baixa o asset para o cache privado do app, conferindo o
     * tamanho anunciado, e devolve o APK pronto: direto, ou
     * extraído do zip (entrada gravada com nome fixo, sem caminho
     * do zip tocar o disco). [onProgress] recebe bytes baixados e
     * total (0 se o servidor não disser).
     */
    fun download(
        context: Context,
        info: ReleaseInfo,
        onProgress: (downloaded: Long, total: Long) -> Unit
    ): File {
        if (info.sizeBytes > MAX_ASSET_BYTES) {
            throw UpdateException(ErrorCode.TOO_LARGE, info.assetName)
        }
        val dir = File(context.cacheDir, "updates").apply { mkdirs() }
        // Limpa restos de tentativas anteriores.
        dir.listFiles()?.forEach { it.delete() }
        val part = File(dir, info.assetName + ".part")
        try {
            val connection = open(info.downloadUrl)
            val code = connection.responseCode
            if (code != HttpURLConnection.HTTP_OK) {
                connection.disconnect()
                throw UpdateException(ErrorCode.HTTP, code.toString())
            }
            val total = when {
                info.sizeBytes > 0 -> info.sizeBytes
                else -> connection.contentLengthLong.coerceAtLeast(0L)
            }
            var downloaded = 0L
            var lastReported = -1L
            connection.inputStream.use { input ->
                FileOutputStream(part).use { output ->
                    val buffer = ByteArray(64 * 1024)
                    while (true) {
                        val read = input.read(buffer)
                        if (read < 0) break
                        downloaded += read
                        if (downloaded > MAX_ASSET_BYTES) {
                            throw UpdateException(ErrorCode.TOO_LARGE, info.assetName)
                        }
                        output.write(buffer, 0, read)
                        if (downloaded - lastReported >= 256 * 1024) {
                            lastReported = downloaded
                            onProgress(downloaded, total)
                        }
                    }
                }
            }
            onProgress(downloaded, total)
            if (info.sizeBytes > 0 && downloaded != info.sizeBytes) {
                throw UpdateException(
                    ErrorCode.SIZE_MISMATCH, "$downloaded/${info.sizeBytes}"
                )
            }
            if (downloaded == 0L) throw UpdateException(ErrorCode.SIZE_MISMATCH, "0")
        } catch (e: UpdateException) {
            part.delete()
            throw e
        } catch (e: Exception) {
            part.delete()
            throw UpdateException(ErrorCode.NETWORK, e.message ?: e.javaClass.simpleName)
        }

        val apk = File(dir, "Toma-Camera-${info.version}.apk")
        if (!info.isZip) {
            if (!part.renameTo(apk)) {
                part.copyTo(apk, overwrite = true)
                part.delete()
            }
        } else {
            try {
                extractApk(part, apk)
            } finally {
                part.delete()
            }
        }
        if (!looksLikeApk(apk)) {
            apk.delete()
            throw UpdateException(ErrorCode.BAD_APK, info.assetName)
        }
        return apk
    }

    private fun extractApk(zip: File, destination: File) {
        ZipFile(zip).use { archive ->
            val entries = archive.entries().toList()
                .filter { !it.isDirectory && it.name.lowercase().endsWith(".apk") }
            val entry = entries.firstOrNull {
                File(it.name).name.lowercase().startsWith("toma-camera")
            } ?: entries.firstOrNull()
                ?: throw UpdateException(ErrorCode.NO_APK_IN_ZIP, zip.name)
            if (entry.size > MAX_ASSET_BYTES) {
                throw UpdateException(ErrorCode.TOO_LARGE, entry.name)
            }
            archive.getInputStream(entry).use { input ->
                FileOutputStream(destination).use { output ->
                    val buffer = ByteArray(64 * 1024)
                    var written = 0L
                    while (true) {
                        val read = input.read(buffer)
                        if (read < 0) break
                        written += read
                        if (written > MAX_ASSET_BYTES) {
                            throw UpdateException(ErrorCode.TOO_LARGE, entry.name)
                        }
                        output.write(buffer, 0, read)
                    }
                }
            }
        }
    }

    private fun looksLikeApk(file: File): Boolean {
        if (!file.isFile || file.length() < 4) return false
        val header = ByteArray(4)
        file.inputStream().use { input ->
            if (input.read(header) < 4) return false
        }
        // APK é zip: PK\x03\x04.
        return header[0] == 'P'.code.toByte() && header[1] == 'K'.code.toByte() &&
            header[2] == 3.toByte() && header[3] == 4.toByte()
    }

    enum class ApkProblem { WRONG_PACKAGE, NOT_NEWER, DIFFERENT_SIGNATURE }

    /**
     * Confere o APK baixado antes de pedir instalação: mesmo
     * pacote deste app e versionCode maior que o instalado.
     * Assinatura quem confere é o instalador do sistema.
     */
    fun verifyApk(context: Context, apk: File): ApkProblem? {
        val manager = context.packageManager
        val archive = if (Build.VERSION.SDK_INT >= 33) {
            manager.getPackageArchiveInfo(
                apk.absolutePath,
                android.content.pm.PackageManager.PackageInfoFlags.of(0)
            )
        } else {
            @Suppress("DEPRECATION")
            manager.getPackageArchiveInfo(apk.absolutePath, 0)
        } ?: return ApkProblem.WRONG_PACKAGE
        if (archive.packageName != context.packageName) {
            return ApkProblem.WRONG_PACKAGE
        }
        val installed = if (Build.VERSION.SDK_INT >= 33) {
            manager.getPackageInfo(
                context.packageName,
                android.content.pm.PackageManager.PackageInfoFlags.of(0)
            )
        } else {
            @Suppress("DEPRECATION")
            manager.getPackageInfo(context.packageName, 0)
        }
        val archiveCode = if (Build.VERSION.SDK_INT >= 28) {
            archive.longVersionCode
        } else {
            @Suppress("DEPRECATION") archive.versionCode.toLong()
        }
        val installedCode = if (Build.VERSION.SDK_INT >= 28) {
            installed.longVersionCode
        } else {
            @Suppress("DEPRECATION") installed.versionCode.toLong()
        }
        if (archiveCode <= installedCode) return ApkProblem.NOT_NEWER
        // Assinatura conferida aqui para erro claro, em vez do
        // genérico app não instalado do sistema.
        val flags = android.content.pm.PackageManager.GET_SIGNING_CERTIFICATES
        val archiveSigned = if (Build.VERSION.SDK_INT >= 33) {
            manager.getPackageArchiveInfo(
                apk.absolutePath,
                android.content.pm.PackageManager.PackageInfoFlags.of(flags.toLong())
            )
        } else {
            @Suppress("DEPRECATION") manager.getPackageArchiveInfo(apk.absolutePath, flags)
        }
        val installedSigned = if (Build.VERSION.SDK_INT >= 33) {
            manager.getPackageInfo(
                context.packageName,
                android.content.pm.PackageManager.PackageInfoFlags.of(flags.toLong())
            )
        } else {
            @Suppress("DEPRECATION") manager.getPackageInfo(context.packageName, flags)
        }
        fun certs(info: android.content.pm.PackageInfo?): Set<String> =
            info?.signingInfo?.apkContentsSigners
                ?.map { it.toCharsString() }?.toSet() ?: emptySet()
        val a = certs(archiveSigned); val b = certs(installedSigned)
        return if (a.isNotEmpty() && a == b) null else ApkProblem.DIFFERENT_SIGNATURE
    }

    /** Android 8+: instalar de fora da loja é permissão por app. */
    fun canInstall(context: Context): Boolean =
        context.packageManager.canRequestPackageInstalls()

    fun unknownSourcesIntent(context: Context): Intent =
        Intent(
            Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
            Uri.parse("package:${context.packageName}")
        ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)

    /** Confirmação e instalação são do sistema, nunca silenciosas. */
    fun installIntent(context: Context, apk: File): Intent {
        val uri = FileProvider.getUriForFile(
            context, "${context.packageName}.fileprovider", apk
        )
        return Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(uri, "application/vnd.android.package-archive")
            clipData = ClipData.newRawUri("Toma-Camera", uri)
            addFlags(
                Intent.FLAG_GRANT_READ_URI_PERMISSION or
                    Intent.FLAG_ACTIVITY_NEW_TASK
            )
        }
    }

    private fun open(url: String): HttpURLConnection {
        val connection = URL(url).openConnection() as HttpURLConnection
        connection.connectTimeout = 15_000
        connection.readTimeout = 30_000
        connection.instanceFollowRedirects = true
        connection.setRequestProperty(
            "User-Agent", "TomaCamera/${BuildConfig.VERSION_NAME}"
        )
        return connection
    }
}
