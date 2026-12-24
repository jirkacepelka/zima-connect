package dev.zimaconnect

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.widget.Toast
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat

/**
 * Texts from other devices wait in a notification until the person wants them: a clipboard that
 * changes by itself can be abused. For the person's own devices it can be made automatic.
 */
object TextOffers {
    private const val KEEP = 10

    // Not in the notification itself: a text can be larger than the system lets through.
    private val waiting = LinkedHashMap<Int, String>()

    fun automatic(ctx: Context) = ctx.getSharedPreferences("zc", Context.MODE_PRIVATE).getBoolean("clip_auto", false)

    fun setAutomatic(ctx: Context, on: Boolean) = ctx.getSharedPreferences("zc", Context.MODE_PRIVATE).edit().putBoolean("clip_auto", on).apply()

    fun copy(ctx: Context, text: String) =
        ctx.getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText("Zima Connect", text))

    @Synchronized
    fun take(id: Int): String? = waiting.remove(id)

    @Synchronized
    private fun put(id: Int, text: String) {
        waiting[id] = text
        while (waiting.size > KEEP) waiting.remove(waiting.keys.first())
    }

    fun offer(ctx: Context, from: String, text: String, id: Int) {
        put(id, text)
        val copy = PendingIntent.getBroadcast(
            ctx, id, Intent(ctx, CopyTextReceiver::class.java).putExtra("id", id),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        // The text may be a password: the notification does not show it.
        val n = NotificationCompat.Builder(ctx, ZimaConnectApp.CH_EVENTS)
            .setSmallIcon(R.drawable.ic_stat)
            .setContentTitle("Text from $from")
            .setContentText("${text.length} characters. Tap to copy.")
            .setContentIntent(copy)
            .addAction(0, "Copy", copy)
            .setAutoCancel(true)
            .build()
        runCatching { NotificationManagerCompat.from(ctx).notify(id, n) }
    }
}

class CopyTextReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val id = intent.getIntExtra("id", -1)
        runCatching { NotificationManagerCompat.from(context).cancel(id) }
        val text = TextOffers.take(id)
        if (text != null) TextOffers.copy(context, text)
        Toast.makeText(context, if (text != null) "Copied" else "That text is no longer here. Send it again.", Toast.LENGTH_SHORT).show()
    }
}

/** Settings: copy texts from my own devices without asking. */
@Composable
fun TextsCard() {
    val ctx = LocalContext.current
    var on by remember { mutableStateOf(TextOffers.automatic(ctx)) }
    Card(colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface), modifier = Modifier.fillMaxWidth()) {
        Row(Modifier.padding(16.dp), verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Text("Copy texts from my devices by itself", style = MaterialTheme.typography.titleMedium)
                Text(
                    "Texts your own devices send go straight to the clipboard. Otherwise, and always for other people, a notification offers them.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            Switch(checked = on, onCheckedChange = {
                on = it
                TextOffers.setAutomatic(ctx, it)
            })
        }
    }
}
