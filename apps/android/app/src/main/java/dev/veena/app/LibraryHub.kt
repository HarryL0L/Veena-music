package dev.veena.app

import android.content.ContentResolver
import android.os.Build
import android.provider.MediaStore
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.veena_ffi.PlaylistInfo
import uniffi.veena_ffi.TrackInfo
import uniffi.veena_ffi.Veena
import uniffi.veena_ffi.WrappedInfo

/**
 * Liked songs, recently played and playlists, kept by the Rust core. The
 * screens follow these flows; every change goes through here so they stay
 * up to date.
 */
class LibraryHub(private val veena: Veena, player: PlayerHub) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    private val _liked = MutableStateFlow<List<TrackInfo>>(emptyList())
    val liked: StateFlow<List<TrackInfo>> = _liked.asStateFlow()

    private val _history = MutableStateFlow<List<TrackInfo>>(emptyList())
    val history: StateFlow<List<TrackInfo>> = _history.asStateFlow()

    private val _cached = MutableStateFlow<List<TrackInfo>>(emptyList())
    /** Songs kept on this device for offline listening. */
    val cached: StateFlow<List<TrackInfo>> = _cached.asStateFlow()

    private val _cacheBytes = MutableStateFlow(0L)
    val cacheBytes: StateFlow<Long> = _cacheBytes.asStateFlow()

    private val _playlists = MutableStateFlow<List<PlaylistInfo>>(emptyList())
    val playlists: StateFlow<List<PlaylistInfo>> = _playlists.asStateFlow()

    private val _files = MutableStateFlow<List<TrackInfo>>(emptyList())
    /** The music files on this phone (empty until access is allowed). */
    val files: StateFlow<List<TrackInfo>> = _files.asStateFlow()

    private val _scanning = MutableStateFlow(false)
    val scanning: StateFlow<Boolean> = _scanning.asStateFlow()

    /** This year on the device, and the years with listening counted. */
    suspend fun wrappedYears(): Pair<Int, List<Int>> =
        withContext(Dispatchers.IO) { veena.thisYear() to veena.wrappedYears() }

    /** A year of listening summed up. */
    suspend fun wrapped(year: Int): WrappedInfo = withContext(Dispatchers.IO) { veena.wrapped(year) }

    private var scanJob: Job? = null
    private var scannedAtStart = false

    /** Scan once when the app opens, not again each time the screen is rebuilt (turning the phone). Main thread. */
    fun scanFilesAtStart(resolver: ContentResolver) {
        if (scannedAtStart) return
        scannedAtStart = true
        scanFiles(resolver)
    }

    /**
     * Find the phone's music through Android's media library and let the
     * core read the files' tags and covers. Needs permission to read audio.
     * Main thread.
     */
    fun scanFiles(resolver: ContentResolver) {
        // One scan at a time; the one running already finds everything.
        if (scanJob?.isActive == true) return
        scanJob = scope.launch {
            _scanning.value = true
            try {
                val paths = mutableListOf<String>()
                @Suppress("DEPRECATION") // DATA is still the file path for reading.
                val column = MediaStore.Audio.Media.DATA
                resolver.query(
                    MediaStore.Audio.Media.EXTERNAL_CONTENT_URI,
                    arrayOf(column),
                    // Music only: Android 12 and later also mark voice
                    // recordings (the core leaves out the rest by folder
                    // and name).
                    if (Build.VERSION.SDK_INT >= 31) {
                        "${MediaStore.Audio.Media.IS_MUSIC} != 0 AND ${MediaStore.Audio.Media.IS_RECORDING} = 0"
                    } else {
                        "${MediaStore.Audio.Media.IS_MUSIC} != 0"
                    },
                    null,
                    "$column ASC",
                )?.use { cursor ->
                    val index = cursor.getColumnIndexOrThrow(column)
                    while (cursor.moveToNext()) cursor.getString(index)?.let(paths::add)
                }
                veena.setMusicFolders(paths)
                _files.value = veena.localTracks()
            } catch (e: SecurityException) {
                _files.value = emptyList()
            } finally {
                _scanning.value = false
            }
        }
    }

    /** The whole library as a backup file's text. Blocks. */
    fun exportBackup(): String = veena.exportLibrary()

    /**
     * Add a backup's songs and playlists; nothing here is removed. Returns
     * what was added, as a sentence. Blocks; throws if the file is wrong.
     */
    fun importBackup(text: String): String {
        val summary = veena.importLibrary(text)
        _liked.value = veena.liked()
        _history.value = veena.history()
        _playlists.value = veena.playlists()
        return summary
    }

    init {
        scope.launch {
            _liked.value = veena.liked()
            _playlists.value = veena.playlists()
            refreshCache()
        }
        // The core adds each song to the history when it starts.
        scope.launch {
            player.state
                .map { s -> s.current?.let { s.queue.getOrNull(it.toInt()) }?.let { "${it.kind}:${it.id}" } }
                .distinctUntilChanged()
                .collect {
                    delay(500)
                    _history.value = veena.history()
                    // A song is kept once it has streamed in full, usually
                    // by the time the next one starts.
                    refreshCache()
                }
        }
    }

    fun isLiked(track: TrackInfo) = _liked.value.any { it.kind == track.kind && it.id == track.id }

    fun toggleLike(track: TrackInfo) {
        val like = !isLiked(track)
        // Show the change at once; the core saves it in the background.
        _liked.value = if (like) listOf(track) + _liked.value else _liked.value.filterNot { it.kind == track.kind && it.id == track.id }
        scope.launch {
            veena.setLiked(track, like)
            _liked.value = veena.liked()
        }
    }

    fun clearHistory() = change { clearHistory() }

    /** Take one song out of Recently played; it disappears at once. */
    fun removeFromHistory(track: TrackInfo) {
        _history.value = _history.value.filterNot { it.kind == track.kind && it.id == track.id }
        change { removeFromHistory(track) }
    }

    fun isCached(track: TrackInfo) = _cached.value.any { it.kind == track.kind && it.id == track.id }

    fun clearCache() {
        scope.launch {
            veena.clearCache()
            refreshCache()
        }
    }

    fun removeFromCache(track: TrackInfo) {
        scope.launch {
            veena.removeFromCache(track)
            refreshCache()
        }
    }

    /** Re-read the kept songs (after a song finishes or the size limit changes). */
    fun refreshCache() {
        scope.launch {
            _cached.value = veena.cachedTracks()
            _cacheBytes.value = veena.cacheUsageBytes().toLong()
        }
    }

    suspend fun playlistTracks(id: String): List<TrackInfo> = withContext(Dispatchers.IO) { veena.playlistTracks(id) }

    /** Create a playlist, optionally with a first song; returns its id. */
    suspend fun createPlaylist(name: String, first: TrackInfo? = null): String = withContext(Dispatchers.IO) {
        val id = veena.createPlaylist(name)
        first?.let { veena.addToPlaylist(id, it) }
        _playlists.value = veena.playlists()
        id
    }

    fun renamePlaylist(id: String, name: String) = change { renamePlaylist(id, name) }
    fun deletePlaylist(id: String) = change { deletePlaylist(id) }
    fun addToPlaylist(id: String, track: TrackInfo) = change { addToPlaylist(id, track) }
    fun removeFromPlaylist(id: String, index: Int) = change { removePlaylistEntry(id, index) }

    private fun Veena.removePlaylistEntry(id: String, index: Int) = removeFromPlaylist(id, index.toUInt())

    /** Run a library change in the background, then refresh what it affects. */
    private fun change(block: Veena.() -> Unit) {
        scope.launch {
            veena.block()
            _playlists.value = veena.playlists()
            _history.value = veena.history()
        }
    }
}
