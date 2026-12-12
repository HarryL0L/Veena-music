package dev.veena.app.ui

import android.content.Context
import android.media.AudioDeviceCallback
import android.media.AudioDeviceInfo
import android.media.AudioManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.size
import androidx.compose.material3.ExperimentalMaterial3ExpressiveApi
import androidx.compose.material3.Icon
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialShapes
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.toShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithCache
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawOutline
import androidx.compose.ui.graphics.drawscope.rotate
import androidx.compose.ui.graphics.drawscope.translate
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import dev.veena.app.R

/** How slowly the connection animation plays: raise it to study the motion. */
private const val PACE = 1f

/** How long a connection is shown in the player bar, in milliseconds. */
const val ARRIVAL_SHOWN_MS = 3400L


/** What was just connected for listening. */
enum class Listening { WIRED, HEADPHONES, EARBUDS }

/** One connection, with a fresh [id] so connecting the same thing twice shows twice. */
data class AudioArrival(val kind: Listening, val name: String?, val id: Long = System.nanoTime())

private val WIRED_TYPES = setOf(
    AudioDeviceInfo.TYPE_WIRED_HEADSET,
    AudioDeviceInfo.TYPE_WIRED_HEADPHONES,
    AudioDeviceInfo.TYPE_USB_HEADSET,
)

private val BLUETOOTH_TYPES = buildSet {
    add(AudioDeviceInfo.TYPE_BLUETOOTH_A2DP)
    add(AudioDeviceInfo.TYPE_BLUETOOTH_SCO)
    if (Build.VERSION.SDK_INT >= 31) add(AudioDeviceInfo.TYPE_BLE_HEADSET)
}

/** Android doesn't say earbuds or headphones without asking for more access, so go by the name. */
private val EARBUD_NAMES = Regex("bud|pods|earbud|\\btws\\b|ear ?fit|freeclip|liberty|elite", RegexOption.IGNORE_CASE)

/**
 * A name worth showing. The headphone jack has no real name: phones report
 * the driver's ("h2w") or the phone's own model, so it's left out.
 */
private fun nameOf(device: AudioDeviceInfo): String? {
    if (device.type == AudioDeviceInfo.TYPE_WIRED_HEADSET || device.type == AudioDeviceInfo.TYPE_WIRED_HEADPHONES) return null
    return device.productName?.toString()?.trim()?.takeIf { it.isNotEmpty() && it != Build.MODEL && !it.equals("h2w", ignoreCase = true) }
}

internal fun kindOf(type: Int, name: String?): Listening? = when (type) {
    in WIRED_TYPES -> Listening.WIRED
    in BLUETOOTH_TYPES -> if (name != null && EARBUD_NAMES.containsMatchIn(name)) Listening.EARBUDS else Listening.HEADPHONES
    else -> null
}

/**
 * Headphones or earbuds connected while Veena is open. Ones already
 * connected when the app opens don't count.
 */
@Composable
fun rememberAudioArrivals(): MutableState<AudioArrival?> {
    val context = LocalContext.current
    val arrival = remember { mutableStateOf<AudioArrival?>(null) }
    DisposableEffect(context) {
        val audio = context.getSystemService(Context.AUDIO_SERVICE) as AudioManager
        val already = audio.getDevices(AudioManager.GET_DEVICES_OUTPUTS).map { it.id }.toMutableSet()
        var last: Pair<String, Long>? = null
        val callback = object : AudioDeviceCallback() {
            override fun onAudioDevicesAdded(added: Array<out AudioDeviceInfo>) {
                // A Bluetooth headset arrives as two devices (music and calls): show it once.
                val device = added
                    .filter { it.isSink && it.id !in already }
                    .onEach { already += it.id }
                    .firstOrNull { kindOf(it.type, null) != null } ?: return
                val name = nameOf(device)
                val kind = kindOf(device.type, name) ?: return
                val key = "$kind $name"
                val now = System.currentTimeMillis()
                if (last?.first == key && now - last!!.second < 4000) return
                last = key to now
                arrival.value = AudioArrival(kind, name)
            }

            override fun onAudioDevicesRemoved(removed: Array<out AudioDeviceInfo>) {
                removed.forEach { already -= it.id }
            }
        }
        audio.registerAudioDeviceCallback(callback, Handler(Looper.getMainLooper()))
        onDispose { audio.unregisterAudioDeviceCallback(callback) }
    }
    return arrival
}

/** The icon for what was connected. */
internal fun Listening.icon(): Int = when (this) {
    Listening.WIRED -> R.drawable.ic_cable
    Listening.HEADPHONES -> R.drawable.ic_headphones
    Listening.EARBUDS -> R.drawable.ic_earbuds
}

/** Words for a message when nothing is playing. */
internal fun AudioArrival.sentence(): String = when (kind) {
    Listening.WIRED -> "Headphones plugged in"
    Listening.HEADPHONES, Listening.EARBUDS -> "Connected to ${name ?: "Bluetooth"}"
}

private fun AudioArrival.label(): String = name ?: when (kind) {
    Listening.WIRED -> "Wired"
    Listening.HEADPHONES -> "Bluetooth headphones"
    Listening.EARBUDS -> "Bluetooth earbuds"
}

/**
 * The artist line, which steps aside for a moment to name what was just
 * connected.
 */
@Composable
fun ArtistOrArrival(artist: String, arrival: AudioArrival?, style: TextStyle) {
    AnimatedContent(
        targetState = arrival,
        transitionSpec = {
            (slideInVertically(spring(Spring.DampingRatioNoBouncy, Spring.StiffnessMediumLow)) { it / 2 } + fadeIn(tween(220)))
                .togetherWith(slideOutVertically(tween(180)) { -it / 2 } + fadeOut(tween(120)))
        },
        contentKey = { it?.id },
        label = "artist",
    ) { shown ->
        if (shown == null) {
            Text(artist, maxLines = 1, overflow = TextOverflow.Ellipsis, style = style)
        } else {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                Icon(painterResource(shown.kind.icon()), contentDescription = null, modifier = Modifier.size(16.dp))
                Text(shown.label(), maxLines = 1, overflow = TextOverflow.Ellipsis, style = style.copy(fontWeight = FontWeight.SemiBold))
            }
        }
    }
}

/**
 * A small badge that springs onto the corner of the song's cover, in one of
 * Material's soft shapes, turning slowly while it's there.
 */
@OptIn(ExperimentalMaterial3ExpressiveApi::class)
@Composable
fun ArrivalBadge(arrival: AudioArrival?, ring: Color, modifier: Modifier = Modifier, size: Dp = 26.dp) {
    var shown by remember { mutableStateOf(arrival) }
    val grow = remember { Animatable(0f) }
    LaunchedEffect(arrival?.id) {
        if (arrival != null) {
            shown = arrival
            grow.snapTo(0f)
            grow.animateTo(1f, spring(0.45f, Spring.StiffnessLow / (PACE * PACE)))
        } else {
            grow.animateTo(0f, tween((220 * PACE).toInt()))
            shown = null
        }
    }
    val current = shown ?: return
    val turn by rememberInfiniteTransition(label = "badge").animateFloat(
        0f,
        360f,
        infiniteRepeatable(tween((16_000 * PACE).toInt(), easing = LinearEasing)),
        label = "turn",
    )
    val color = LocalContentColor.current
    val shape = MaterialShapes.Cookie4Sided.toShape()
    Box(
        modifier
            .size(size)
            .graphicsLayer {
                val g = grow.value
                scaleX = g
                scaleY = g
                rotationZ = (1f - g) * -70f
            }
            // Drawn rather than clipped: Android 8 can't clip to curvy outlines.
            .drawWithCache {
                val inner = shape.createOutline(this.size, layoutDirection, this)
                val ringWidth = 2.5.dp.toPx()
                val outerSize = androidx.compose.ui.geometry.Size(this.size.width + ringWidth * 2, this.size.height + ringWidth * 2)
                val outer = shape.createOutline(outerSize, layoutDirection, this)
                onDrawBehind {
                    rotate(turn) {
                        translate(-ringWidth, -ringWidth) { drawOutline(outer, ring) }
                        drawOutline(inner, color)
                    }
                }
            },
        contentAlignment = Alignment.Center,
    ) {
        Icon(painterResource(current.kind.icon()), contentDescription = null, modifier = Modifier.size(size * 0.62f), tint = ring)
    }
}
