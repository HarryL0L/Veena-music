package dev.veena.app.playback

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.os.Bundle
import androidx.core.content.ContextCompat
import androidx.media3.common.util.UnstableApi
import androidx.media3.session.CommandButton
import androidx.media3.session.MediaSession
import androidx.media3.session.SessionCommand
import androidx.media3.session.SessionResult
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture
import androidx.media3.session.MediaSessionService
import dev.veena.app.MainActivity
import dev.veena.app.PlayerHub
import dev.veena.app.VeenaApp
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import uniffi.veena_ffi.PlayState
import uniffi.veena_ffi.RepeatMode

/**
 * Keeps Veena playing when the app is in the background, and puts the
 * controls in the notification, on the lock screen and on headphones.
 */
@UnstableApi
class PlaybackService : MediaSessionService() {
    private var session: MediaSession? = null
    private lateinit var hub: PlayerHub
    private lateinit var audio: AudioManager
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)

    private var hasFocus = false
    private var pausedByFocusLoss = false
    private var ducked = false
    private var volumeBeforeDuck = 1f
    private var noisyRegistered = false

    override fun onCreate() {
        super.onCreate()
        hub = (application as VeenaApp).hub
        audio = getSystemService(AudioManager::class.java)
        val openApp = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        session = MediaSession.Builder(this, VeenaSessionPlayer(hub))
            .setSessionActivity(openApp)
            .setCallback(ShuffleRepeatCallback())
            .setMediaButtonPreferences(buttons(hub.state.value.shuffle, hub.state.value.repeat))
            .build()

        scope.launch {
            hub.state.map { it.state }.distinctUntilChanged().collect(::onPlayState)
        }
        scope.launch {
            hub.state.map { it.shuffle to it.repeat }.distinctUntilChanged().collect { (shuffle, repeat) ->
                session?.setMediaButtonPreferences(buttons(shuffle, repeat))
            }
        }
    }

    override fun onGetSession(controllerInfo: MediaSession.ControllerInfo): MediaSession? = session

    override fun onDestroy() {
        scope.cancel()
        setNoisyReceiver(false)
        abandonFocus()
        session?.run {
            player.release()
            release()
        }
        session = null
        super.onDestroy()
    }

    // ------------------------------------- Shuffle and repeat buttons

    /**
     * The notification and lock screen show play, previous and next on
     * their own; shuffle and repeat need buttons of their own, which show
     * what is on now.
     */
    private fun buttons(shuffle: Boolean, repeat: RepeatMode): List<CommandButton> = listOf(
        CommandButton.Builder(if (shuffle) CommandButton.ICON_SHUFFLE_ON else CommandButton.ICON_SHUFFLE_OFF)
            .setDisplayName(if (shuffle) "Shuffle is on" else "Shuffle is off")
            .setSessionCommand(SHUFFLE)
            .build(),
        CommandButton.Builder(
            when (repeat) {
                RepeatMode.OFF -> CommandButton.ICON_REPEAT_OFF
                RepeatMode.ALL -> CommandButton.ICON_REPEAT_ALL
                RepeatMode.ONE -> CommandButton.ICON_REPEAT_ONE
            },
        )
            .setDisplayName(
                when (repeat) {
                    RepeatMode.OFF -> "Repeat is off"
                    RepeatMode.ALL -> "Repeating the queue"
                    RepeatMode.ONE -> "Repeating this song"
                },
            )
            .setSessionCommand(REPEAT)
            .build(),
    )

    private inner class ShuffleRepeatCallback : MediaSession.Callback {
        override fun onConnect(
            session: MediaSession,
            controller: MediaSession.ControllerInfo,
        ): MediaSession.ConnectionResult =
            MediaSession.ConnectionResult.AcceptedResultBuilder(session)
                .setAvailableSessionCommands(
                    MediaSession.ConnectionResult.DEFAULT_SESSION_COMMANDS.buildUpon()
                        .add(SHUFFLE)
                        .add(REPEAT)
                        .build(),
                )
                .build()

        override fun onCustomCommand(
            session: MediaSession,
            controller: MediaSession.ControllerInfo,
            customCommand: SessionCommand,
            args: Bundle,
        ): ListenableFuture<SessionResult> {
            val now = hub.state.value
            when (customCommand.customAction) {
                SHUFFLE.customAction -> hub.send { setShuffle(!now.shuffle) }
                REPEAT.customAction -> hub.send {
                    setRepeat(
                        when (now.repeat) {
                            RepeatMode.OFF -> RepeatMode.ALL
                            RepeatMode.ALL -> RepeatMode.ONE
                            RepeatMode.ONE -> RepeatMode.OFF
                        },
                    )
                }
                else -> return super.onCustomCommand(session, controller, customCommand, args)
            }
            return Futures.immediateFuture(SessionResult(SessionResult.RESULT_SUCCESS))
        }
    }

    private companion object {
        val SHUFFLE = SessionCommand("dev.veena.app.SHUFFLE", Bundle.EMPTY)
        val REPEAT = SessionCommand("dev.veena.app.REPEAT", Bundle.EMPTY)
    }

    // ---------------------------------------------------------- Audio focus

    private val focusRequest by lazy {
        AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build(),
            )
            .setWillPauseWhenDucked(false)
            .setOnAudioFocusChangeListener(::onFocusChange)
            .build()
    }

    private fun onPlayState(state: PlayState) {
        when (state) {
            PlayState.PLAYING, PlayState.LOADING -> {
                if (!hasFocus) {
                    hasFocus = audio.requestAudioFocus(focusRequest) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED
                    // Granted here comes without a GAIN call, so undo a duck now.
                    if (hasFocus) unduck()
                }
                setNoisyReceiver(true)
            }
            PlayState.PAUSED -> setNoisyReceiver(false)
            PlayState.STOPPED -> {
                setNoisyReceiver(false)
                abandonFocus()
            }
        }
    }

    /** Another app wants to play sound (a call, a video, directions). */
    private fun onFocusChange(change: Int) {
        val playing = hub.state.value.state.let { it == PlayState.PLAYING || it == PlayState.LOADING }
        when (change) {
            AudioManager.AUDIOFOCUS_LOSS -> {
                hasFocus = false
                pausedByFocusLoss = false
                unduck()
                hub.send { pause() }
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> {
                if (playing) {
                    pausedByFocusLoss = true
                    hub.send { pause() }
                }
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> {
                if (playing && !ducked) {
                    ducked = true
                    volumeBeforeDuck = hub.state.value.volume
                    hub.send { setVolume(volumeBeforeDuck * 0.3f) }
                }
            }
            AudioManager.AUDIOFOCUS_GAIN -> {
                hasFocus = true
                unduck()
                if (pausedByFocusLoss) {
                    pausedByFocusLoss = false
                    hub.send { playCurrent() }
                }
            }
        }
    }

    /** Put the volume back after ducking for another app. */
    private fun unduck() {
        if (ducked) {
            ducked = false
            hub.send { setVolume(volumeBeforeDuck) }
        }
    }

    private fun abandonFocus() {
        if (hasFocus) audio.abandonAudioFocusRequest(focusRequest)
        hasFocus = false
    }

    // ------------------------------------------- Headphones unplugged

    private val noisyReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action == AudioManager.ACTION_AUDIO_BECOMING_NOISY) hub.send { pause() }
        }
    }

    private fun setNoisyReceiver(on: Boolean) {
        if (on == noisyRegistered) return
        if (on) {
            ContextCompat.registerReceiver(
                this,
                noisyReceiver,
                IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY),
                ContextCompat.RECEIVER_NOT_EXPORTED,
            )
        } else {
            unregisterReceiver(noisyReceiver)
        }
        noisyRegistered = on
    }
}
