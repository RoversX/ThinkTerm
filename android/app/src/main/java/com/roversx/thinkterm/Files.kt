package com.roversx.thinkterm

import android.content.Context
import android.graphics.ImageDecoder
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.provider.DocumentsContract
import android.webkit.MimeTypeMap
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Home
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.material3.pulltorefresh.PullToRefreshDefaults
import androidx.compose.material3.pulltorefresh.rememberPullToRefreshState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithCache
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.currentStateAsState
import com.roversx.thinkterm.applock.AppLock
import com.roversx.thinkterm.core.Core
import java.io.File
import java.util.UUID
import kotlin.concurrent.thread
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject

// The files face of the right side panel: what is in a host's folders, a
// file opened from one, its copy for this device, and files left in the
// folder on show. The page only looks: a file goes to the host as every
// upload does. From ios/Sources/Files.swift.

// MARK: what the core says of them

/// A place on the host: what it is called, its path, and the folders it is
/// in, the nearest first.
data class HostPlace(val name: String, val path: String, val parents: List<HostParent>) {
    /// One of the folders it is in.
    fun parent(at: Int = 0) = HostPlace(parents[at].name, parents[at].path, parents.drop(at + 1))
}

data class HostParent(val name: String, val path: String)

/// Captured together before the system picker opens.
data class UploadFolder(val path: String, val connection: String)

/// A folder of the host's, and what is in it.
data class HostFolder(
    val place: HostPlace,
    val connection: String,
    /// Its path as a person at the host writes it.
    val written: String,
    /// What the name of something in it is put after, for that one's path.
    val within: String,
    val entries: List<HostEntry>,
    /// There is more in it than is listed.
    val cut: Boolean,
    /// Whether a file can be left in it.
    val upload: Boolean,
) {
    val destination get() = UploadFolder(place.path, connection)

    fun place(of: HostEntry) =
        HostPlace(of.name, within + of.name, listOf(HostParent(place.name, place.path)) + place.parents)
}

/// `kind`: "folder", "file", "picture", "link" (to what is not known) or
/// "other": nothing to open.
data class HostEntry(val name: String, val kind: String, val size: String?)

/// What came of something the page asked ("files"), under the number it was
/// asked with.
class FilesSaid(
    val request: UInt,
    val folder: HostFolder?,
    val file: ChatShownFile?,
    /// Where the file's own copy is on this device.
    val saved: String?,
    /// How much of the file is here, of how much (0: the host does not say).
    val here: Long?,
    val size: Long,
    /// Why there is no answer, in a word (`whyNot`).
    val error: String?,
) {
    companion object {
        /// Read off the screen's thread. One that cannot be read goes without
        /// a word in the log: it tells what is on the host.
        fun read(json: String): FilesSaid? = runCatching {
            val o = JSONObject(json)
            FilesSaid(
                request = o.getLong("request").toUInt(),
                folder = o.optJSONObject("list")?.let(::folder),
                file = o.optJSONObject("file")?.let(ChatViews::shown),
                saved = o.optString("saved").ifEmpty { null },
                here = if (o.has("here")) o.getLong("here") else null,
                size = o.optLong("size"),
                error = o.optString("error").ifEmpty { null },
            )
        }.getOrNull()

        private fun folder(o: JSONObject) = HostFolder(
            place = HostPlace(o.getString("name"), o.getString("path"), o.optJSONArray("parents").each {
                HostParent(it.getString("name"), it.getString("path"))
            }),
            written = o.getString("written"),
            connection = o.getString("connection"),
            within = o.getString("within"),
            entries = o.optJSONArray("entries").each {
                HostEntry(it.getString("name"), it.getString("kind"), it.optString("size").ifEmpty { null })
            },
            cut = o.optBoolean("cut"),
            upload = o.optBoolean("upload"),
        )

        private fun <T> JSONArray?.each(read: (JSONObject) -> T): List<T> =
            if (this == null) emptyList() else List(length()) { read(getJSONObject(it)) }
    }
}

/// The core's word for why a folder or a file could not be had, as a
/// sentence; `otherwise` where it has none of its own.
private fun whyNot(word: String, otherwise: String): String = when (word) {
    "missing", "denied", "off", "full", "no_terminal" -> tr("files.$word")
    else -> tr(otherwise)
}

/// `name` to look at, without what is in it unseen: a mark that turns the
/// writing round lets a program pass for a picture.
internal fun legible(name: String): String = name.replace(UNSEEN, "")

private val UNSEEN = Regex("[\\p{Cc}\\u061C\\u200E\\u200F\\u202A-\\u202E\\u2066-\\u2069]")

/// Why an upload into a folder did not go: the folder's fault said so, the
/// rest as the host put it.
internal fun whyNotThere(error: String): String = when (error) {
    "missing" -> tr("files.no_folder")
    "denied" -> tr("files.read_only")
    "connection_changed" -> tr("files.reselect")
    else -> error
}

// MARK: the page's own

/// What the files face shows of one host. It asks the core for one folder at
/// a time, and for the file whose page is open, each ask under a number: an
/// answer under any other is of one given up since, and left alone. Main
/// thread only.
class HostFiles(
    private val core: Core,
    private val cache: File,
    /// Whether a file of this phone's is on its way into the folder at a path.
    private val goingUp: (String) -> Boolean,
) {
    /// The folder on show: the last that came.
    var folder by mutableStateOf<HostFolder?>(null)
        private set

    /// What stands in its place: somewhere that could not be opened (none
    /// where even that is not known), and why, in the core's word.
    data class Refused(val place: HostPlace?, val why: String)

    var refused by mutableStateOf<Refused?>(null)
        private set

    /// A folder is on its way; `pulled`, for the list having been pulled.
    var waiting by mutableStateOf(false)
        private set
    var pulled by mutableStateOf(false)
        private set

    /// The folder on show could not be read again, the connection being gone.
    var stale by mutableStateOf(false)
        private set

    /// The file whose page is open.
    var open by mutableStateOf<OpenFile?>(null)
        private set

    /// The face is on show; and it was as the panel was put away, which then
    /// opens at it again.
    var shown by mutableStateOf(false)
        private set
    var kept = false

    /// What in the folder on show one came up from, to find it by.
    var from: String? = null
        private set

    /// Where one is.
    val here: HostPlace? get() = refused?.place ?: folder?.place

    /// A folder to ask for: `path` as the core has it, none for the one it
    /// opens at; and where that is, if that is known before the answer.
    private class Want(val path: String?, val place: HostPlace? = null, val link: Boolean = false)

    private val main = Handler(Looper.getMainLooper())
    private var count = 0u
    private var number = 0u
    private var want = Want(null)
    // For Home and the terminal's folder the path is known only on reply.
    private val landedWhileListing = mutableSetOf<String>()
    /// What was wanted last went with the connection.
    private var lost = false
    /// Where a link's picture goes, should it lead to one.
    private var into: File? = null
    // A picker can outlive the connection that supplied its destination.
    var uploadFolder: UploadFolder? = null

    fun hostChanged() {
        giveUp()
        close()
        uploadFolder = null
        folder = null
        from = null
        stale = false
        want = Want(null)
        lost = shown
        refused = if (shown) Refused(null, "lost") else null
    }

    /// The face came on show: the folder it was in, or the terminal's where
    /// that has changed since. A copy shared long ago, of any size, is not
    /// kept until the next one is.
    fun appear() {
        shown = true
        thread(name = "file-copies") { clearShared(cache) }
        ask(Want(null))
    }

    fun leave() {
        shown = false
        giveUp()
        close()
    }

    fun show(place: HostPlace) = ask(Want(place.path, place))

    /// The folder the terminal is in; the login's home.
    fun terminals() = ask(Want(""))
    fun home() = ask(Want("~"))

    /// The folder one is in, out of it.
    fun up() {
        val to = here?.takeIf { it.parents.isNotEmpty() }?.parent() ?: return
        if (refused != null && to.path == folder?.place?.path) {
            // Out of one that would not open: back in the one it is in, as
            // that is by now.
            from = here?.name
            refused = null
            refresh()
        } else {
            show(to)
        }
    }

    /// The same folder again; what could not be opened is tried again.
    fun refresh(byPull: Boolean = false) {
        val shown = folder?.takeIf { refused == null }
        ask(if (shown == null) want else Want(shown.place.path, shown.place), byPull)
    }

    /// Refresh the destination for future picks. An open picker keeps its original connection.
    fun reconnected() {
        if (!waiting && (lost || (refused == null && folder?.upload == true))) refresh()
    }

    /// A file was left in `path`: it shows, if that folder does or is to.
    fun landed(path: String) {
        if (!shown) return
        if (waiting) {
            if (want.place == null) landedWhileListing.add(path)
            else if (want.place?.path == path) ask(want)
        } else if (refused == null && folder?.place?.path == path) refresh()
    }

    fun tap(entry: HostEntry) {
        val place = folder?.place(entry) ?: return
        when (entry.kind) {
            "folder" -> show(place)
            // To a folder or a file: the answer tells.
            "link" -> ask(Want(place.path, place, link = true))
            "file", "picture" -> {
                close()
                val file = OpenFile(place, newFolder())
                file.reading = next()
                open = file
                core.filesRead(file.reading, place.path, file.into.path)
                // Not to a link any more, but to the folder as it is by now.
                if (waiting && want.link) refresh()
            }
        }
    }

    private fun next(): UInt = ++count

    private fun ask(want: Want, byPull: Boolean = false) {
        giveUp()
        this.want = want
        lost = false
        number = next()
        waiting = true
        pulled = byPull
        when {
            want.path == null -> core.filesOpen(number)
            want.link -> core.filesRead(number, want.path, newFolder().also { into = it }.path)
            else -> core.filesList(number, want.path)
        }
    }

    /// The folder asked for last is not wanted any more.
    private fun giveUp() {
        if (waiting) core.filesCancel(number)
        settled()
    }

    private fun settled() {
        landedWhileListing.clear()
        number = 0u
        waiting = false
        pulled = false
        into?.let(::remove)
        into = null
    }

    fun take(said: FilesSaid) {
        val file = open
        when (said.request) {
            number -> if (said.here == null) takeFolder(said)
            file?.reading -> takeFile(file, said)
            file?.copying -> takeCopy(file, said)
        }
    }

    private fun takeFolder(said: FilesSaid) {
        val place = said.folder?.place
        if (place != null && place.path in landedWhileListing) {
            settled()
            show(place)
            return
        }
        val want = want
        val here = want.place ?: folder?.place
        if (said.file != null && here != null) {
            // The link led to a file: its page, over the folder it is in.
            val file = OpenFile(here, into ?: newFolder())
            into = null
            settled()
            close()
            open = file
            takeFile(file, said)
            // That folder may have changed since the link was asked for.
            refused = null
            refresh()
            return
        }
        settled()
        if (said.folder != null) {
            val before = folder?.place
            val up = before?.parents?.indexOfFirst { it.path == said.folder.place.path } ?: -1
            from = if (up < 0) null else if (up == 0) before?.name else before?.parents?.get(up - 1)?.name
            // Until it is whole, one on its way there goes by another name.
            folder = if (!goingUp(said.folder.place.path)) said.folder
            else said.folder.copy(entries = said.folder.entries.filterNot { it.name.startsWith(".thinkterm-upload.") })
            refused = null
            stale = false
            return
        }
        val why = said.error ?: "failed"
        lost = why == "lost"
        if (lost && refused == null && folder != null && here?.path == folder?.place?.path) stale = true
        else refused = Refused(here, why)
    }

    // MARK: a file

    private fun takeFile(file: OpenFile, said: FilesSaid) {
        if (said.here != null) {
            file.progress = said.here to said.size
            return
        }
        file.reading = 0u
        file.progress = null
        val shown = said.file
        val copy = said.saved?.let(::File)
        file.copy = copy
        when {
            shown == null -> file.refused = said.error ?: "failed"
            copy == null -> file.shown = shown
            // Any size it may be, up to what the core reads: made small off
            // this thread.
            else -> thread(name = "file-picture") {
                val picture = runCatching { pictureAt(copy) }.getOrNull()
                main.post {
                    file.shown = if (picture != null) shown.copy(picture = picture)
                    else shown.copy(kind = "none", note = tr("chat.file.failed"))
                }
            }
        }
    }

    /// The file itself is wanted, to `share` or to save it: `due` once it is
    /// here, for the page to go on with.
    fun fetch(due: OpenFile.Due) {
        val file = open ?: return
        cancelFetch()
        file.why = null
        file.due = due
        if (file.copy?.exists() == true) return
        file.copy = null
        file.copying = next()
        file.progress = 0L to 0L
        // Each in a folder of its own: one given up just now may still be
        // on its way out.
        val into = File(file.into, file.copying.toString()).apply { mkdirs() }
        core.filesDownload(file.copying, file.place.path, into.path)
    }

    fun cancelFetch() {
        val file = open ?: return
        if (file.copying != 0u) core.filesCancel(file.copying)
        file.copying = 0u
        file.progress = null
        file.due = null
    }

    private fun takeCopy(file: OpenFile, said: FilesSaid) {
        if (said.here != null) {
            file.progress = said.here to said.size
            return
        }
        file.copying = 0u
        file.progress = null
        file.copy = said.saved?.let(::File)
        if (file.copy == null) {
            file.due = null
            file.why = if (said.error == "lost") tr("perf.net.link_down") else whyNot(said.error ?: "", "chat.file.failed")
        }
    }

    /// The file's page is put away, and its copy with it, but for one that
    /// was shared (`share`).
    fun close() {
        val file = open ?: return
        cancelFetch()
        if (file.reading != 0u) core.filesCancel(file.reading)
        open = null
        remove(file.into)
    }

    /// A folder of the app's own for a file's copy. What a run of the app
    /// before this one left of them goes, once.
    private fun newFolder(): File {
        val all = File(cache, "host-files")
        if (!cleared) all.listFiles()?.let { old -> thread(name = "file-copies") { old.forEach { it.deleteRecursively() } } }
        cleared = true
        return File(all, UUID.randomUUID().toString()).apply { mkdirs() }
    }

    private fun remove(folder: File) {
        thread(name = "file-copies") { folder.deleteRecursively() }
    }

    private companion object {
        var cleared = false
    }
}

/// A file of the host's whose page is open. `into` holds its copies.
class OpenFile(val place: HostPlace, val into: File) {
    /// What is in it, once that is here; or why not, in the core's word.
    var shown by mutableStateOf<ChatShownFile?>(null)
    var refused by mutableStateOf<String?>(null)

    /// The file itself, on this device, once there is one.
    var copy by mutableStateOf<File?>(null)

    /// How much of it is here, of how much (0: nobody knows).
    var progress by mutableStateOf<Pair<Long, Long>?>(null)

    enum class Due { SHARE, SAVE }

    /// What its copy is wanted for; and why it did not come to that.
    var due by mutableStateOf<Due?>(null)
    var why by mutableStateOf<String?>(null)

    /// The numbers of the asks under way, 0 for none.
    var reading = 0u
    var copying = 0u

    val fraction: Float? get() = progress?.let { (here, size) -> if (size > 0) (here.toFloat() / size).coerceIn(0f, 1f) else null }
}

/// The picture in `file`, the right way up, its longest side at most what a
/// screen has use for.
private fun pictureAt(file: File): ImageBitmap =
    ImageDecoder.decodeBitmap(ImageDecoder.createSource(file)) { decoder, info, _ ->
        val scale = 2048f / maxOf(info.size.width, info.size.height)
        if (scale < 1f) {
            decoder.setTargetSize((info.size.width * scale).toInt().coerceAtLeast(1), (info.size.height * scale).toInt().coerceAtLeast(1))
        }
    }.asImageBitmap()

// MARK: the face

/// How tall `FilesBar` is, for the list to begin under it.
internal val FILES_BAR = 44.dp

/// Under the panel's faces, in line with the rows: the way out of the folder
/// on show, its name with the other places to go, and what can be left in it.
@Composable
fun FilesBar(model: TerminalModel, compact: Boolean, modifier: Modifier = Modifier) {
    val files = model.files
    val here = files.here
    val primary = MaterialTheme.colorScheme.onSurface
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    var menu by remember { mutableStateOf(false) }
    // Said only of one that takes a while.
    var slow by remember { mutableStateOf(false) }
    LaunchedEffect(files.waiting) {
        slow = false
        if (files.waiting && !files.pulled) {
            delay(300)
            slow = true
        }
    }
    Row(
        modifier.fillMaxWidth().height(FILES_BAR)
            // A tap beside its buttons is not one on the row that is under
            // it, out of sight.
            .pointerInput(Unit) { detectTapGestures { } }
            .padding(start = if (compact) 6.dp else 16.dp, end = if (compact) 10.dp else 14.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (here == null) return@Row
        val up = tr("files.up")
        Box(
            Modifier.size(40.dp).clip(CircleShape)
                .clickable(enabled = here.parents.isNotEmpty(), role = Role.Button, onClick = files::up)
                .semantics { contentDescription = up },
            contentAlignment = Alignment.Center,
        ) {
            DesktopIcon("chevron-left", size = 18.dp, tint = if (here.parents.isNotEmpty()) primary else primary.copy(alpha = 0.3f))
        }
        Box(Modifier.weight(1f)) {
            Row(
                // Its words over the rows'.
                Modifier.offset(x = if (compact) (-4).dp else 0.dp).height(36.dp).clip(CircleShape)
                    .clickable(role = Role.DropdownList) { menu = true }.padding(start = 4.dp, end = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Text(
                    legible(here.name), fontSize = if (compact) 15.sp else 16.sp, fontWeight = FontWeight.SemiBold, color = primary,
                    maxLines = 1, overflow = TextOverflow.MiddleEllipsis, modifier = Modifier.weight(1f, fill = false),
                )
                Box(Modifier.size(14.dp), contentAlignment = Alignment.Center) {
                    if (slow) CircularProgressIndicator(Modifier.size(12.dp), strokeWidth = 1.5.dp, color = secondary)
                    else DesktopIcon("chevron-down", size = 14.dp, tint = secondary)
                }
            }
            PlacesMenu(model, here, menu) { menu = false }
        }
        LeaveHere(model, files.folder?.takeIf { it.upload && files.refused == null }?.destination)
    }
}

/// Where else to go: the terminal's folder, the home, those the one on show
/// is in; and its path, to take along.
@Composable
private fun PlacesMenu(model: TerminalModel, here: HostPlace, expanded: Boolean, onDismiss: () -> Unit) {
    val files = model.files
    @Composable
    fun place(name: String, icon: @Composable () -> Unit, go: () -> Unit) = AppMenuItem(
        text = { Text(name, maxLines = 1, overflow = TextOverflow.MiddleEllipsis) },
        leadingIcon = icon,
        onClick = {
            onDismiss()
            go()
        },
    )
    AppMenu(expanded = expanded, onDismissRequest = onDismiss, modifier = Modifier.widthIn(max = 300.dp)) {
        place(tr("files.terminal"), { MenuIcon("square-terminal") }, files::terminals)
        place(tr("files.home"), { Icon(Icons.Outlined.Home, contentDescription = null, modifier = Modifier.size(18.dp)) }, files::home)
        if (here.parents.isNotEmpty()) AppMenuDivider()
        for (at in here.parents.indices) {
            place(legible(here.parents[at].name), { MenuIcon("folder") }) { files.show(here.parent(at)) }
        }
        AppMenuDivider()
        place(tr("chat.file.copy_path"), { MenuIcon("copy") }) {
            model.copyToClipboard(files.folder?.takeIf { files.refused == null }?.written ?: here.path)
        }
    }
}

/// The +: a photo, a file or the clipboard's picture, left in `folder` of
/// the host's, as the paperclip leaves one for the command line; none where
/// nothing can be left.
@Composable
private fun LeaveHere(model: TerminalModel, folder: UploadFolder?) {
    val context = LocalContext.current
    var menu by remember { mutableStateOf(false) }
    val files = model.files
    val photos = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia(5)) { uris ->
        model.picking = false
        val chosen = files.uploadFolder ?: return@rememberLauncherForActivityResult
        files.uploadFolder = null
        for (uri in uris) sendPhoto(context, model, uri, chosen)
    }
    val picked = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        model.picking = false
        val chosen = files.uploadFolder ?: return@rememberLauncherForActivityResult
        files.uploadFolder = null
        for (uri in uris) model.upload(displayName(context, uri) ?: "file", chosen) { copy(context, uri, it) }
    }
    fun pick(what: String, launch: () -> Unit) {
        menu = false
        if (files.uploadFolder == null) return
        model.picking = true
        runCatching(launch).onFailure {
            model.picking = false
            // Said where the upload would be: the page covers a note.
            model.upload(what, files.uploadFolder) { error("no picker") }
        }
    }
    if (folder == null) return
    val enabled = model.listReady() && !model.reconnecting && !files.waiting
    val label = tr("files.upload")
    val primary = MaterialTheme.colorScheme.onSurface
    Box {
        Box(
            Modifier.size(FILES_BAR).clip(CircleShape)
                .clickable(enabled = enabled, role = Role.Button) {
                    files.uploadFolder = folder
                    menu = true
                }
                .semantics { contentDescription = label },
            contentAlignment = Alignment.Center,
        ) {
            DesktopIcon("plus", size = 20.dp, tint = if (enabled) primary else primary.copy(alpha = 0.3f))
        }
        AppMenu(expanded = menu, onDismissRequest = { menu = false }) {
            Text(
                label, fontSize = 13.sp, color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(start = 16.dp, end = 16.dp, top = 4.dp, bottom = 6.dp),
            )
            AppMenuItem(text = { Text(tr("attach.photo")) }, leadingIcon = { MenuIcon("image") }, onClick = {
                pick(tr("attach.photo")) { photos.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly)) }
            })
            AppMenuItem(text = { Text(tr("attach.file")) }, leadingIcon = { MenuIcon("file-text") }, onClick = {
                pick(tr("attach.file")) { picked.launch(arrayOf("*/*")) }
            })
            if (clipboardHasPicture(context)) {
                AppMenuItem(text = { Text(tr("attach.paste")) }, leadingIcon = { MenuIcon("clipboard-paste") }, onClick = {
                    menu = false
                    val chosen = files.uploadFolder ?: return@AppMenuItem
                    files.uploadFolder = null
                    clipboardPicture(context)?.let { (uri, mime) ->
                        model.upload(stamped("Pasted", extension(mime, "png")), chosen) { copy(context, uri, it) }
                    }
                })
            }
        }
    }
}

/// What is in the folder on show, a row each, under `FilesBar`; or why
/// there is none.
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun FilesFace(model: TerminalModel, modifier: Modifier, padding: PaddingValues, compact: Boolean) {
    val files = model.files
    DisposableEffect(files) {
        files.appear()
        onDispose {
            files.leave()
            // What a picker still up would say is heard by nobody now.
            model.picking = false
        }
    }
    val connected = model.listReady() && !model.reconnecting
    LaunchedEffect(files, connected) { if (connected) files.reconnected() }

    val folder = files.folder
    val refused = files.refused
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    val pull = rememberPullToRefreshState()
    PullToRefreshBox(
        isRefreshing = files.pulled,
        onRefresh = { files.refresh(byPull = true) },
        modifier = modifier,
        state = pull,
        indicator = {
            PullToRefreshDefaults.Indicator(
                state = pull, isRefreshing = files.pulled,
                modifier = Modifier.align(Alignment.TopCenter).padding(top = padding.calculateTopPadding()),
            )
        },
    ) {
        key(files.here?.path) {
            // Out of a folder, the one come from is in sight.
            val from = folder?.entries?.indexOfFirst { it.name == files.from } ?: -1
            val list = rememberLazyListState(initialFirstVisibleItemIndex = (from - 5).coerceAtLeast(0))
            LazyColumn(Modifier.fillMaxSize().fadeUnder(padding.calculateTopPadding()), list, contentPadding = padding) {
                when {
                    refused != null -> item {
                        NoRows(if (refused.why == "lost") tr("monitor.disconnected") else whyNot(refused.why, "files.failed")) {
                            CapsuleButton(tr("retry"), lead = false, ink = MaterialTheme.colorScheme.onSurface) { files.refresh() }
                        }
                    }
                    folder == null -> item {
                        Box(Modifier.fillMaxWidth().padding(top = 72.dp), contentAlignment = Alignment.Center) {
                            CircularProgressIndicator(Modifier.size(22.dp), strokeWidth = 2.dp, color = secondary)
                        }
                    }
                    else -> {
                        if (files.stale) item { Remark(tr("monitor.disconnected"), compact) }
                        // Before them all: one looked for may be of the rest.
                        if (folder.cut) item { Remark(tr("files.cut", folder.entries.size), compact) }
                        if (folder.entries.isEmpty()) item { NoRows(tr("files.empty")) }
                        items(folder.entries.size) { at ->
                            EntryRow(folder.entries[at], compact) { files.tap(folder.entries[at]) }
                        }
                    }
                }
            }
        }
    }
    files.open?.let { FilePage(it, model) }
}

/// Gone by the words of `FilesBar`, whose foot is `bar`: it has no ground of
/// its own to hide what passes under it.
private fun Modifier.fadeUnder(bar: Dp): Modifier = this
    .graphicsLayer { compositingStrategy = CompositingStrategy.Offscreen }
    .drawWithCache {
        val mask = Brush.verticalGradient(
            listOf(Color.Transparent, Color.Black), startY = (bar - 10.dp).toPx(), endY = (bar + 4.dp).toPx(),
        )
        onDrawWithContent {
            drawContent()
            drawRect(mask, blendMode = BlendMode.DstIn)
        }
    }

@Composable
private fun EntryRow(entry: HostEntry, compact: Boolean, onClick: () -> Unit) {
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    val opens = entry.kind != "other"
    val folder = tr("files.folder")
    Row(
        Modifier.fillMaxWidth().heightIn(min = 44.dp).clip(CircleShape)
            .clickable(enabled = opens, role = Role.Button, onClick = onClick)
            .semantics { if (entry.kind == "folder") stateDescription = folder }
            .alpha(if (opens) 1f else 0.45f)
            .padding(horizontal = if (compact) 8.dp else 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(if (compact) 8.dp else 12.dp),
    ) {
        Box(Modifier.width(24.dp), contentAlignment = Alignment.Center) {
            val icon = when (entry.kind) {
                "folder" -> "folder"
                "picture" -> "image"
                "link" -> "link-2"
                else -> "file-text"
            }
            DesktopIcon(icon, tint = if (entry.kind == "folder") MaterialTheme.colorScheme.onSurface else secondary)
        }
        Text(
            legible(entry.name), fontSize = if (compact) 15.sp else 16.sp, color = MaterialTheme.colorScheme.onSurface,
            maxLines = 1, overflow = TextOverflow.MiddleEllipsis, modifier = Modifier.weight(1f),
        )
        if (entry.size != null) {
            Text(entry.size, fontSize = 13.sp, color = secondary, maxLines = 1, style = TextStyle(fontFeatureSettings = "tnum"))
        }
    }
}

/// In place of rows: why there are none, and what to do about it.
@Composable
private fun NoRows(text: String, below: (@Composable () -> Unit)? = null) {
    Column(
        Modifier.fillMaxWidth().padding(top = 72.dp, start = 24.dp, end = 24.dp),
        horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        Text(text, fontSize = 15.sp, color = MaterialTheme.colorScheme.onSurfaceVariant, textAlign = TextAlign.Center)
        if (below != null) below()
    }
}

/// A line over the rows, about them.
@Composable
private fun Remark(text: String, compact: Boolean) {
    Text(
        text, fontSize = 13.sp, color = MaterialTheme.colorScheme.onSurfaceVariant,
        modifier = Modifier.fillMaxWidth().padding(horizontal = if (compact) 8.dp else 12.dp, vertical = 8.dp),
    )
}

// MARK: a file's page

/// A file of the host's, as a chat shows one (`FileSheet`), with the file
/// itself to share or to save.
@Composable
private fun FilePage(file: OpenFile, model: TerminalModel) {
    val files = model.files
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var saving by remember(file) { mutableStateOf(false) }
    var saved by remember(file) { mutableStateOf(false) }
    LaunchedEffect(saved) {
        if (saved) {
            delay(2400)
            saved = false
        }
    }
    // Asked for with the name the host has for it, and so with its type.
    val type = MimeTypeMap.getSingleton().getMimeTypeFromExtension(file.place.name.substringAfterLast('.', "").lowercase())
    val saver = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument(type ?: "application/octet-stream")) { uri ->
        model.picking = false
        if (uri != null) {
            saving = true
            val from = file.copy
            scope.launch {
                val why = withContext(Dispatchers.IO) { write(context, from, uri) }
                saving = false
                saved = why == null
                file.why = why?.let { whyNot(it, "key.export.unwritten") }
            }
        }
    }
    // Another app's screen comes up only over this one, not over whatever is
    // in front by the time a long copy is here, the app's lock above all.
    val inFront by LocalLifecycleOwner.current.lifecycle.currentStateAsState()
    LaunchedEffect(file.due, file.copy, inFront, AppLock.locked) {
        val copy = file.copy
        if (copy == null || AppLock.locked || !inFront.isAtLeast(Lifecycle.State.RESUMED)) return@LaunchedEffect
        when (file.due) {
            // Out of the page's own folder, which goes with the page: who it
            // is given to may read it long after. It stays there for more.
            OpenFile.Due.SHARE -> share(context) { folder ->
                if (!copy.startsWith(file.into)) return@share copy
                File(folder, copy.name).also {
                    check(copy.renameTo(it).also { ok -> if (!ok) file.why = tr("key.export.unwritten") })
                    file.copy = it
                }
            }
            OpenFile.Due.SAVE -> {
                model.picking = true
                runCatching { saver.launch(copy.name) }.onFailure {
                    model.picking = false
                    file.why = tr("key.export.nopicker")
                }
            }
            null -> {}
        }
        file.due = null
    }
    FileSheet(
        path = file.shown?.path ?: file.place.path,
        file = file.shown,
        refused = file.refused?.let { if (it == "lost") tr("perf.net.link_down") else whyNot(it, "chat.file.failed") },
        model = model,
        dark = LocalChrome.current.dark,
        // Read only while it is looked at: a copy on its way draws the foot
        // again, not all that is in the file.
        progress = if (file.shown == null) file.fraction else null,
        original = file.copy,
        onDismiss = files::close,
        foot = if (file.shown == null) null else ({ FileFoot(file, files, saving, saved) }),
    )
}

/// `from` into the document at `uri`, which goes again if it was begun and
/// cannot be written whole: one that would not open may be a file chosen to
/// be replaced, and is as it was. Why it could not, in a word (`whyNot`).
private fun write(context: Context, from: File?, uri: Uri): String? {
    var begun = false
    val written = runCatching {
        (from ?: error("no copy")).inputStream().use { copy ->
            val out = openEmptied(context.contentResolver, uri) ?: error("unwritable")
            begun = true
            out.use { copy.copyTo(it, 64 * 1024) }
        }
    }
    val why = written.exceptionOrNull() ?: return null
    if (begun) runCatching { DocumentsContract.deleteDocument(context.contentResolver, uri) }
    val full = generateSequence(why) { it.cause }.any { (it as? android.system.ErrnoException)?.errno == android.system.OsConstants.ENOSPC }
    return if (full) "full" else "failed"
}

/// Under the file: share it, or save it to this device; how much of it is
/// here, while it comes for that; and why it did not.
@Composable
private fun FileFoot(file: OpenFile, files: HostFiles, saving: Boolean, saved: Boolean) {
    val ink = LocalChrome.current.ink
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    Column(
        Modifier.fillMaxWidth().navigationBarsPadding().padding(start = 20.dp, end = 20.dp, top = 10.dp, bottom = 12.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        file.why?.let { Text(it, fontSize = 13.sp, color = MaterialTheme.colorScheme.error) }
        val progress = file.progress
        if (progress != null && file.due != null) {
            Row(Modifier.height(48.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                val fraction = file.fraction
                val bar = Modifier.weight(1f)
                if (fraction != null) {
                    LinearProgressIndicator({ fraction }, bar, color = LeadBlue, trackColor = ink.copy(alpha = 0.15f), drawStopIndicator = {})
                    // As wide from the first to the last, for the bar to stay as long.
                    Text(
                        "${(fraction * 100).toInt()}%", fontSize = 13.sp, color = secondary, textAlign = TextAlign.End,
                        style = TextStyle(fontFeatureSettings = "tnum"), modifier = Modifier.widthIn(min = 38.dp),
                    )
                } else {
                    LinearProgressIndicator(bar, color = LeadBlue, trackColor = ink.copy(alpha = 0.15f))
                }
                val cancel = tr("cancel")
                Box(
                    Modifier.size(44.dp).clip(CircleShape).clickable(role = Role.Button, onClick = files::cancelFetch)
                        .semantics { contentDescription = cancel },
                    contentAlignment = Alignment.Center,
                ) {
                    DesktopIcon("x", size = 16.dp, tint = ink)
                }
            }
        } else {
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                FootButton("share-2", tr("chat.share"), Modifier.weight(1f), !saving) { files.fetch(OpenFile.Due.SHARE) }
                FootButton(
                    if (saved) "check" else "hard-drive-download", tr(if (saved) "files.saved" else "save"),
                    Modifier.weight(1f), !saving,
                ) { files.fetch(OpenFile.Due.SAVE) }
            }
        }
    }
}

@Composable
private fun FootButton(icon: String, label: String, modifier: Modifier, enabled: Boolean, onClick: () -> Unit) {
    val ink = LocalChrome.current.ink
    Row(
        modifier.height(48.dp).clip(CircleShape).background(ink.copy(alpha = 0.08f))
            .clickable(enabled = enabled, role = Role.Button, onClick = onClick)
            .alpha(if (enabled) 1f else 0.45f)
            .padding(horizontal = 16.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.CenterHorizontally),
    ) {
        DesktopIcon(icon, size = 18.dp, tint = ink)
        Text(label, fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = ink, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}
