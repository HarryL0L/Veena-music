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
import androidx.compose.foundation.Canvas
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
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithCache
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawOutline
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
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
import kotlin.math.pow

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
                val name = device.productName?.toString()?.takeIf { it.isNotBlank() && it != Build.MODEL }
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

/**
 * Light running along the progress line: one pulse down a cable, a few
 * packets for Bluetooth, or one from each end for earbuds that meet in the
 * middle. Drawn from one clock, so nothing else redraws while it runs.
 */
@Composable
fun ArrivalPulse(arrival: AudioArrival?, ring: Color, modifier: Modifier = Modifier) {
    val current = arrival ?: return
    var time by remember(current.id) { mutableFloatStateOf(0f) }
    LaunchedEffect(current.id) {
        val start = withFrameNanos { it }
        while (time < PULSE_SECONDS) {
            val now = withFrameNanos { it }
            time = (now - start) / 1e9f / PACE
        }
    }
    // The bar's own text colour stands out on both parts of the line; a rim
    // of the bar's colour keeps it apart from the light part.
    val core = LocalContentColor.current
    val glow = core
    val rim = ring
    Canvas(modifier) {
        val t = time
        if (t >= PULSE_SECONDS) return@Canvas
        val y = size.height / 2
        val w = size.width
        when (current.kind) {
            Listening.WIRED -> comet(ease(window(t, 0.15f, 1.1f)) * w, y, +1f, core, glow, rim, fade(t, 0.15f, 1.25f))
            Listening.HEADPHONES -> for (i in 0 until 3) {
                val from = 0.15f + i * 0.2f
                packet(easeInOut(window(t, from, 0.85f)) * w, y, core, glow, rim, fade(t, from, from + 0.85f))
            }
            Listening.EARBUDS -> {
                val meet = ease(window(t, 0.15f, 0.75f))
                val a = fade(t, 0.15f, 0.9f)
                comet(meet * w / 2, y, +1f, core, glow, rim, a)
                comet(w - meet * w / 2, y, -1f, core, glow, rim, a)
                val burst = window(t, 0.85f, 0.6f)
                if (burst > 0f && burst < 1f) {
                    drawCircle(
                        glow.copy(alpha = (1f - burst) * 0.9f),
                        radius = 4.dp.toPx() + 14.dp.toPx() * ease(burst),
                        center = Offset(w / 2, y),
                        style = Stroke(2.dp.toPx()),
                    )
                    drawCircle(rim.copy(alpha = 1f - burst), radius = 6.5.dp.toPx() * (1f - burst), center = Offset(w / 2, y))
                    drawCircle(core.copy(alpha = 1f - burst), radius = 4.5.dp.toPx() * (1f - burst), center = Offset(w / 2, y))
                }
            }
        }
    }
}

private const val PULSE_SECONDS = 1.8f

/** How far through [length] seconds starting at [from] we are, 0 to 1. */
private fun window(t: Float, from: Float, length: Float) = ((t - from) / length).coerceIn(0f, 1f)

/** Fades in quickly at [from] and out towards [to]. */
private fun fade(t: Float, from: Float, to: Float): Float {
    val inn = ((t - from) / 0.12f).coerceIn(0f, 1f)
    val out = ((to - t) / 0.25f).coerceIn(0f, 1f)
    return inn * out
}

private fun ease(x: Float) = 1f - (1f - x).pow(3)

private fun easeInOut(x: Float) = if (x < 0.5f) 4f * x * x * x else 1f - (-2f * x + 2f).pow(3) / 2f

/** A bright head with a tail behind it; [dir] is +1 moving right, -1 moving left. */
private fun DrawScope.comet(x: Float, y: Float, dir: Float, core: Color, glow: Color, rim: Color, alpha: Float) {
    if (alpha <= 0f) return
    val tail = 64.dp.toPx()
    drawCircle(Brush.radialGradient(listOf(glow.copy(alpha = 0.35f * alpha), Color.Transparent), Offset(x, y), 16.dp.toPx()), 16.dp.toPx(), Offset(x, y))
    drawLine(
        Brush.horizontalGradient(listOf(core.copy(alpha = 0f), core.copy(alpha = 0.9f * alpha)), startX = x - dir * tail, endX = x),
        Offset(x - dir * tail, y),
        Offset(x, y),
        strokeWidth = 5.dp.toPx(),
        cap = StrokeCap.Round,
    )
    drawCircle(rim.copy(alpha = alpha), 6.5.dp.toPx(), Offset(x, y))
    drawCircle(core.copy(alpha = alpha), 4.5.dp.toPx(), Offset(x, y))
}

/** A short bright dash, for Bluetooth's packets. */
private fun DrawScope.packet(x: Float, y: Float, core: Color, glow: Color, rim: Color, alpha: Float) {
    if (alpha <= 0f) return
    val half = 8.dp.toPx()
    drawCircle(Brush.radialGradient(listOf(glow.copy(alpha = 0.3f * alpha), Color.Transparent), Offset(x, y), 15.dp.toPx()), 15.dp.toPx(), Offset(x, y))
    drawLine(rim.copy(alpha = alpha), Offset(x - half, y), Offset(x + half, y), strokeWidth = 9.dp.toPx(), cap = StrokeCap.Round)
    drawLine(core.copy(alpha = alpha), Offset(x - half, y), Offset(x + half, y), strokeWidth = 5.dp.toPx(), cap = StrokeCap.Round)
}
