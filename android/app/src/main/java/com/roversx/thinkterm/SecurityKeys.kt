package com.roversx.thinkterm

import android.app.Activity
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.hardware.usb.UsbConstants
import android.hardware.usb.UsbDeviceConnection
import android.hardware.usb.UsbEndpoint
import android.hardware.usb.UsbInterface
import android.hardware.usb.UsbManager
import android.nfc.NfcAdapter
import android.nfc.Tag
import android.nfc.tech.IsoDep
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.roversx.thinkterm.core.SecurityKeyFailure
import com.roversx.thinkterm.core.SecurityKeyHost
import com.roversx.thinkterm.core.SecurityKeyLink
import com.roversx.thinkterm.core.SecurityKeyPurpose
import com.roversx.thinkterm.core.SecurityKeyTarget
import com.roversx.thinkterm.core.setSecurityKeyHost
import java.util.concurrent.CompletableFuture
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/// What the security key sheet asks of the person now.
sealed interface SecurityKeyStage {
    /// Hold the key to the phone, or plug it in.
    data object Waiting : SecurityKeyStage
    /// Touch it (USB), or keep it on the phone (NFC).
    data object Touch : SecurityKeyStage
    data class Pin(val retries: UInt?, val wrong: Boolean) : SecurityKeyStage
    data class Failed(val failure: SecurityKeyFailure) : SecurityKeyStage
}

data class SecurityKeyRequest(
    val purpose: SecurityKeyPurpose,
    val host: String,
    val stage: SecurityKeyStage,
    /// The key in use came over USB, not NFC.
    val usb: Boolean,
)

/// A security key (a YubiKey and its kind) for SSH sign-in: the core asks
/// through this, on a thread of its own, and it shows the sheet and moves
/// the bytes -- APDUs to a key held to the phone (NFC), 64-byte reports to
/// one plugged in (USB). The CTAP conversation itself is the core's.
object SecurityKeys : SecurityKeyHost {
    /// What the sheet shows; null when nothing is asked.
    var request by mutableStateOf<SecurityKeyRequest?>(null)
        private set

    private const val PERMISSION = "com.roversx.thinkterm.USB_PERMISSION"
    private val main = Handler(Looper.getMainLooper())

    @Volatile private var cancelledFlag = false
    @Volatile private var pinAnswer: CompletableFuture<String?>? = null
    @Volatile private var failureSeen: CountDownLatch? = null

    /// Main thread only.
    private var activity: Activity? = null
    private var listening = false
    @Volatile private var context: Context? = null
    @Volatile private var nfc: IsoDep? = null
    @Volatile private var usb: UsbLink? = null
    private val askedUsb = HashSet<String>()

    fun install(context: Context) {
        this.context = context.applicationContext
        setSecurityKeyHost(this)
    }

    /// The activity in front: NFC is read through it.
    fun attach(activity: Activity) {
        this.activity = activity
        if (listening) startNfc(activity)
    }

    fun detach(activity: Activity) {
        if (listening) stopNfc(activity)
        if (this.activity === activity) this.activity = null
    }

    private fun update(change: (SecurityKeyRequest) -> SecurityKeyRequest) {
        main.post { request?.let { request = change(it) } }
    }

    override fun begin(purpose: SecurityKeyPurpose, target: SecurityKeyTarget?, keyName: String) {
        cancelledFlag = false
        main.post {
            val host = target?.let { savedName(it) }.orEmpty()
            request = SecurityKeyRequest(purpose, host, SecurityKeyStage.Waiting, usb = false)
            listening = true
            activity?.let { startNfc(it) }
        }
    }

    /// The saved host a sign-in goes to, by the name the lists give it; its
    /// address when no saved host, or more than one, is reached that way.
    private fun savedName(target: SecurityKeyTarget): String {
        val ctx = context ?: return target.host
        return listedHosts(ctx, HostStore.get(ctx))
            .filter { it.hostname == target.host && it.port == target.port.toInt() && it.user == target.user }
            .singleOrNull()?.title ?: target.host
    }

    override fun end() {
        main.post {
            listening = false
            activity?.let { stopNfc(it) }
            request = null
        }
        nfc?.let { runCatching { it.close() } }
        nfc = null
        usb?.close()
        usb = null
        synchronized(askedUsb) { askedUsb.clear() }
    }

    override fun askForKey() = update { it.copy(stage = SecurityKeyStage.Waiting) }

    override fun askForTouch() {
        val overUsb = usb != null
        update { it.copy(stage = SecurityKeyStage.Touch, usb = overUsb) }
    }

    override fun askPin(retries: UInt?, wrong: Boolean): String? {
        if (cancelledFlag) return null
        val answer = CompletableFuture<String?>()
        pinAnswer = answer
        update { it.copy(stage = SecurityKeyStage.Pin(retries, wrong)) }
        // Not for ever: a sign-in left waiting gives up on its own.
        return try {
            answer.get(3, TimeUnit.MINUTES)
        } catch (e: Exception) {
            null
        }
    }

    override fun showFailure(failure: SecurityKeyFailure) {
        if (cancelledFlag) return
        val seen = CountDownLatch(1)
        failureSeen = seen
        update { it.copy(stage = SecurityKeyStage.Failed(failure)) }
        seen.await(3, TimeUnit.MINUTES)
    }

    override fun cancelled(): Boolean = cancelledFlag

    override fun link(): SecurityKeyLink {
        usb?.let { if (it.open) return SecurityKeyLink.USB }
        nfc?.let { if (it.isConnected) return SecurityKeyLink.NFC }
        findUsb()
        return if (usb != null) SecurityKeyLink.USB else SecurityKeyLink.NONE
    }

    override fun linkName(): String = usb?.name ?: "NFC"

    override fun nfcTransceive(apdu: ByteArray): ByteArray? {
        val dep = nfc ?: return null
        return try {
            dep.transceive(apdu)
        } catch (e: Exception) {
            // Taken away from the phone.
            Log.i("thinkterm", "security key over NFC: $e")
            runCatching { dep.close() }
            nfc = null
            null
        }
    }

    override fun usbWrite(report: ByteArray): Boolean = usb?.write(report) ?: false

    override fun usbRead(timeoutMs: UInt): ByteArray? = usb?.read(timeoutMs.toInt())

    /// Put the sheet up as `stage` (waiting, touch, pin, wrong-pin or
    /// failed) with nothing behind it: a debug build's look at it.
    fun preview(stage: String) {
        val shown = when (stage) {
            "touch" -> SecurityKeyStage.Touch
            "pin" -> SecurityKeyStage.Pin(8u, false)
            "wrong-pin" -> SecurityKeyStage.Pin(7u, true)
            "failed" -> SecurityKeyStage.Failed(SecurityKeyFailure.WrongKey)
            else -> SecurityKeyStage.Waiting
        }
        request = SecurityKeyRequest(SecurityKeyPurpose.SIGN_IN, "lab", shown, usb = true)
    }

    /// From the sheet: the person gave up, or is done reading.
    fun cancel() {
        cancelledFlag = true
        pinAnswer?.complete(null)
        failureSeen?.countDown()
        main.post { request = null }
    }

    fun submitPin(pin: String) {
        pinAnswer?.complete(pin)
        update { it.copy(stage = SecurityKeyStage.Touch) }
    }

    fun dismissFailure() {
        failureSeen?.countDown()
    }

    private fun startNfc(activity: Activity) {
        val adapter = NfcAdapter.getDefaultAdapter(activity) ?: return
        if (!adapter.isEnabled) return
        val flags = NfcAdapter.FLAG_READER_NFC_A or NfcAdapter.FLAG_READER_NFC_B or
            NfcAdapter.FLAG_READER_SKIP_NDEF_CHECK or NfcAdapter.FLAG_READER_NO_PLATFORM_SOUNDS
        runCatching { adapter.enableReaderMode(activity, { tag -> onTag(tag) }, flags, null) }
    }

    private fun stopNfc(activity: Activity) {
        runCatching { NfcAdapter.getDefaultAdapter(activity)?.disableReaderMode(activity) }
    }

    private fun onTag(tag: Tag) {
        val dep = IsoDep.get(tag) ?: return
        try {
            dep.connect()
            // A touch, a PIN check: give the key its time.
            dep.timeout = 30_000
            nfc = dep
        } catch (e: Exception) {
            Log.w("thinkterm", "security key over NFC: $e")
        }
    }

    /// A FIDO key plugged in, opened once the person allows it: Android
    /// asks them the first time.
    private fun findUsb() {
        val ctx = context ?: return
        val manager = ctx.getSystemService(Context.USB_SERVICE) as? UsbManager ?: return
        for (device in manager.deviceList.values) {
            val fido = fidoInterface(device.interfaceCount) { device.getInterface(it) } ?: continue
            if (!manager.hasPermission(device)) {
                val first = synchronized(askedUsb) { askedUsb.add(device.deviceName) }
                if (first) {
                    val flags = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) PendingIntent.FLAG_MUTABLE else 0
                    val intent = PendingIntent.getBroadcast(ctx, 0, Intent(PERMISSION).setPackage(ctx.packageName), flags)
                    manager.requestPermission(device, intent)
                }
                continue
            }
            val connection = manager.openDevice(device) ?: continue
            if (!connection.claimInterface(fido.iface, true)) {
                connection.close()
                continue
            }
            if (!reportsAsFido(connection, fido.iface)) {
                connection.releaseInterface(fido.iface)
                connection.close()
                continue
            }
            usb = UsbLink(manager, device.deviceName, connection, fido, device.productName ?: "Security key")
            return
        }
    }

    class Fido(val iface: UsbInterface, val input: UsbEndpoint, val output: UsbEndpoint)

    /// A HID interface with an interrupt endpoint each way of 64 bytes:
    /// the shape of CTAPHID.
    private fun fidoInterface(count: Int, at: (Int) -> UsbInterface): Fido? {
        for (index in 0 until count) {
            val iface = at(index)
            if (iface.interfaceClass != UsbConstants.USB_CLASS_HID) continue
            var input: UsbEndpoint? = null
            var output: UsbEndpoint? = null
            for (e in 0 until iface.endpointCount) {
                val endpoint = iface.getEndpoint(e)
                if (endpoint.type != UsbConstants.USB_ENDPOINT_XFER_INT || endpoint.maxPacketSize != 64) continue
                if (endpoint.direction == UsbConstants.USB_DIR_IN) input = endpoint else output = endpoint
            }
            if (input != null && output != null) return Fido(iface, input, output)
        }
        return null
    }

    /// Whether the interface's HID report descriptor names FIDO's usage
    /// page (0xF1D0). One that cannot be read is given the benefit.
    private fun reportsAsFido(connection: UsbDeviceConnection, iface: UsbInterface): Boolean {
        val descriptor = ByteArray(256)
        val read = connection.controlTransfer(0x81, 0x06, 0x2200, iface.id, descriptor, descriptor.size, 1000)
        if (read <= 0) return true
        for (i in 0 until read - 2) {
            if (descriptor[i] == 0x06.toByte() && descriptor[i + 1] == 0xD0.toByte() && descriptor[i + 2] == 0xF1.toByte()) return true
        }
        return false
    }

    class UsbLink(
        private val manager: UsbManager,
        private val deviceName: String,
        private val connection: UsbDeviceConnection,
        private val fido: Fido,
        val name: String,
    ) {
        @Volatile var open = true
            private set

        fun write(report: ByteArray): Boolean =
            open && connection.bulkTransfer(fido.output, report, report.size, 1000) == report.size

        /// The next report; empty after `timeoutMs`; null once unplugged.
        fun read(timeoutMs: Int): ByteArray? {
            if (!open) return null
            val buffer = ByteArray(64)
            val got = connection.bulkTransfer(fido.input, buffer, buffer.size, timeoutMs.coerceAtLeast(1))
            if (got == 64) return buffer
            // A timeout and an unplugged key read alike: the device list
            // tells them apart.
            if (!manager.deviceList.containsKey(deviceName)) {
                close()
                return null
            }
            return ByteArray(0)
        }

        fun close() {
            open = false
            runCatching {
                connection.releaseInterface(fido.iface)
                connection.close()
            }
        }
    }
}

/// What the sheet says for `failure`.
private fun failureText(failure: SecurityKeyFailure): String = when (failure) {
    is SecurityKeyFailure.WrongKey -> tr("sk.error.wrong_key")
    is SecurityKeyFailure.SeveralKeys -> tr("sk.error.several")
    is SecurityKeyFailure.U2fOnly -> tr("sk.error.u2f_only", failure.device)
    is SecurityKeyFailure.PinNotSet -> tr("sk.error.pin_not_set")
    is SecurityKeyFailure.PinBlocked -> tr("sk.error.pin_blocked")
    is SecurityKeyFailure.PinAuthBlocked -> tr("sk.error.pin_auth_blocked")
    is SecurityKeyFailure.Unsupported -> tr("sk.error.unsupported")
    is SecurityKeyFailure.CannotProtect -> tr("sk.error.cannot_protect")
    is SecurityKeyFailure.CannotList -> tr("sk.error.cannot_list")
    is SecurityKeyFailure.NoneKept -> tr("sk.error.none_kept")
    is SecurityKeyFailure.IncompleteRpId -> tr("sk.error.incomplete_rp")
    is SecurityKeyFailure.EnrollmentUncertain -> tr("sk.error.enrollment_uncertain")
    is SecurityKeyFailure.Other -> failure.message
}

/// The sheet over everything while a security key is asked for: a card
/// with the key's disc, pulsing while it waits, what to do, and the PIN
/// where the key wants it.
@Composable
fun SecurityKeySheet() {
    val request = SecurityKeys.request ?: return
    val colors = groupedColors()
    val stage = request.stage
    Box(
        Modifier
            .fillMaxSize()
            .background(Color.Black.copy(alpha = if (colors.dark) 0.5f else 0.3f))
            // The card is all there is to touch.
            .pointerInput(Unit) { detectTapGestures { } }
            .imePadding(),
        contentAlignment = Alignment.Center,
    ) {
        Column(
            Modifier
                .padding(24.dp)
                .widthIn(max = 380.dp)
                .fillMaxWidth()
                .clip(RoundedCornerShape(36.dp))
                .background(colors.card)
                .padding(start = 24.dp, end = 24.dp, top = 32.dp, bottom = 24.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            KeyDisc(stage)
            Spacer(Modifier.height(20.dp))
            val (title, detail) = when (stage) {
                SecurityKeyStage.Waiting -> tr("sk.insert.title") to tr("sk.insert.detail")
                SecurityKeyStage.Touch ->
                    tr("sk.touch.title") to tr(if (request.usb) "sk.touch.usb" else "sk.touch.nfc")
                is SecurityKeyStage.Pin -> tr("sk.pin.title") to when {
                    stage.retries != null && stage.wrong -> tr("sk.pin.wrong", stage.retries.toString())
                    stage.retries != null -> tr("sk.pin.retries", stage.retries.toString())
                    request.purpose == SecurityKeyPurpose.LOAD -> tr("sk.load.pin")
                    else -> tr("sk.pin.detail")
                }
                is SecurityKeyStage.Failed -> tr("sk.failed.title") to failureText(stage.failure)
            }
            Text(title, color = colors.primary, fontSize = 20.sp, fontWeight = FontWeight.SemiBold, textAlign = TextAlign.Center)
            Spacer(Modifier.height(6.dp))
            val warn = stage is SecurityKeyStage.Failed || (stage is SecurityKeyStage.Pin && stage.wrong)
            Text(detail, color = if (warn) colors.destructive else colors.primary, fontSize = 15.sp, textAlign = TextAlign.Center)
            val about = when {
                request.purpose == SecurityKeyPurpose.CREATE -> tr("sk.create.for")
                request.purpose == SecurityKeyPurpose.LOAD -> tr("sk.load.for")
                request.host.isNotEmpty() -> tr("sk.for.host", request.host)
                else -> ""
            }
            if (about.isNotEmpty()) {
                Spacer(Modifier.height(4.dp))
                Text(about, color = colors.secondary, fontSize = 13.sp, textAlign = TextAlign.Center)
            }
            Spacer(Modifier.height(22.dp))
            when (stage) {
                is SecurityKeyStage.Pin -> PinEntry(stage, colors)
                is SecurityKeyStage.Failed -> SheetButton(tr("sk.done"), lead = true, colors = colors) {
                    SecurityKeys.dismissFailure()
                }
                else -> SheetButton(tr("sk.cancel"), lead = false, colors = colors) { SecurityKeys.cancel() }
            }
        }
    }
}

@Composable
private fun PinEntry(stage: SecurityKeyStage.Pin, colors: GroupedColors) {
    // Empty again after a PIN the key turned down.
    var pin by remember(stage) { mutableStateOf("") }
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { runCatching { focus.requestFocus() } }
    val submit = { if (pin.isNotEmpty()) SecurityKeys.submitPin(pin) }
    BasicTextField(
        value = pin,
        onValueChange = { pin = it.take(63) },
        singleLine = true,
        visualTransformation = PasswordVisualTransformation(),
        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password, imeAction = ImeAction.Done),
        keyboardActions = KeyboardActions(onDone = { submit() }),
        textStyle = TextStyle(color = colors.primary, fontSize = 17.sp),
        cursorBrush = SolidColor(LeadBlue),
        modifier = Modifier
            .fillMaxWidth()
            .focusRequester(focus)
            .clip(CircleShape)
            .background(colors.fill)
            .padding(horizontal = 20.dp, vertical = 14.dp),
        decorationBox = { field ->
            Box {
                if (pin.isEmpty()) Text("PIN", color = colors.tertiary, fontSize = 17.sp)
                field()
            }
        },
    )
    Spacer(Modifier.height(14.dp))
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        SheetButton(tr("sk.cancel"), lead = false, colors = colors, modifier = Modifier.weight(1f)) { SecurityKeys.cancel() }
        SheetButton(tr("sk.ok"), lead = true, colors = colors, enabled = pin.isNotEmpty(), modifier = Modifier.weight(1f)) {
            submit()
        }
    }
}

/// A capsule of glass; the one that leads tinted with the accent.
@Composable
private fun SheetButton(
    label: String,
    lead: Boolean,
    colors: GroupedColors,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    onClick: () -> Unit,
) {
    Box(
        modifier
            .height(48.dp)
            .widthIn(min = 120.dp)
            .glass(LocalGlass.current, colors.dark, CircleShape, tint = if (lead) LeadBlue.copy(alpha = if (enabled) 1f else 0.45f) else null)
            .clickable(enabled = enabled, onClick = onClick)
            .padding(horizontal = 24.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(label, color = if (lead) Color.White else colors.primary, fontSize = 16.sp, fontWeight = FontWeight.Medium)
    }
}

/// The key, in a disc of the accent, pulsing out while it waits for the
/// person.
@Composable
private fun KeyDisc(stage: SecurityKeyStage) {
    val waiting = stage is SecurityKeyStage.Waiting || stage is SecurityKeyStage.Touch
    val pulse = rememberInfiniteTransition(label = "security key pulse")
    val phase by pulse.animateFloat(
        initialValue = 0f,
        targetValue = 1f,
        animationSpec = infiniteRepeatable(tween(1600, easing = LinearEasing), RepeatMode.Restart),
        label = "phase",
    )
    val failed = stage is SecurityKeyStage.Failed
    val ink = if (failed) Color(0xFFFF453A) else LeadBlue
    Box(Modifier.size(104.dp), contentAlignment = Alignment.Center) {
        if (waiting) {
            Canvas(Modifier.size(104.dp)) {
                val base = size.minDimension * 0.31f
                for (offset in listOf(0f, 0.5f)) {
                    val p = (phase + offset) % 1f
                    val eased = 1f - (1f - p) * (1f - p)
                    drawCircle(ink.copy(alpha = 0.26f * (1f - p)), radius = base * (1f + 0.6f * eased))
                }
            }
        }
        Box(
            Modifier.size(64.dp).clip(CircleShape).background(ink.copy(alpha = 0.18f)),
            contentAlignment = Alignment.Center,
        ) {
            val icon = when (stage) {
                is SecurityKeyStage.Pin -> "lock"
                is SecurityKeyStage.Failed -> "triangle-alert"
                else -> "key-round"
            }
            DesktopIcon(icon, size = 30.dp, tint = ink)
        }
    }
}
