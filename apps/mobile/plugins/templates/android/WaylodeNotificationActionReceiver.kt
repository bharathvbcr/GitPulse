package com.gitpulse.mobile.push

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import androidx.work.Constraints
import androidx.work.Data
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.OutOfQuotaPolicy
import androidx.work.WorkManager

/**
 * Handles lock-screen notification quick actions on Android without foregrounding the app.
 *
 * Opus M1: ONLY accepts `DENY` and `DENY_AND_INTERRUPT`. Any unknown or approve-shaped
 * intent action is dropped without executing.
 *
 * Enqueues an expedited `WorkManager` job ([WaylodeBackgroundDenyWorker]) that signs
 * the deny decision with the dedicated non-biometric Keystore deny-only key and submits
 * it to the relay. The notification is cancelled ONLY after confirmed 2xx delivery.
 */
class WaylodeNotificationActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val decision = when (intent.action) {
            WaylodeMessagingService.ACTION_DENY -> "deny"
            WaylodeMessagingService.ACTION_DENY_AND_INTERRUPT -> "deny_and_interrupt"
            else -> return // Fail closed: never execute approve or unknown actions from notifications.
        }

        val ticketId = intent.getStringExtra(WaylodeMessagingService.EXTRA_TICKET_ID)?.takeIf { it.isNotEmpty() }
            ?: return
        val hostId = intent.getStringExtra(WaylodeMessagingService.EXTRA_HOST_ID).orEmpty()
        val inputSha256 = intent.getStringExtra(WaylodeMessagingService.EXTRA_INPUT_SHA256).orEmpty()
        val expiresAt = intent.getLongExtra(WaylodeMessagingService.EXTRA_EXPIRES_AT, 0L)

        val workData = Data.Builder()
            .putString(WaylodeBackgroundDenyWorker.KEY_TICKET_ID, ticketId)
            .putString(WaylodeBackgroundDenyWorker.KEY_HOST_ID, hostId)
            .putString(WaylodeBackgroundDenyWorker.KEY_INPUT_SHA256, inputSha256)
            .putString(WaylodeBackgroundDenyWorker.KEY_DECISION, decision)
            .putLong(WaylodeBackgroundDenyWorker.KEY_EXPIRES_AT, expiresAt)
            .putInt(WaylodeBackgroundDenyWorker.KEY_NOTIFICATION_ID, ticketId.hashCode())
            .build()

        val constraints = Constraints.Builder()
            .setRequiredNetworkType(NetworkType.CONNECTED)
            .build()

        val request = OneTimeWorkRequestBuilder<WaylodeBackgroundDenyWorker>()
            .setInputData(workData)
            .setConstraints(constraints)
            .setExpedited(OutOfQuotaPolicy.RUN_AS_NON_EXPEDITED_WORK_REQUEST)
            .build()

        WorkManager.getInstance(context.applicationContext).enqueueUniqueWork(
            "waylode_deny_$ticketId",
            ExistingWorkPolicy.REPLACE,
            request,
        )
    }
}
