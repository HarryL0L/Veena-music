package dev.veena.app.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.veena.app.PlayerViewModel
import dev.veena.app.R
import kotlinx.coroutines.launch
import uniffi.veena_ffi.TopGroupInfo
import uniffi.veena_ffi.WrappedInfo
import java.text.SimpleDateFormat
import java.util.Calendar
import java.util.Date
import java.util.Locale

private val MONTHS = listOf(
    "January", "February", "March", "April", "May", "June",
    "July", "August", "September", "October", "November", "December",
)
private val TIMES = listOf("Morning", "Afternoon", "Evening", "Night")
private val LISTENERS = listOf(
    "You're a morning person", "You're an afternoon listener", "You're an evening listener", "You're a night owl",
)

private fun thousands(n: Long) = "%,d".format(n)
private fun count(n: Long, one: String, many: String) = if (n == 1L) "1 $one" else "${thousands(n)} $many"

/** Says when counting started, if that was well into the year. */
private fun sinceNote(w: WrappedInfo): String? {
    if (w.since == 0UL) return null
    val date = Date(w.since.toLong() * 1000)
    val calendar = Calendar.getInstance().apply { time = date }
    if (calendar.get(Calendar.YEAR) != w.year || calendar.get(Calendar.DAY_OF_YEAR) <= 7) return null
    val day = SimpleDateFormat("d MMMM", Locale.getDefault()).format(date)
    return "Counted since $day. Songs played before then weren't counted."
}

/** A year of listening, as cards to swipe through. */
@Composable
fun WrappedScreen(viewModel: PlayerViewModel, onBack: () -> Unit) {
    var years by remember { mutableStateOf(emptyList<Int>()) }
    var year by remember { mutableStateOf<Int?>(null) }
    var wrapped by remember { mutableStateOf<WrappedInfo?>(null) }
    LaunchedEffect(Unit) {
        val (now, counted) = viewModel.library.wrappedYears()
        years = (listOf(now) + counted).distinct().sortedDescending()
        year = now
    }
    LaunchedEffect(year) {
        year?.let { wrapped = viewModel.library.wrapped(it) }
    }
    val w = wrapped
    ArtworkTheme(w?.topSongs?.firstOrNull()?.track?.artwork) {
        Surface(Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
            Column(Modifier.fillMaxSize()) {
                Row(Modifier.fillMaxWidth().padding(8.dp), verticalAlignment = Alignment.CenterVertically) {
                    IconButton(onClick = onBack) { Icon(painterResource(R.drawable.ic_arrow_back), contentDescription = "Back") }
                    Text(
                        "Wrapped",
                        style = MaterialTheme.typography.titleLarge,
                        fontWeight = FontWeight.Bold,
                        modifier = Modifier.weight(1f),
                    )
                }
                if (years.size > 1) {
                    Row(
                        Modifier.horizontalScroll(rememberScrollState()).padding(horizontal = 16.dp),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        years.forEach { y ->
                            FilterChip(selected = y == year, onClick = { year = y }, label = { Text("$y") })
                        }
                    }
                }
                if (w != null) {
                    WrappedPages(
                        w,
                        onPlay = { index -> viewModel.playList(w.topSongs.map { it.track }, index) },
                        onShuffle = { viewModel.shuffleList(w.topSongs.map { it.track }) },
                        modifier = Modifier.weight(1f),
                    )
                }
                Spacer(Modifier.height(LocalMiniPlayerSpace.current))
            }
        }
    }
}

@Composable
private fun WrappedPages(w: WrappedInfo, onPlay: (Int) -> Unit, onShuffle: () -> Unit, modifier: Modifier) {
    val empty = w.plays == 0U && w.minutes == 0UL
    val pages: List<@Composable ColumnScope.() -> Unit> = if (empty) {
        listOf({ IntroCard(w, empty = true) })
    } else {
        buildList {
            add { IntroCard(w, empty = false) }
            add { TopSongsCard(w, onPlay) }
            if (w.topArtists.isNotEmpty()) add { GroupsCard("Your top artists", w.topArtists, round = true) }
            if (w.topAlbums.isNotEmpty()) add { GroupsCard("Your top albums", w.topAlbums, round = false) }
            add { MonthsCard(w) }
            add { TimesCard(w) }
            add { PlayCard(w, onPlay, onShuffle) }
        }
    }
    val pager = rememberPagerState { pages.size }
    val scope = rememberCoroutineScope()
    Column(modifier) {
        HorizontalPager(
            state = pager,
            contentPadding = PaddingValues(horizontal = 24.dp),
            pageSpacing = 12.dp,
            modifier = Modifier.weight(1f),
        ) { page ->
            Surface(
                Modifier.fillMaxSize().padding(vertical = 12.dp),
                shape = RoundedCornerShape(32.dp),
                color = MaterialTheme.colorScheme.primaryContainer,
            ) {
                Column(
                    Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(24.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                    content = pages[page],
                )
            }
        }
        // Which card is showing; tap a dot to go there.
        if (pages.size > 1) {
            Row(
                Modifier.fillMaxWidth().padding(bottom = 8.dp),
                horizontalArrangement = Arrangement.Center,
            ) {
                repeat(pages.size) { i ->
                    val on = i == pager.currentPage
                    Box(
                        Modifier
                            .padding(4.dp)
                            .size(width = if (on) 20.dp else 8.dp, height = 8.dp)
                            .clip(CircleShape)
                            .background(if (on) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.outlineVariant)
                            .clickable { scope.launch { pager.animateScrollToPage(i) } },
                    )
                }
            }
        }
    }
}

@Composable
private fun Kicker(text: String) {
    Text(
        text,
        color = MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = 0.75f),
        style = MaterialTheme.typography.titleSmall,
        fontWeight = FontWeight.Bold,
    )
}

@Composable
private fun Headline(text: String) {
    Text(
        text,
        color = MaterialTheme.colorScheme.onPrimaryContainer,
        style = MaterialTheme.typography.headlineMedium,
        fontWeight = FontWeight.ExtraBold,
    )
}

@Composable
private fun ColumnScope.IntroCard(w: WrappedInfo, empty: Boolean) {
    Spacer(Modifier.weight(1f))
    Kicker("Your ${w.year} in music")
    Text(
        thousands(w.minutes.toLong()),
        color = MaterialTheme.colorScheme.onPrimaryContainer,
        fontSize = 84.sp,
        lineHeight = 88.sp,
        fontWeight = FontWeight.Black,
    )
    Text("minutes listened", color = MaterialTheme.colorScheme.onPrimaryContainer, style = MaterialTheme.typography.titleLarge)
    if (empty) {
        Text(
            "Nothing counted for ${w.year} yet. Veena counts the songs you play from now on, so come back after a few.",
            color = MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = 0.8f),
        )
    } else {
        Text(
            listOf(
                count(w.songs.toLong(), "song", "songs"),
                count(w.artists.toLong(), "artist", "artists"),
                count(w.plays.toLong(), "play", "plays"),
            ).joinToString(" · "),
            color = MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = 0.8f),
            style = MaterialTheme.typography.titleMedium,
        )
    }
    sinceNote(w)?.let {
        Text(it, color = MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = 0.7f), style = MaterialTheme.typography.bodySmall)
    }
    Spacer(Modifier.weight(1f))
    if (!empty) {
        Text(
            "Swipe to see your top songs →",
            color = MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = 0.7f),
            style = MaterialTheme.typography.labelLarge,
        )
    }
}

@Composable
private fun ColumnScope.TopSongsCard(w: WrappedInfo, onPlay: (Int) -> Unit) {
    val top = w.topSongs.first()
    Kicker("Your top song")
    Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
        Artwork(top.track.artwork, 160, Modifier.size(160.dp).clickable { onPlay(0) })
    }
    Headline(top.track.title)
    Text(
        "${top.track.artist ?: "Unknown artist"} · ${count(top.plays.toLong(), "play", "plays")}",
        color = MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = 0.8f),
    )
    Spacer(Modifier.height(4.dp))
    w.topSongs.take(5).drop(1).forEachIndexed { i, song ->
        RankRow(
            rank = i + 2,
            title = song.track.title,
            detail = "${song.track.artist ?: "Unknown artist"} · ${count(song.plays.toLong(), "play", "plays")}",
            artwork = song.track.artwork,
            round = false,
            onClick = { onPlay(i + 1) },
        )
    }
}

@Composable
private fun ColumnScope.GroupsCard(title: String, groups: List<TopGroupInfo>, round: Boolean) {
    val top = groups.first()
    Kicker(title)
    Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
        if (round) {
            Box(Modifier.size(160.dp).clip(CircleShape)) { Artwork(top.artwork, 160, Modifier.fillMaxSize()) }
        } else {
            Artwork(top.artwork, 160)
        }
    }
    Headline(top.name)
    Text(
        listOfNotNull(
            top.artist.takeIf { it.isNotEmpty() },
            count(top.plays.toLong(), "play", "plays"),
            "${thousands(top.minutes.toLong())} min",
        ).joinToString(" · "),
        color = MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = 0.8f),
    )
    Spacer(Modifier.height(4.dp))
    groups.drop(1).forEachIndexed { i, g ->
        RankRow(
            rank = i + 2,
            title = g.name,
            detail = listOfNotNull(
                g.artist.takeIf { it.isNotEmpty() },
                count(g.plays.toLong(), "play", "plays"),
            ).joinToString(" · "),
            artwork = g.artwork,
            round = round,
        )
    }
}

@Composable
private fun RankRow(rank: Int, title: String, detail: String, artwork: String?, round: Boolean, onClick: (() -> Unit)? = null) {
    Row(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(16.dp))
            .then(if (onClick != null) Modifier.clickable(onClick = onClick) else Modifier)
            .padding(vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text(
            "$rank",
            modifier = Modifier.width(24.dp),
            textAlign = TextAlign.Center,
            color = MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = 0.75f),
            style = MaterialTheme.typography.titleMedium,
            fontWeight = FontWeight.Bold,
        )
        if (round) {
            Box(Modifier.size(48.dp).clip(CircleShape)) { Artwork(artwork, 48, Modifier.fillMaxSize()) }
        } else {
            Artwork(artwork, 48)
        }
        Column(Modifier.weight(1f)) {
            Text(title, color = MaterialTheme.colorScheme.onPrimaryContainer, maxLines = 1, overflow = TextOverflow.Ellipsis, fontWeight = FontWeight.SemiBold)
            Text(
                detail,
                color = MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = 0.7f),
                style = MaterialTheme.typography.bodySmall,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

@Composable
private fun ColumnScope.MonthsCard(w: WrappedInfo) {
    val minutes = w.months.map { it.toLong() }
    val most = minutes.maxOrNull() ?: 0L
    val busiest = minutes.indexOf(most).takeIf { most > 0 }
    Kicker("Month by month")
    if (busiest != null) {
        Headline("${MONTHS[busiest]} was your month")
        Text(
            "${thousands(most)} minutes of music",
            color = MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = 0.8f),
        )
    }
    Spacer(Modifier.weight(1f))
    Row(
        Modifier.fillMaxWidth().height(200.dp),
        horizontalArrangement = Arrangement.spacedBy(4.dp),
        verticalAlignment = Alignment.Bottom,
    ) {
        minutes.forEachIndexed { i, m ->
            Column(Modifier.weight(1f).fillMaxHeight(), horizontalAlignment = Alignment.CenterHorizontally) {
                Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.BottomCenter) {
                    val share = if (most == 0L) 0f else m.toFloat() / most
                    Box(
                        Modifier
                            .fillMaxWidth()
                            .fillMaxHeight(share.coerceAtLeast(0.02f))
                            .clip(RoundedCornerShape(6.dp))
                            .background(
                                if (i == busiest) MaterialTheme.colorScheme.onPrimaryContainer
                                else MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = 0.3f),
                            ),
                    )
                }
                Text(
                    MONTHS[i].take(1),
                    color = MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = if (i == busiest) 1f else 0.7f),
                    style = MaterialTheme.typography.labelMedium,
                    fontWeight = if (i == busiest) FontWeight.Bold else FontWeight.Normal,
                    modifier = Modifier.padding(top = 4.dp),
                )
            }
        }
    }
}

@Composable
private fun ColumnScope.TimesCard(w: WrappedInfo) {
    val minutes = w.timesOfDay.map { it.toLong() }
    val most = minutes.maxOrNull() ?: 0L
    val top = minutes.indexOf(most).takeIf { most > 0 }
    Kicker("When you listen")
    top?.let { Headline(LISTENERS[it]) }
    Spacer(Modifier.weight(1f))
    minutes.forEachIndexed { i, m ->
        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row {
                Text(
                    TIMES[i],
                    color = MaterialTheme.colorScheme.onPrimaryContainer,
                    fontWeight = if (i == top) FontWeight.Bold else FontWeight.Normal,
                    modifier = Modifier.weight(1f),
                )
                Text("${thousands(m)} min", color = MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = 0.7f))
            }
            Box(
                Modifier
                    .fillMaxWidth()
                    .height(12.dp)
                    .clip(CircleShape)
                    .background(MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = 0.1f)),
            ) {
                val share = if (most == 0L) 0f else m.toFloat() / most
                Box(
                    Modifier
                        .fillMaxHeight()
                        .fillMaxWidth(share.coerceAtLeast(0.04f))
                        .clip(CircleShape)
                        .background(
                            if (i == top) MaterialTheme.colorScheme.onPrimaryContainer
                            else MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = 0.4f),
                        ),
                )
            }
        }
        Spacer(Modifier.height(8.dp))
    }
    Spacer(Modifier.weight(1f))
}

@Composable
private fun ColumnScope.PlayCard(w: WrappedInfo, onPlay: (Int) -> Unit, onShuffle: () -> Unit) {
    Spacer(Modifier.weight(1f))
    Kicker("That was ${w.year}")
    Headline("Play your top songs")
    Text(
        "Your ${w.topSongs.size} most played songs of the year, back to back.",
        color = MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = 0.8f),
    )
    Spacer(Modifier.height(8.dp))
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Button(onClick = { onPlay(0) }) {
            Icon(painterResource(R.drawable.ic_play), contentDescription = null)
            Spacer(Modifier.width(8.dp))
            Text("Play")
        }
        FilledTonalButton(onClick = onShuffle) {
            Icon(painterResource(R.drawable.ic_shuffle), contentDescription = null)
            Spacer(Modifier.width(8.dp))
            Text("Shuffle")
        }
    }
    Spacer(Modifier.weight(1f))
}
