package dev.veena.app

import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.Signature
import android.net.Uri
import android.os.Build
import android.provider.Settings
import android.util.Log
import androidx.core.content.FileProvider
import java.io.File
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import uniffi.veena_ffi.AppUpdateInfo
import uniffi.veena_ffi.DownloadProgress
import uniffi.veena_ffi.checkAppUpdate
import uniffi.veena_ffi.downloadAppUpdate

/** Where checking for and installing a new version of the app stands. */
sealed interface AppUpdateState {
    data object Idle : AppUpdateState
    data object Checking : AppUpdateState
    data class UpToDate(val info: AppUpdateInfo) : AppUpdateState
    data class Available(val info: AppUpdateInfo) : AppUpdateState
    /** [fraction] from 0 to 1. */
    data class Downloading(val info: AppUpdateInfo, val fraction: Float) : AppUpdateState
    /** Downloaded; Android's installer was asked to install it. */
    data class Installing(val info: AppUpdateInfo) : AppUpdateState
    data class Failed(val message: String) : AppUpdateState
}

/**
 * Finds newer builds of the app on GitHub (the nightly release), downloads
 * the one for this phone and hands it to Android's installer. Android only
 * accepts it when it is signed with the same key as the installed app.
 */
class AppUpdater(private val context: Context) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val prefs = context.getSharedPreferences("app-updates", Context.MODE_PRIVATE)

    private val _state = MutableStateFlow<AppUpdateState>(AppUpdateState.Idle)
    val state: StateFlow<AppUpdateState> = _state.asStateFlow()

    /** The build this app is: its commit, shortened ("" for development builds). */
    val build: String = BuildConfig.COMMIT.take(7)

    /** The download for this phone's processor, if one is made. */
    private val asset: String? = when {
        Build.SUPPORTED_ABIS.contains("arm64-v8a") -> "veena-arm64.apk"
        Build.SUPPORTED_ABIS.contains("x86_64") -> "veena-x86_64.apk"
        Build.SUPPORTED_ABIS.contains("armeabi-v7a") -> "veena-armv7.apk"
        else -> null
    }

    /** Check now (from Settings). */
    fun check() {
        val asset = asset ?: run {
            _state.value = AppUpdateState.Failed("There's no download of Veena for this phone's processor.")
            return
        }
        if (_state.value is AppUpdateState.Checking || _state.value is AppUpdateState.Downloading) return
        _state.value = AppUpdateState.Checking
        scope.launch {
            _state.value = runCatching { checkAppUpdate(BuildConfig.COMMIT, asset) }.fold(
                { info ->
                    prefs.edit().putLong(LAST_CHECK, System.currentTimeMillis()).apply()
                    if (info.available) AppUpdateState.Available(info) else AppUpdateState.UpToDate(info)
                },
                { AppUpdateState.Failed("Couldn't check for updates: ${it.message}") },
            )
        }
    }

    /** Check quietly once a day, when the app opens; failures stay quiet. */
    fun checkNowAndThen() {
        clearInstalledDownload()
        val last = prefs.getLong(LAST_CHECK, 0)
        if (BuildConfig.COMMIT.isEmpty() || System.currentTimeMillis() - last < DAY_MS) return
        val asset = asset ?: return
        scope.launch {
            runCatching { checkAppUpdate(BuildConfig.COMMIT, asset) }
                .onSuccess { info ->
                    prefs.edit().putLong(LAST_CHECK, System.currentTimeMillis()).apply()
                    if (info.available && _state.value is AppUpdateState.Idle) {
                        _state.value = AppUpdateState.Available(info)
                    }
                }
                .onFailure { Log.i("veena", "app update check: ${it.message}") }
        }
    }

    /** Download the new version and open Android's installer. */
    fun install() {
        val info = when (val s = _state.value) {
            is AppUpdateState.Available -> s.info
            is AppUpdateState.Installing -> s.info
            else -> return
        }
        val asset = asset ?: return
        if (!canInstall()) {
            // Android asks once whether Veena may install apps.
            context.startActivity(
                Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:${context.packageName}"))
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
            )
            return
        }
        _state.value = AppUpdateState.Downloading(info, 0f)
        scope.launch {
            // A download kept from an install that failed or was cancelled is
            // used again when it is still the newest build (its hash is checked).
            val dir = updatesDir().apply { mkdirs() }
            dir.listFiles()?.filter { it.name != asset }?.forEach { it.delete() }
            val file = File(dir, asset)
            runCatching {
                downloadAppUpdate(asset, file.absolutePath, object : DownloadProgress {
                    override fun onProgress(received: ULong, total: ULong) {
                        val fraction = if (total == 0UL) 0f else received.toFloat() / total.toFloat()
                        _state.value = AppUpdateState.Downloading(info, fraction)
                    }
                })
            }.onSuccess {
                prefs.edit().putString(DOWNLOADED, info.latest).apply()
                if (sameSigner(file) == false) {
                    file.delete()
                    _state.value = AppUpdateState.Failed(
                        "This update is signed with a different key from the Veena on this phone, " +
                            "so Android won't install it over it. To switch, back up your library, " +
                            "uninstall Veena and install the new version.",
                    )
                    return@launch
                }
                _state.value = AppUpdateState.Installing(info)
                val uri = FileProvider.getUriForFile(context, "${context.packageName}.updates", file)
                context.startActivity(
                    Intent(Intent.ACTION_VIEW)
                        .setDataAndType(uri, "application/vnd.android.package-archive")
                        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK),
                )
            }.onFailure {
                _state.value = AppUpdateState.Failed("Couldn't download the update: ${it.message}")
            }
        }
    }

    private fun canInstall() = context.packageManager.canRequestPackageInstalls()

    private fun updatesDir() = File(context.cacheDir, "updates")

    /** Once the downloaded build is the one running, its file can go. */
    private fun clearInstalledDownload() {
        val downloaded = prefs.getString(DOWNLOADED, null)
        val installed = downloaded == null ||
            (build.isNotEmpty() && (build.startsWith(downloaded) || downloaded.startsWith(build)))
        if (installed) {
            updatesDir().deleteRecursively()
            prefs.edit().remove(DOWNLOADED).apply()
        }
    }

    /**
     * Whether [apk] is Veena signed with the same key as this app. Android
     * checks this itself when installing; asking first gives a clear reason
     * instead of "App not installed". Null when it can't be told.
     */
    private fun sameSigner(apk: File): Boolean? = runCatching {
        val pm = context.packageManager
        // Ask for both: some Android versions only fill in the older field
        // for a file that isn't installed yet.
        @Suppress("DEPRECATION")
        val flags = PackageManager.GET_SIGNATURES or
            (if (Build.VERSION.SDK_INT >= 28) PackageManager.GET_SIGNING_CERTIFICATES else 0)
        val newInfo = pm.getPackageArchiveInfo(apk.path, flags) ?: return@runCatching false
        if (newInfo.packageName != context.packageName) return@runCatching false
        val new = signers(newInfo)
        val old = signers(pm.getPackageInfo(context.packageName, flags))
        Log.i("veena", "update signers: new ${new?.size ?: "unknown"}, installed ${old?.size ?: "unknown"}, same ${new == old}")
        if (new == null || old == null) null else new == old
    }.getOrNull()

    private fun signers(info: android.content.pm.PackageInfo): Set<Signature>? {
        val current = if (Build.VERSION.SDK_INT >= 28) info.signingInfo?.apkContentsSigners else null
        @Suppress("DEPRECATION")
        return (current ?: info.signatures)?.toSet()?.takeIf { it.isNotEmpty() }
    }

    companion object {
        private const val LAST_CHECK = "last-check"
        /** The build whose APK is kept in the cache, waiting to install. */
        private const val DOWNLOADED = "downloaded"
        private const val DAY_MS = 24 * 60 * 60 * 1000L
    }
}
