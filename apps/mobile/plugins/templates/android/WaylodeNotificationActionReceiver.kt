// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

package com.gitpulse.mobile.push

import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.net.Uri
import androidx.core.app.NotificationCompat

/**
 * Handles lock-screen notification quick actions on Android.
 *
 * Opus M1: ONLY accepts `DENY` and `DENY_AND_INTERRUPT`. Any unknown or approve-shaped
 * intent action is dropped without executing.
 */
class WaylodeNotificationActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val decision = when (intent.action) {
            WaylodeMessagingService.ACTION_DENY -> "deny"
            WaylodeMessagingService.ACTION_DENY_AND_INTERRUPT -> "deny_and_interrupt"
            else -> return // Fail closed: never execute approve or unknown actions from notifications.
        }

        val ticketId = intent.getStringExtra(WaylodeMessagingService.EXTRA_TICKET_ID).orEmpty()
        if (ticketId.isEmpty()) return
        val hostId = intent.getStringExtra(WaylodeMessagingService.EXTRA_HOST_ID).orEmpty()
        val inputSha256 = intent.getStringExtra(WaylodeMessagingService.EXTRA_INPUT_SHA256).orEmpty()

        // Signing needs the app in front, so the denial waits here until it opens
        // (WaylodeCryptoModule.listPendingDenials reads it).
        val prefs = context.getSharedPreferences("gitpulse_pending_denials", Context.MODE_PRIVATE)
        prefs.edit()
            .putString(ticketId, "$decision|$hostId|$inputSha256|${System.currentTimeMillis()}")
            .apply()

        val manager = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        // Not cancelled: nothing has been denied yet, and a notification that
        // vanished would say it had.
        val openApp = PendingIntent.getActivity(
            context,
            ticketId.hashCode(),
            Intent(Intent.ACTION_VIEW, Uri.parse("gitpulse://approvals/$ticketId")).apply {
                setPackage(context.packageName)
                flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP
            },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        manager.notify(
            ticketId.hashCode(),
            NotificationCompat.Builder(context, WaylodeMessagingService.CHANNEL_ID)
                .setSmallIcon(android.R.drawable.ic_lock_lock)
                .setContentTitle("Denial not sent yet")
                .setContentText("Open Waylode to sign and send it. The agent may still be waiting.")
                .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
                .setOnlyAlertOnce(true)
                .setAutoCancel(true)
                .setContentIntent(openApp)
                .build(),
        )
    }
}
