package dev.veena.app.ui

import android.content.Context
import android.media.AudioDeviceCallback
import android.media.AudioDeviceInfo
import android.media.AudioManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.material3.MaterialTheme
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
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.rotate
import androidx.compose.ui.graphics.drawscope.scale
import androidx.compose.ui.graphics.drawscope.translate
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.drawText
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.dp
import kotlin.math.PI
import kotlin.math.atan2
import kotlin.math.cos
import kotlin.math.exp
import kotlin.math.pow
import kotlin.math.sin
import kotlin.random.Random

/** How slowly the connection animation plays: raise it to study the motion. */
private const val PACE = 1f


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

/** How long the whole thing lasts, in seconds. */
private const val TOTAL = 3.4f

/** Where the icon sits, and where the string is plucked, as a share of its length. */
private const val ICON_AT = 0.1f
private const val PLUCK_AT = 0.3f

/** The string is plucked at this moment, once whatever was connected has arrived. */
private fun pluckTime(kind: Listening) = if (kind == Listening.WIRED) 0.62f else 0.66f

/**
 * Something to listen with was just connected: a string across the top of
 * the screen forms (from the cable, or from a scatter of signal), the
 * headphones or earbuds land on it, and it's plucked like a veena's string.
 * Everything is drawn from one clock, so nothing recomposes while it plays.
 */
@Composable
fun AudioArrivalOverlay(arrival: AudioArrival?, onDone: () -> Unit, modifier: Modifier = Modifier) {
    val current = arrival ?: return
    val context = LocalContext.current
    val still = remember { prefersStill(context) }
    var time by remember(current.id) { mutableFloatStateOf(0f) }
    LaunchedEffect(current.id) {
        val start = withFrameNanos { it }
        while (time < TOTAL) {
            val now = withFrameNanos { it }
            time = (now - start) / 1e9f / PACE
        }
        onDone()
    }
    val colors = MaterialTheme.colorScheme
    val measurer = rememberTextMeasurer()
    val titleStyle = MaterialTheme.typography.titleMedium.copy(color = colors.onSurface)
    val nameStyle = MaterialTheme.typography.bodyMedium.copy(color = colors.onSurfaceVariant)
    val title = when (current.kind) {
        Listening.WIRED -> "Headphones plugged in"
        Listening.HEADPHONES -> "Headphones connected"
        Listening.EARBUDS -> "Earbuds connected"
    }
    val name = current.name ?: if (current.kind == Listening.WIRED) "Wired" else "Bluetooth"
    val motes = remember(current.id) { Motes(Random(current.id)) }
    val string = remember { Path() }
    Canvas(modifier.fillMaxWidth().statusBarsPadding().height(112.dp)) {
        val t = time
        val enter = ease((t / 0.3f).coerceIn(0f, 1f))
        val exit = ease(((t - (TOTAL - 0.7f)) / 0.7f).coerceIn(0f, 1f))
        val alpha = 1f - exit
        // A soft veil so the words read over anything.
        drawRect(
            Brush.verticalGradient(
                0f to colors.surface.copy(alpha = 0.94f * enter * alpha),
                0.7f to colors.surface.copy(alpha = 0.75f * enter * alpha),
                1f to Color.Transparent,
            ),
        )
        val left = 24.dp.toPx()
        val right = size.width - 24.dp.toPx()
        val y0 = size.height - 30.dp.toPx()
        val vibe = Vibration(t - pluckTime(current.kind), amplitude = if (still) 0f else 14.dp.toPx())
        fun xAt(u: Float) = left + (right - left) * u
        fun yAt(u: Float) = y0 + vibe.at(u)

        val iconSize = 30.dp.toPx()
        // How far along the string is drawn: the cable arrives from the right; the
        // string pulls back into the icon as it leaves.
        val reach = 1f - exit * (1f - ICON_AT)
        val sag: (Float) -> Float
        val drawnTo: Float
        if (current.kind == Listening.WIRED) {
            val travel = if (still) 1f else ((t - 0.1f) / 0.5f).coerceIn(0f, 1f)
            val p = 1f - (1f - travel).pow(3)
            // The cable hangs loose as it comes in, then snaps tight.
            val slack = 18.dp.toPx() * (1f - p)
            sag = { u -> slack * sin(PI.toFloat() * ((u - ICON_AT) / (1f - ICON_AT)).coerceIn(0f, 1f)) }
            drawnTo = 1f
            val from = 1f - (1f - ICON_AT) * p
            stringPath(string, from, reach, ::xAt) { u -> yAt(u) + sag(u) }
            drawString(string, colors.primary, colors.tertiary, alpha, left, right)
            if (p < 1f) drawJack(Offset(xAt(from), yAt(from) + sag(from)), colors.primary, colors.onSurface, iconSize)
        } else {
            sag = { 0f }
            drawnTo = reach
            // Signal motes gather into the string, starting near the icon.
            val formed = if (still) 1f else ((t - 0.42f) / 0.2f).coerceIn(0f, 1f)
            if (formed < 1f) {
                for (i in 0 until motes.count) {
                    val u = motes.u[i]
                    val q = ease(((t - 0.05f - u * 0.3f) / 0.35f).coerceIn(0f, 1f))
                    val target = Offset(xAt(u), yAt(u))
                    val from = target + Offset(motes.dx[i] * 60.dp.toPx(), motes.dy[i] * 34.dp.toPx())
                    val at = from + (target - from) * q
                    drawCircle(colors.primary.copy(alpha = q * (1f - formed) * alpha), 2.2.dp.toPx(), at)
                }
            }
            stringPath(string, 0f, drawnTo, ::xAt, ::yAt)
            drawString(string, colors.primary, colors.tertiary, alpha * formed, left, right)
        }

        // The icon rides the string.
        val iconU = ICON_AT
        val iconPos = Offset(xAt(iconU), yAt(iconU) + sag(iconU))
        val iconScale = (1f - 0.35f * exit)
        when (current.kind) {
            Listening.WIRED, Listening.HEADPHONES -> {
                val drop = if (current.kind == Listening.HEADPHONES && !still) {
                    val d = ((t - 0.3f) / 0.4f).coerceIn(0f, 1f)
                    (1f - backOut(d)) * -26.dp.toPx() to d
                } else 0f to 1f
                val pop = if (current.kind == Listening.WIRED) enter else drop.second
                translate(iconPos.x - iconSize / 2, iconPos.y - iconSize * 0.72f + drop.first) {
                    scale(iconScale * (0.5f + 0.5f * pop), Offset(iconSize / 2, iconSize * 0.72f)) {
                        drawHeadphones(iconSize, colors.onSurface.copy(alpha = alpha * pop.coerceIn(0f, 1f)))
                    }
                }
                // A ring where the cable clicks in.
                val click = t - 0.6f
                if (current.kind == Listening.WIRED && click in 0f..0.45f && !still) {
                    val c = click / 0.45f
                    drawCircle(
                        colors.primary.copy(alpha = (1f - c) * alpha),
                        radius = iconSize * (0.3f + 0.9f * ease(c)),
                        center = iconPos,
                        style = Stroke(2.dp.toPx()),
                    )
                }
            }
            Listening.EARBUDS -> {
                // Two buds slide in along the string from either end and meet.
                val g = if (still) 1f else ((t - 0.2f) / 0.46f).coerceIn(0f, 1f)
                val e = backOut(g)
                val uA = 0f + (iconU - 0.03f) * e
                val uB = 1f - (1f - iconU - 0.03f) * e
                for ((u, mirrored) in listOf(uA to false, uB to true)) {
                    val pos = Offset(xAt(u), yAt(u))
                    val slope = vibe.slope(u) / (right - left)
                    val tilt = Math.toDegrees(atan2(slope, 1f).toDouble()).toFloat()
                    scale(iconScale, pos) {
                        drawEarbud(pos - Offset(0f, iconSize * 0.3f), iconSize, colors.onSurface.copy(alpha = alpha * ease(g * 3f).coerceIn(0f, 1f)), mirrored, tilt)
                    }
                }
            }
        }

        // The words, rising in once it has landed.
        val words = ease(((t - 0.35f) / 0.4f).coerceIn(0f, 1f)) * alpha
        if (words > 0f) {
            val textLeft = xAt(ICON_AT) + iconSize
            val width = (right - textLeft).toInt().coerceAtLeast(1)
            val rise = (1f - words) * 8.dp.toPx()
            val top = y0 - 64.dp.toPx() + rise
            val titleLayout = measurer.measure(title, titleStyle, maxLines = 1, overflow = TextOverflow.Ellipsis, constraints = Constraints(maxWidth = width))
            val nameLayout = measurer.measure(name, nameStyle, maxLines = 1, overflow = TextOverflow.Ellipsis, constraints = Constraints(maxWidth = width))
            drawText(titleLayout, topLeft = Offset(textLeft, top), alpha = words)
            drawText(nameLayout, topLeft = Offset(textLeft, top + titleLayout.size.height), alpha = words)
        }
    }
}

/** Fixed scatter for the signal motes. */
private class Motes(r: Random) {
    val count = 44
    val u = FloatArray(count) { it / (count - 1f) }
    val dx = FloatArray(count) { r.nextFloat() * 2f - 1f }
    val dy = FloatArray(count) { r.nextFloat() * 2f - 1f }
}

/**
 * A string plucked at [PLUCK_AT]: the sum of its overtones, each fading
 * faster than the one below, so it rings like a real string.
 */
private class Vibration(private val since: Float, amplitude: Float) {
    private val gain: Float
    init {
        var peak = 0f
        for (k in 1..HARMONICS) peak += sin(k * PI.toFloat() * PLUCK_AT).pow(2) / (k * k)
        gain = if (since <= 0f) 0f else amplitude * exp(-since / 0.75f) / peak
    }

    private fun term(k: Int): Float =
        sin(k * PI.toFloat() * PLUCK_AT) / (k * k) *
            cos(2f * PI.toFloat() * FUNDAMENTAL * k * since) * exp(-(k - 1) * since / 0.35f)

    fun at(u: Float): Float {
        if (gain == 0f) return 0f
        var y = 0f
        for (k in 1..HARMONICS) y += term(k) * sin(k * PI.toFloat() * u)
        return y * gain
    }

    /** How steep the string is at [u], per unit of length. */
    fun slope(u: Float): Float {
        if (gain == 0f) return 0f
        var d = 0f
        for (k in 1..HARMONICS) d += term(k) * k * PI.toFloat() * cos(k * PI.toFloat() * u)
        return d * gain
    }

    companion object {
        const val HARMONICS = 7
        /** Slow enough to see: about two and a half swings a second. */
        const val FUNDAMENTAL = 2.4f
    }
}

private fun stringPath(path: Path, from: Float, to: Float, x: (Float) -> Float, y: (Float) -> Float) {
    path.reset()
    if (to <= from) return
    val steps = 72
    for (i in 0..steps) {
        val u = from + (to - from) * i / steps
        if (i == 0) path.moveTo(x(u), y(u)) else path.lineTo(x(u), y(u))
    }
}

private fun DrawScope.drawString(path: Path, from: Color, to: Color, alpha: Float, left: Float, right: Float) {
    if (alpha <= 0f) return
    val brush = Brush.horizontalGradient(listOf(from, to), startX = left, endX = right)
    drawPath(path, brush, alpha = 0.18f * alpha, style = Stroke(7.dp.toPx(), cap = StrokeCap.Round, join = StrokeJoin.Round))
    drawPath(path, brush, alpha = alpha, style = Stroke(2.4.dp.toPx(), cap = StrokeCap.Round, join = StrokeJoin.Round))
}

/** The plug at the end of an arriving cable, pointing the way it travels (left). */
private fun DrawScope.drawJack(tip: Offset, body: Color, ring: Color, s: Float) {
    drawRoundRect(body, Offset(tip.x, tip.y - s * 0.12f), Size(s * 0.42f, s * 0.24f), CornerRadius(s * 0.06f))
    drawRoundRect(ring, Offset(tip.x - s * 0.2f, tip.y - s * 0.05f), Size(s * 0.24f, s * 0.1f), CornerRadius(s * 0.05f))
}

private fun ease(x: Float) = 1f - (1f - x).pow(3)

/** Overshoots a little, then settles. */
private fun backOut(x: Float): Float {
    val c = 1.9f
    val p = x - 1f
    return 1f + (c + 1f) * p * p * p + c * p * p
}

private fun prefersStill(context: Context): Boolean = android.provider.Settings.Global.getFloat(
    context.contentResolver,
    android.provider.Settings.Global.ANIMATOR_DURATION_SCALE,
    1f,
) == 0f

private fun DrawScope.drawHeadphones(s: Float, color: Color) {
    drawArc(
        color,
        startAngle = 180f,
        sweepAngle = 180f,
        useCenter = false,
        topLeft = Offset(s * 0.2f, s * 0.18f),
        size = Size(s * 0.6f, s * 0.6f),
        style = Stroke(s * 0.08f, cap = StrokeCap.Round),
    )
    val cup = Size(s * 0.17f, s * 0.3f)
    val corner = CornerRadius(s * 0.07f)
    drawRoundRect(color, Offset(s * 0.165f, s * 0.48f), cup, corner)
    drawRoundRect(color, Offset(s * 0.665f, s * 0.48f), cup, corner)
}

private fun DrawScope.drawEarbud(at: Offset, s: Float, color: Color, mirrored: Boolean, tilt: Float) {
    translate(at.x, at.y) {
        rotate(tilt + if (mirrored) -14f else 14f, Offset.Zero) {
            // The stem, then the round part that sits in the ear.
            val dir = if (mirrored) 1f else -1f
            drawRoundRect(color, Offset(-s * 0.06f + dir * s * 0.03f, 0f), Size(s * 0.12f, s * 0.42f), CornerRadius(s * 0.06f))
            drawCircle(color, radius = s * 0.17f, center = Offset(-dir * s * 0.03f, 0f))
        }
    }
}
