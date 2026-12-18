package dev.pm.app.push

import android.app.Activity
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import androidx.work.ExistingWorkPolicy
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.workDataOf

/**
 * Runs [PollWorker] once, now, even while a push subscription is held: WorkManager runs the
 * periodic poll no sooner than its period, and the google build always holds a subscription.
 * `scripts/emulator poll` sends it.
 */
class PollNowReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val request =
            OneTimeWorkRequestBuilder<PollWorker>()
                .setInputData(workDataOf(PollWorker.EVEN_SUBSCRIBED to true))
                .build()
        WorkManager.getInstance(context)
            .enqueueUniqueWork("poll-now", ExistingWorkPolicy.REPLACE, request)
        // `am broadcast` reports this; with no such receiver it reports 0.
        if (isOrderedBroadcast) resultCode = Activity.RESULT_OK
    }
}
